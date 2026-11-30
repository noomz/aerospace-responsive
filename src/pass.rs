//! The reconcile pass (D17, ticket 03): snapshot → placement → mandatory re-read →
//! exclusive-tiling converge → template rebuild → layout → post-pass diff (V44). Idempotence comes from desired-vs-observed diffing: a steady state issues
//! no commands, so repetition can never destroy manual sizing.

use crate::aero::{Aero, Cmd, monitor_target};
use crate::native::{self, Exported, Native, Probe, Synced};
use crate::display::Display;
use crate::rules::Resolved;
use crate::state::{TemplateRecord, TemplateRecords, TilingMemory};
use crate::template;
use crate::tiling::{self, Plan};
use crate::world::{Snapshot, WinInfo};
use anyhow::{Result, anyhow};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Step 2: non-empty opt-in workspaces that are not on their target. Empty ones are absent
/// from the snapshot, so they are skipped by construction (D10).
pub fn plan_placement(r: &Resolved, s: &Snapshot, ds: &[Display]) -> Vec<Cmd> {
    r.placement
        .iter()
        .filter_map(|p| {
            let target = p.target?;
            let current = s.monitor_of(&p.workspace)?;
            (current != target).then(|| Cmd::Move { ws: p.workspace.clone(), monitor: target, target: monitor_target(ds, target) })
        })
        .collect()
}

/// Step 4: unpinned non-empty workspaces whose root differs from the rule for the monitor
/// they are ACTUALLY on. An axis change gets `layout --root`, which keeps the layout kind (D18).
/// A rule's root kind (`kind`, else tiles under flatten) is enforced too: a window callback's
/// `layout accordion` or a flatten rule on another monitor can leave the wrong one. It is sent
/// only when wrong: a flatten leaves no child container, so it cannot change the root's kind.
/// A workspace under an applying template is the template's (V42).
pub fn plan_layout(r: &Resolved, s: &Snapshot, pinned: &BTreeSet<String>) -> Vec<Cmd> {
    let skip = r.hands_off(s, pinned);
    let mut cmds = vec![];
    for ws in s.nonempty() {
        if skip.contains(&ws) {
            continue;
        }
        let (Some(m), Some(axis)) = (s.monitor_of(&ws), s.root_axis(&ws)) else { continue };
        let Some(want) = r.want_for(m) else { continue };
        let axis_off = axis != want.axis;
        let kind = want.root_kind();
        let kind_off = kind.is_some_and(|k| s.root_kind(&ws) != Some(k));
        if !axis_off && !kind_off {
            continue;
        }
        if want.flatten {
            cmds.push(Cmd::Flatten { ws: ws.clone() });
        }
        if let Some(kind) = kind
            && kind_off
        {
            cmds.push(Cmd::LayoutKind { ws: ws.clone(), layout: kind });
        }
        if axis_off {
            cmds.push(Cmd::Layout { ws, axis: want.axis });
        }
    }
    cmds
}

/// Step 5: re-diff the FULL managed set — stub pulls and gcMonitors touch workspaces that
/// received no command. `dropped` = refused moves, unsatisfiable for this pass. Layout checks
/// skip pinned workspaces and those under an applying template (V42); placement checks do not.
pub fn diff(r: &Resolved, s: &Snapshot, pinned: &BTreeSet<String>, dropped: &BTreeSet<String>) -> Vec<String> {
    let mut out = vec![];
    for p in &r.placement {
        let (Some(t), Some(m)) = (p.target, s.monitor_of(&p.workspace)) else { continue };
        if m != t && !dropped.contains(&p.workspace) {
            out.push(format!("workspace {} is on monitor {m}, wanted {t}", p.workspace));
        }
    }
    let skip = r.hands_off(s, pinned);
    for ws in s.nonempty() {
        if skip.contains(&ws) {
            continue;
        }
        let (Some(m), Some(axis)) = (s.monitor_of(&ws), s.root_axis(&ws)) else { continue };
        let Some(want) = r.want_for(m) else { continue };
        if want.axis != axis {
            out.push(format!("workspace {ws} root axis is {axis:?}, wanted {:?}", want.axis));
        }
        if let Some(k) = want.root_kind()
            && let Some(got) = s.root_kind(&ws)
            && got != k
        {
            out.push(format!("workspace {ws} root is {}, wanted {}", got.as_str(), k.as_str()));
        }
    }
    out
}

/// V41 stale record: removes the record of a workspace with no effective template, or of a
/// non-empty, unpinned one whose template's `when` fails where it is (the `[[layout]]` rule owns
/// it there). Pinned and empty workspaces keep theirs. Returns whether any went.
fn drop_stale(r: &Resolved, s: &Snapshot, pinned: &BTreeSet<String>, applying: &BTreeSet<String>, records: &mut TemplateRecords) -> bool {
    let nonempty = s.nonempty();
    let before = records.len();
    records.retain(|ws, _| {
        let has_template = r.templates.iter().any(|d| &d.template.workspace == ws);
        has_template && (!nonempty.contains(ws) || pinned.contains(ws) || applying.contains(ws))
    });
    records.len() != before
}

/// Workspaces on a different monitor in `after` than in `before`, with nothing in between that
/// moves workspaces.
fn drifted(before: &Snapshot, after: &Snapshot) -> Vec<String> {
    before
        .nonempty()
        .into_iter()
        .filter_map(|ws| {
            let (a, b) = (before.monitor_of(&ws)?, after.monitor_of(&ws)?);
            (a != b).then(|| format!("workspace {ws} moved from monitor {a} to {b}"))
        })
        .collect()
}

/// What a pass would issue if every move lands (`reconcile --dry-run`, observe mode), in pass
/// order (V44): placement, the pending exclusive-tiling `converge` plans, template rebuilds, layout.
/// `records` + `details` (one read of every window) feed the rebuilds, judged on the tiled set
/// the converge would leave. `pushes` = the template sync's (V59), sent before the rebuilds;
/// `owned` rebuild with one `--apply` (V61 b). Also returns the rebuilds, each with commands.
#[allow(clippy::too_many_arguments)]
pub fn dry_run(
    r: &Resolved,
    s: &Snapshot,
    ds: &[Display],
    pinned: &BTreeSet<String>,
    converge: &[Plan],
    records: &TemplateRecords,
    details: &[WinInfo],
    pushes: &[Cmd],
    owned: &BTreeSet<String>,
) -> (Vec<Cmd>, Vec<Rebuild>) {
    let moves = plan_placement(r, s, ds);
    let mut landed = s.clone();
    for c in &moves {
        if let Cmd::Move { ws, monitor, .. } = c {
            for w in landed.windows.iter_mut().filter(|w| &w.workspace == ws) {
                w.monitor = *monitor;
            }
        }
    }
    let mut details = details.to_vec();
    for (cmd, _) in converge.iter().flat_map(|p| &p.steps) {
        let (id, layout) = match cmd {
            Cmd::Float { id } => (id, "floating"),
            Cmd::Tile { id } => (id, "h_tiles"),
            _ => continue,
        };
        for w in details.iter_mut().filter(|w| w.id == *id) {
            w.layout = layout.into();
        }
    }
    let mut records = records.clone();
    let converged: BTreeSet<String> = converge.iter().filter(|p| !p.steps.is_empty()).map(|p| p.workspace.clone()).collect();
    settle_records(r, &landed, pinned, &converged, &mut records);
    let rebuilds: Vec<Rebuild> = plan_rebuilds(r, &landed, pinned, &records, &details, owned).into_iter().filter(|b| !b.cmds.is_empty()).collect();
    let layout = plan_layout(r, &landed, pinned);
    let conv = converge.iter().flat_map(|p| p.steps.iter().map(|(c, _)| c.clone()));
    let cmds = moves.into_iter().chain(conv).chain(pushes.iter().cloned()).chain(rebuilds.iter().flat_map(|b| b.cmds.clone())).chain(layout).collect();
    (cmds, rebuilds)
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Moved {
    pub ws: String,
    pub from: u32,
    pub to: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct Executed {
    pub cmd: String,
    pub error: Option<String>,
    /// How long AeroSpace took to answer. Each command re-lays out every monitor.
    pub ms: u64,
}

/// Runs `cmd`, timed.
fn timed(aero: &mut dyn Aero, cmd: &Cmd) -> (Result<(), String>, u64) {
    let t = Instant::now();
    let result = aero.run(cmd);
    (result, u64::try_from(t.elapsed().as_millis()).unwrap_or(u64::MAX))
}

#[derive(Debug, Default, Serialize)]
pub struct PassReport {
    pub executed: Vec<Executed>,
    /// Successful moves to a different monitor (restore guard S3.2).
    pub moves: Vec<Moved>,
    pub refused: Vec<(String, String)>,
    pub aborted: bool,
    /// `list-windows` came back empty (seen right at wake, ticket 12): retry, do not act.
    pub empty_snapshot: bool,
    pub mismatches: Vec<String>,
    /// Workspaces that changed monitor after placement: the layout step never moves one, so
    /// something else did (seen at dock: workspace 5 left the DELL mid-pass).
    pub drifted: Vec<String>,
    /// Workspaces whose exclusive-tiling converge completed this pass.
    pub converged: Vec<String>,
    /// Workspaces whose template rebuild completed this pass.
    pub rebuilt: Vec<String>,
    /// Workspaces whose drift rebuild left the tree still drifting; their records are now
    /// marked stuck (V56).
    pub stuck: Vec<String>,
    pub nonempty: BTreeSet<String>,
    /// What this pass left visible per monitor. Ticket 13 S3.3: a monitor is restored only
    /// while it still shows what the pass put there — anything else means the user acted.
    pub left_visible: BTreeMap<u32, String>,
    /// Wall time of the whole pass, reads included.
    pub ms: u64,
}

/// What a pass may change in persisted state, and how it saves template records mid-pass (V41).
pub struct Memory<'a> {
    pub tiling: &'a mut TilingMemory,
    pub templates: &'a mut TemplateRecords,
    pub save: &'a mut dyn FnMut(&TemplateRecords),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Rebuilt {
    /// No tiled window: no command ran, and no record is left.
    Nothing,
    Built,
    /// The abort flag stopped it before a command; the record is gone (V41).
    Aborted,
}

/// One template rebuild (V43) and the record it leaves (V41). `why` is `None` when the record
/// already equals `record` and the tree has not drifted (V56), or drifted with the record marked
/// stuck: only a forced rebuild (an arrival, V40 b, or `arrange`) runs it then.
#[derive(Debug, Clone, PartialEq)]
pub struct Rebuild {
    pub workspace: String,
    pub why: Option<template::Pending>,
    /// V56: the first drifted window when `why` is `TreeDrifted`.
    pub drift: Option<template::Drift>,
    pub cmds: Vec<Cmd>,
    pub record: TemplateRecord,
}

impl Rebuild {
    /// `t` over its tiled windows in `details` (one read of every window). An `owned` workspace
    /// (V60) rebuilds with one `--apply`: AeroSpace builds the tree (V61 b).
    pub fn of(t: &template::Template, details: &[WinInfo], records: &TemplateRecords, owned: bool) -> Self {
        let wins = on(&t.workspace, details);
        let record = template::wanted(t, &wins);
        let (why, drift) = template::judge(t, &wins, records.get(&t.workspace), &record, owned);
        let cmds = if !owned {
            template::rebuild(t, &wins)
        } else if wins.iter().any(WinInfo::tiled) {
            vec![Cmd::ApplyTemplate { ws: t.workspace.clone() }]
        } else {
            vec![]
        };
        Rebuild { workspace: t.workspace.clone(), why, drift, cmds, record }
    }
}

/// The windows of `ws` in `details`.
fn on(ws: &str, details: &[WinInfo]) -> Vec<WinInfo> {
    details.iter().filter(|w| w.workspace == ws).cloned().collect()
}

/// V56 no loop: of the workspaces a drift rebuild just built, those whose fresh read still
/// drifts get their record marked stuck, so drift triggers nothing there until it changes.
fn mark_stuck(r: &Resolved, rebuilt: &[String], details: &[WinInfo], records: &mut TemplateRecords) -> Vec<String> {
    r.templates
        .iter()
        .map(|d| &d.template)
        .filter(|t| rebuilt.contains(&t.workspace) && !template::drift(t, &on(&t.workspace, details)).is_empty())
        .filter_map(|t| {
            records.get_mut(&t.workspace)?.stuck = true;
            Some(t.workspace.clone())
        })
        .collect()
}

/// V42, V56: in a verify-only pass a drifted tree is a mismatch, so the one re-pass rebuilds it.
/// V61 e: so is an owned workspace with no record (unlock while it was elsewhere) that has a tiled
/// window, so the re-pass sends `--apply`. A record that differs otherwise is a full pass's business.
pub fn template_mismatches(
    r: &Resolved,
    s: &Snapshot,
    pinned: &BTreeSet<String>,
    records: &TemplateRecords,
    details: &[WinInfo],
    owned: &BTreeSet<String>,
) -> Vec<String> {
    plan_rebuilds(r, s, pinned, records, details, owned)
        .into_iter()
        .filter_map(|b| match b.why {
            Some(template::Pending::TreeDrifted) => Some(format!("workspace {} tree drifted", b.workspace)),
            Some(template::Pending::FirstRun) if owned.contains(&b.workspace) && !b.cmds.is_empty() => Some(format!("workspace {} template not applied", b.workspace)),
            _ => None,
        })
        .collect()
}

/// Step 3c's record upkeep before any rebuild: V52 (a converge float or tile on an unpinned
/// template workspace drops its record) and V41's stale records. `s` = after converge. Returns
/// whether any record went.
pub fn settle_records(r: &Resolved, s: &Snapshot, pinned: &BTreeSet<String>, converged: &BTreeSet<String>, records: &mut TemplateRecords) -> bool {
    let dropped = converged.iter().filter(|ws| !pinned.contains(*ws)).fold(false, |acc, ws| records.remove(ws).is_some() | acc);
    drop_stale(r, s, pinned, &r.applying(s, pinned), records) | dropped
}

/// Step 3c's decision (V40 a, d, V42): every applying template whose record differs from what a
/// rebuild would leave, or whose tree drifted (V56, not for `owned`), in template order. Records
/// must be settled first.
pub fn plan_rebuilds(r: &Resolved, s: &Snapshot, pinned: &BTreeSet<String>, records: &TemplateRecords, details: &[WinInfo], owned: &BTreeSet<String>) -> Vec<Rebuild> {
    let applying = r.applying(s, pinned);
    r.templates
        .iter()
        .map(|d| &d.template)
        .filter(|t| applying.contains(&t.workspace))
        .map(|t| Rebuild::of(t, details, records, owned.contains(&t.workspace)))
        .filter(|b| b.why.is_some())
        .collect()
}

/// V41: runs `b` so that only a completed rebuild leaves a record. A failed command is an
/// error, and like an abort it leaves no record.
pub fn run_rebuild(
    aero: &mut dyn Aero,
    b: Rebuild,
    records: &mut TemplateRecords,
    save: &mut dyn FnMut(&TemplateRecords),
    abort: &AtomicBool,
    executed: &mut Vec<Executed>,
) -> Result<Rebuilt> {
    let done = template::execute(records, &b.workspace, b.record, &b.cmds, save, |cmd| {
        if abort.load(Ordering::SeqCst) {
            return Ok(false);
        }
        let (result, ms) = timed(aero, cmd);
        result.map_err(|e| anyhow!("{cmd}: {e}"))?;
        executed.push(Executed { cmd: cmd.to_string(), error: None, ms });
        Ok(true)
    })?;
    Ok(match (done, b.cmds.is_empty()) {
        (false, _) => Rebuilt::Aborted,
        (true, true) => Rebuilt::Nothing,
        (true, false) => Rebuilt::Built,
    })
}

/// V61 b, V62: an owned workspace's rebuild, one `--apply`. A refusal is not a pass error: it
/// leaves no record, says why, and the next trigger tries again (C30). True when it applied.
pub fn run_apply(aero: &mut dyn Aero, b: Rebuild, records: &mut TemplateRecords, save: &mut dyn FnMut(&TemplateRecords), executed: &mut Vec<Executed>) -> bool {
    let ws = b.workspace.clone();
    let mut refused = None;
    let done = template::execute(records, &ws, b.record, &b.cmds, save, |cmd| {
        let (result, ms) = timed(aero, cmd);
        executed.push(Executed { cmd: cmd.to_string(), error: result.clone().err(), ms });
        refused = result.err();
        Ok(refused.is_none())
    });
    if let Some(e) = refused {
        crate::log!("template {ws}: AeroSpace did not apply: {e}");
    }
    matches!(done, Ok(true)) && !b.cmds.is_empty()
}

/// V59, V60: one probe and the pushes `plan_sync` asks for. After a refusal, one fresh probe:
/// ownership and the pushes are planned again from it (a new server instance holds nothing the
/// old one did), and sent once. Owned = held as wanted by the last listing read, or pushed since.
/// `abort` (V44) stops it before any push and before the retry: a push reprojects at once.
pub fn sync(aero: &mut dyn Aero, wanted: &BTreeMap<String, Exported>, abort: &AtomicBool, executed: &mut Vec<Executed>) -> Synced {
    let listing = match aero.templates() {
        Probe::Present(l) => l,
        Probe::Absent => return Synced { support: Native::Absent, ..Synced::default() },
        Probe::Unknown(e) => {
            crate::log!("workspace template: AeroSpace's template store did not answer; legacy path this pass: {e}");
            return Synced::default();
        }
    };
    fn round(aero: &mut dyn Aero, wanted: &BTreeMap<String, Exported>, listing: &native::Listing, abort: &AtomicBool, executed: &mut Vec<Executed>) -> Synced {
        let plan = native::plan_sync(wanted, listing);
        let mut synced = Synced {
            support: Native::Present { instance: listing.server_instance.clone() },
            owned: native::held(wanted, listing),
            exhausted: plan.exhausted.into_iter().collect(),
            ..Synced::default()
        };
        for p in plan.pushes {
            if abort.load(Ordering::SeqCst) {
                break;
            }
            let (ws, generation) = (p.ws.clone(), p.payload.generation);
            let cmd = Cmd::from(p);
            let (result, ms) = timed(aero, &cmd);
            executed.push(Executed { cmd: cmd.to_string(), error: result.clone().err(), ms });
            match (result, wanted.get(&ws)) {
                (Ok(()), Some(e)) => {
                    synced.owned.insert(ws, native::Owned { generation, template: e.clone() });
                }
                (Ok(()), None) => {}
                (Err(e), _) => {
                    synced.refused.insert(ws, e);
                }
            }
        }
        synced
    }
    let synced = round(aero, wanted, &listing, abort, executed);
    if synced.refused.is_empty() || abort.load(Ordering::SeqCst) {
        return synced;
    }
    // V60: the instance or a generation moved under us; read again and retry once.
    match aero.templates() {
        Probe::Present(fresh) => round(aero, wanted, &fresh, abort, executed),
        // Nothing is owned without a confirmed instance: the first listing may be a server's that is gone.
        Probe::Absent => Synced { support: Native::Absent, ..Synced::default() },
        Probe::Unknown(e) => {
            crate::log!("workspace template: AeroSpace's template store did not answer the retry; legacy path this pass: {e}");
            Synced::default()
        }
    }
}

/// V59: the pass's sync, adopted by the guard; returns the owned workspaces. No probe once one
/// said Absent (V58), until an AeroSocket edge resets the guard.
fn sync_step(aero: &mut dyn Aero, r: &Resolved, pinned: &BTreeSet<String>, abort: &AtomicBool, executed: &mut Vec<Executed>) -> BTreeSet<String> {
    match aero.guard().map(|g| g.synced.support.clone()) {
        Some(support) if support != Native::Absent => {
            let wanted = native::wanted(r.templates.iter().map(|d| &d.template), pinned);
            let synced = sync(aero, &wanted, abort, executed);
            let applies_on = r.templates.iter().map(|d| (d.template.workspace.clone(), d.monitors.clone())).collect();
            let g = aero.guard().expect("checked above");
            g.adopt(synced, applies_on);
            g.owned()
        }
        _ => BTreeSet::new(),
    }
}

/// `mem` = persisted memory (`None` = no converge and no template rebuild at all); `live` = the
/// rule gets window events. While inert only removals converge (C3, V20).
pub fn run_pass(
    aero: &mut dyn Aero,
    r: &Resolved,
    ds: &[Display],
    pinned: &BTreeSet<String>,
    abort: &AtomicBool,
    mut mem: Option<Memory>,
    live: bool,
) -> Result<PassReport> {
    let started = Instant::now();
    let mut rep = PassReport::default();

    let s0 = aero.windows()?; // 1. SNAPSHOT
    if s0.windows.is_empty() {
        // V59: AeroSpace needs the templates before the first window lands, and a removed one
        // must go even while nothing is open.
        sync_step(aero, r, pinned, abort, &mut rep.executed);
        rep.empty_snapshot = true;
        return Ok(rep);
    }

    let mut dropped = BTreeSet::new(); // 2. PLACEMENT
    for cmd in plan_placement(r, &s0, ds) {
        if abort.load(Ordering::SeqCst) {
            rep.aborted = true;
            return Ok(rep);
        }
        let Cmd::Move { ws, monitor, .. } = &cmd else { unreachable!("placement plans only moves") };
        let (result, ms) = timed(aero, &cmd);
        match &result {
            Ok(()) => rep.moves.push(Moved { ws: ws.clone(), from: s0.monitor_of(ws).expect("planned from s0"), to: *monitor }),
            Err(e) => {
                dropped.insert(ws.clone());
                rep.refused.push((ws.clone(), e.clone()));
            }
        }
        rep.executed.push(Executed { cmd: cmd.to_string(), error: result.err(), ms });
    }

    let s1 = aero.windows()?; // 3. RE-READ (mandatory: placement changed which rule applies)

    // 3b. CONVERGE (V7, V10): before layout, so flatten and the root axis see the final tiled
    // set. Pins do not stop it (V11). A workspace's record moves only when its converge
    // completes, so an abort redoes it; a failed command is a pass error.
    let mut changed_tiling = BTreeSet::new(); // V52: converged with at least one command
    if let Some(mem) = mem.as_mut().map(|m| &mut *m.tiling)
        && (!r.exclusive_tiling.is_empty() || !mem.records.is_empty())
    {
        let details = aero.window_details()?;
        for plan in tiling::plan_converge(&r.exclusive_tiling, mem, &details).into_iter().filter(|p| tiling::runnable(p, live)) {
            for (cmd, app) in &plan.steps {
                if abort.load(Ordering::SeqCst) {
                    rep.aborted = true;
                    return Ok(rep);
                }
                let (result, ms) = timed(aero, cmd);
                result.map_err(|e| anyhow!("{cmd}: {e}"))?;
                tiling::note(mem, &plan.workspace, cmd, app);
                rep.executed.push(Executed { cmd: cmd.to_string(), error: None, ms });
            }
            tiling::commit(mem, &plan);
            if !plan.steps.is_empty() {
                changed_tiling.insert(plan.workspace.clone());
            }
            rep.converged.push(plan.workspace.clone());
        }
    }
    // Floating a root sibling can make AeroSpace change the root's kind or axis; layout decides
    // from what converge left, not from before it.
    let s_layout = if rep.converged.is_empty() { s1.clone() } else { aero.windows()? };

    // 3c'. NATIVE SYNC (V59): before the template step, so it knows what AeroSpace owns.
    let owned = sync_step(aero, r, pinned, abort, &mut rep.executed);
    if abort.load(Ordering::SeqCst) {
        rep.aborted = true;
        return Ok(rep);
    }

    // 3c. TEMPLATE REBUILD (V40 a, d, V41, V42): after converge, so the tiled set is final.
    if let Some(m) = mem.as_mut() {
        let settled = settle_records(r, &s_layout, pinned, &changed_tiling, m.templates);
        // V61 c: drift is not judged where AeroSpace owns the tree, so a legacy stuck mark ends.
        let unstuck = owned.iter().fold(false, |acc, ws| m.templates.get_mut(ws).is_some_and(|rec| std::mem::take(&mut rec.stuck)) | acc);
        if settled || unstuck {
            (m.save)(m.templates);
        }
        if !r.applying(&s_layout, pinned).is_empty() {
            let details = aero.window_details()?;
            let mut redrift = vec![]; // V56: built for drift, so read again
            for b in plan_rebuilds(r, &s_layout, pinned, m.templates, &details, &owned) {
                let (ws, drift) = (b.workspace.clone(), b.why == Some(template::Pending::TreeDrifted));
                if owned.contains(&ws) {
                    if abort.load(Ordering::SeqCst) {
                        rep.aborted = true;
                        return Ok(rep);
                    }
                    if run_apply(aero, b, m.templates, m.save, &mut rep.executed) {
                        rep.rebuilt.push(ws);
                    }
                    continue;
                }
                match run_rebuild(aero, b, m.templates, m.save, abort, &mut rep.executed)? {
                    Rebuilt::Aborted => {
                        rep.aborted = true;
                        return Ok(rep);
                    }
                    Rebuilt::Built if drift => {
                        redrift.push(ws.clone());
                        rep.rebuilt.push(ws);
                    }
                    Rebuilt::Built => rep.rebuilt.push(ws),
                    Rebuilt::Nothing => {}
                }
            }
            if !redrift.is_empty() {
                rep.stuck = mark_stuck(r, &redrift, &aero.window_details()?, m.templates);
                if !rep.stuck.is_empty() {
                    (m.save)(m.templates);
                }
            }
        }
    }

    for cmd in plan_layout(r, &s_layout, pinned) {
        // 4. LAYOUT
        if abort.load(Ordering::SeqCst) {
            rep.aborted = true;
            return Ok(rep);
        }
        let (result, ms) = timed(aero, &cmd);
        rep.executed.push(Executed { cmd: cmd.to_string(), error: result.err(), ms });
    }

    let s2 = aero.windows()?; // 5. POST-PASS DIFF
    rep.mismatches = diff(r, &s2, pinned, &dropped);
    rep.drifted = drifted(&s1, &s2);
    rep.nonempty = s2.nonempty();
    if let Ok(rows) = aero.workspaces() {
        rep.left_visible = rows.iter().filter(|r| r.visible).map(|r| (r.monitor, r.workspace.clone())).collect();
    }
    rep.ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{Axis, Kind, parse};
    use crate::rules::resolve;
    use crate::template::Tree;
    use crate::testutil::{FakeAero, desk3};

    fn cfg() -> crate::config::Config {
        parse(include_str!("../aerospace-responsive.example.toml")).unwrap().config
    }

    /// Just docked: 1 and 3 still on the built-in; C empty; A unmanaged on the portrait.
    fn docked() -> FakeAero {
        FakeAero::new(
            &desk3(),
            &[
                ("1", 2, false, 2, Axis::H),
                ("2", 3, true, 1, Axis::H),
                ("3", 2, false, 1, Axis::H),
                ("C", 2, false, 0, Axis::H),
                ("T", 2, true, 1, Axis::H),
                ("A", 1, true, 1, Axis::H),
            ],
            "T",
        )
    }

    fn pass(f: &mut FakeAero, pinned: &[&str]) -> PassReport {
        let ds = desk3();
        let r = resolve(&cfg(), &ds, None);
        let pinned = pinned.iter().map(|s| s.to_string()).collect();
        run_pass(f, &r, &ds, &pinned, &AtomicBool::new(false), None, false).unwrap()
    }

    fn mv(ws: &str, to: u32) -> Cmd {
        Cmd::Move { ws: ws.into(), monitor: to, target: to.to_string() }
    }

    #[test]
    fn first_pass_places_then_lays_out_from_the_landed_monitor() {
        let mut f = docked();
        let rep = pass(&mut f, &[]);
        assert_eq!(
            f.log,
            vec![
                mv("1", 1),
                mv("3", 3),
                Cmd::Flatten { ws: "1".into() },
                Cmd::Layout { ws: "1".into(), axis: Axis::V },
                Cmd::Flatten { ws: "A".into() },
                Cmd::Layout { ws: "A".into(), axis: Axis::V },
            ]
        );
        assert!(rep.mismatches.is_empty(), "{:?}", rep.mismatches);
        assert_eq!(rep.moves, vec![Moved { ws: "1".into(), from: 2, to: 1 }, Moved { ws: "3".into(), from: 2, to: 3 }]);
    }

    #[test]
    fn second_pass_is_a_no_op() {
        let mut f = docked();
        pass(&mut f, &[]);
        let n = f.log.len();
        let rep = pass(&mut f, &[]);
        assert_eq!(f.log.len(), n, "steady state must issue no commands");
        assert!(rep.executed.is_empty() && rep.mismatches.is_empty());
    }

    #[test]
    fn empty_managed_workspace_is_never_moved() {
        let mut f = docked();
        pass(&mut f, &[]);
        assert!(!f.log.iter().any(|c| matches!(c, Cmd::Move { ws, .. } if ws == "C")));
    }

    #[test]
    fn pinned_workspace_is_placed_but_not_reshaped() {
        let mut f = docked();
        pass(&mut f, &["1"]);
        assert!(f.log.contains(&mv("1", 1)));
        assert!(!f.log.iter().any(|c| matches!(c, Cmd::Flatten { ws } | Cmd::LayoutKind { ws, .. } | Cmd::Layout { ws, .. } if ws == "1")));
    }

    #[test]
    fn refused_move_is_dropped_and_not_reported_as_mismatch() {
        let mut f = docked();
        f.refuse.insert("3".into());
        let rep = pass(&mut f, &[]);
        assert_eq!(rep.refused.len(), 1);
        assert_eq!(rep.refused[0].0, "3");
        assert!(rep.mismatches.is_empty());
    }

    #[test]
    fn failed_move_takes_layout_from_where_the_workspace_actually_is() {
        let mut f = docked();
        f.refuse.insert("1".into());
        pass(&mut f, &[]);
        // 1 stayed on the built-in (h); it must NOT get the portrait's v layout.
        assert!(!f.log.iter().any(|c| matches!(c, Cmd::Layout { ws, .. } if ws == "1")));
    }

    #[test]
    fn abort_stops_before_the_next_command() {
        let mut f = docked();
        let ds = desk3();
        let r = resolve(&cfg(), &ds, None);
        let rep = run_pass(&mut f, &r, &ds, &BTreeSet::new(), &AtomicBool::new(true), None, false).unwrap();
        assert!(rep.aborted && f.log.is_empty());
    }

    #[test]
    fn portrait_accordion_on_the_right_axis_gets_flattened_once() {
        let mut f = docked();
        pass(&mut f, &[]);
        f.log.clear();
        let i = f.ws.iter().position(|w| w.name == "1").unwrap();
        f.ws[i].accordion = true;
        let rep = pass(&mut f, &[]);
        assert_eq!(f.log, vec![Cmd::Flatten { ws: "1".into() }, Cmd::LayoutKind { ws: "1".into(), layout: Kind::Tiles }]);
        assert!(rep.mismatches.is_empty(), "{:?}", rep.mismatches);
        f.log.clear();
        let again = pass(&mut f, &[]);
        assert!(again.executed.is_empty(), "flatten must not repeat: {:?}", again.executed);
    }

    #[test]
    fn stubborn_layout_shows_up_in_the_post_pass_diff() {
        let mut f = docked();
        f.ignore_layout = true;
        let rep = pass(&mut f, &[]);
        assert_eq!(rep.mismatches.len(), 2, "{:?}", rep.mismatches);
    }

    #[test]
    fn axis_change_without_flatten_keeps_the_accordion() {
        let mut f = docked();
        pass(&mut f, &[]);
        f.log.clear();
        let i = f.ws.iter().position(|w| w.name == "T").unwrap();
        f.ws[i].accordion = true;
        f.ws[i].root = Axis::V;
        let rep = pass(&mut f, &[]);
        assert_eq!(f.log, vec![Cmd::Layout { ws: "T".into(), axis: Axis::H }]);
        assert!(rep.mismatches.is_empty(), "{:?}", rep.mismatches);
        assert!(f.ws[i].accordion, "a rule without flatten never asks for tiles");
        f.log.clear();
        assert!(pass(&mut f, &[]).executed.is_empty(), "an accordion on the right axis is left alone");
    }

    /// The example config with `kind` on the built-in rule (the laptop-only setup's screen).
    fn pass_kind(f: &mut FakeAero, kind: &str) -> PassReport {
        let toml = include_str!("../aerospace-responsive.example.toml");
        let old = "orientation = \"h\"\nflatten     = false";
        assert!(toml.contains(old));
        let cfg = parse(&toml.replacen(old, &format!("{old}\nkind = \"{kind}\""), 1)).unwrap().config;
        let ds = desk3();
        let r = resolve(&cfg, &ds, None);
        run_pass(f, &r, &ds, &BTreeSet::new(), &AtomicBool::new(false), None, false).unwrap()
    }

    #[test]
    fn a_kind_rule_turns_a_tiled_arrival_into_an_accordion_once() {
        // Undock: T left the portrait flatten rule as v_tiles; the built-in rule wants h accordion.
        let mut f = docked();
        let i = f.ws.iter().position(|w| w.name == "T").unwrap();
        f.ws[i].root = Axis::V;
        let rep = pass_kind(&mut f, "accordion");
        let on_t: Vec<_> = f.log.iter().filter(|c| matches!(c, Cmd::LayoutKind { ws, .. } | Cmd::Layout { ws, .. } | Cmd::Flatten { ws } if ws == "T")).cloned().collect();
        assert_eq!(on_t, vec![Cmd::LayoutKind { ws: "T".into(), layout: Kind::Accordion }, Cmd::Layout { ws: "T".into(), axis: Axis::H }]);
        assert!(f.ws[i].accordion && f.ws[i].root == Axis::H);
        assert!(rep.mismatches.is_empty(), "{:?}", rep.mismatches);
        f.log.clear();
        assert!(pass_kind(&mut f, "accordion").executed.is_empty(), "accordion on the right axis is settled");
    }

    #[test]
    fn a_tiles_kind_undoes_a_callback_accordion_without_flattening() {
        let mut f = docked();
        pass_kind(&mut f, "tiles");
        f.log.clear();
        let i = f.ws.iter().position(|w| w.name == "T").unwrap();
        f.ws[i].accordion = true;
        pass_kind(&mut f, "tiles");
        assert_eq!(f.log, vec![Cmd::LayoutKind { ws: "T".into(), layout: Kind::Tiles }]);
    }

    #[test]
    fn stubborn_kind_shows_up_in_the_post_pass_diff() {
        let mut f = docked();
        f.ignore_layout = true;
        let rep = pass_kind(&mut f, "accordion");
        assert!(rep.mismatches.contains(&"workspace T root is tiles, wanted accordion".to_string()), "{:?}", rep.mismatches);
    }

    #[test]
    fn stubborn_accordion_shows_up_in_the_post_pass_diff() {
        let mut f = docked();
        pass(&mut f, &[]);
        let i = f.ws.iter().position(|w| w.name == "1").unwrap();
        f.ws[i].accordion = true;
        f.ignore_layout = true;
        let rep = pass(&mut f, &[]);
        assert_eq!(rep.mismatches, ["workspace 1 root is accordion, wanted tiles"]);
    }

    #[test]
    fn a_workspace_that_moves_during_the_layout_step_is_reported_as_drift() {
        let mut f = docked();
        f.drift_on_layout = Some(("3".into(), 2)); // placed on 3, then AeroSpace puts it back on 2
        let rep = pass(&mut f, &[]);
        assert_eq!(rep.drifted, ["workspace 3 moved from monitor 3 to 2"]);
        assert!(rep.executed.iter().all(|e| e.ms < 5_000), "every command carries its time");
        f.log.clear();
        assert!(pass(&mut f, &[]).drifted.is_empty(), "a quiet pass reports no drift");
    }

    #[test]
    fn empty_snapshot_does_nothing() {
        let mut f = FakeAero::new(&desk3(), &[("1", 2, true, 0, Axis::H)], "1");
        let rep = pass(&mut f, &[]);
        assert!(rep.empty_snapshot && f.log.is_empty());
    }

    #[test]
    fn dry_run_predicts_the_real_pass() {
        let mut f = docked();
        let ds = desk3();
        let r = resolve(&cfg(), &ds, None);
        let (predicted, _) = dry_run(&r, &f.windows().unwrap(), &ds, &BTreeSet::new(), &[], &TemplateRecords::new(), &[], &[], &BTreeSet::new());
        pass(&mut f, &[]);
        assert_eq!(predicted, f.log);
    }

    // ---------- exclusive tiling converge ----------

    const KITTY: &str = "net.kovidgoyal.kitty";
    const RULE: &str = "\n[[exclusive-tiling]]\nworkspaces = [\"T\"]\ntiling-allowlist = [{ app = \"net.kovidgoyal.kitty\", max-tiled = 1 }]\n";

    fn cfg_with(extra: &str) -> crate::config::Config {
        parse(&format!("{}{extra}", include_str!("../aerospace-responsive.example.toml"))).unwrap().config
    }

    /// docked() plus two kitty windows on T; T's first window (105) is some other app.
    fn docked_kitty() -> FakeAero {
        let mut f = docked();
        f.add_window("T", 300, KITTY, "noomz: ~", false);
        f.add_window("T", 200, KITTY, "noomz: htop", false);
        f
    }

    /// Tiling memory alone: no template records kept, saves dropped.
    fn tmem(mem: &mut TilingMemory) -> Memory<'_> {
        Memory { tiling: mem, templates: Box::leak(Box::default()), save: Box::leak(Box::new(|_: &TemplateRecords| {})) }
    }

    fn tiling_pass(f: &mut FakeAero, cfg: &crate::config::Config, mem: &mut TilingMemory, pinned: &[&str], abort: bool) -> PassReport {
        let ds = desk3();
        let r = resolve(cfg, &ds, None);
        let pinned = pinned.iter().map(|s| s.to_string()).collect();
        run_pass(f, &r, &ds, &pinned, &AtomicBool::new(abort), Some(tmem(mem)), true).unwrap()
    }

    #[test]
    fn layout_sees_the_kind_converge_left() {
        // T's rule wants tiles; floating a window there turns its root accordion mid-pass.
        let old = "orientation = \"h\"\nflatten     = false";
        let cfg = cfg_with(RULE);
        let toml = format!("{}{RULE}", include_str!("../aerospace-responsive.example.toml")).replacen(old, &format!("{old}\nkind = \"tiles\""), 1);
        let cfg_tiles = parse(&toml).unwrap().config;
        assert_eq!(cfg.layout.len(), cfg_tiles.layout.len());
        let mut f = docked_kitty();
        f.accordion_on_float = Some("T".into());
        let mut mem = TilingMemory::default();
        let rep = tiling_pass(&mut f, &cfg_tiles, &mut mem, &[], false);
        assert!(f.log.contains(&Cmd::LayoutKind { ws: "T".into(), layout: Kind::Tiles }), "{:?}", f.log);
        assert!(rep.mismatches.is_empty(), "{:?}", rep.mismatches);
    }

    #[test]
    fn first_run_converges_between_placement_and_layout() {
        let mut f = docked_kitty();
        let mut mem = TilingMemory::default();
        let rep = tiling_pass(&mut f, &cfg_with(RULE), &mut mem, &[], false);
        assert_eq!(
            f.log,
            vec![
                mv("1", 1),
                mv("3", 3),
                Cmd::Float { id: 105 }, // not allowlisted
                Cmd::Float { id: 300 }, // 200 is the lower id: it keeps the one kitty slot
                Cmd::Flatten { ws: "1".into() },
                Cmd::Layout { ws: "1".into(), axis: Axis::V },
                Cmd::Flatten { ws: "A".into() },
                Cmd::Layout { ws: "A".into(), axis: Axis::V },
            ]
        );
        assert_eq!(rep.converged, ["T"]);
        assert!(rep.mismatches.is_empty(), "the diff never checks the rule: {:?}", rep.mismatches);
        assert!(mem.records.contains_key("T"));
        let n = f.log.len();
        tiling_pass(&mut f, &cfg_with(RULE), &mut mem, &[], false);
        assert_eq!(f.log.len(), n, "equal record: no converge on the next pass (a restart is the same)");
    }

    #[test]
    fn a_pinned_workspace_still_converges() {
        let mut f = docked_kitty();
        let mut mem = TilingMemory::default();
        tiling_pass(&mut f, &cfg_with(RULE), &mut mem, &["T"], false);
        assert!(f.log.contains(&Cmd::Float { id: 105 }));
    }

    #[test]
    fn inert_rule_converges_nothing_but_a_removal_still_retiles() {
        let mut f = docked_kitty();
        let ds = desk3();
        let mut mem = TilingMemory::default();
        let r = resolve(&cfg_with(RULE), &ds, None);
        run_pass(&mut f, &r, &ds, &BTreeSet::new(), &AtomicBool::new(false), Some(tmem(&mut mem)), false).unwrap();
        assert!(!f.log.iter().any(|c| matches!(c, Cmd::Float { .. } | Cmd::Tile { .. })), "inert: no first run");
        tiling_pass(&mut f, &cfg_with(RULE), &mut mem, &[], false); // live: first run floats 105 and 300
        let n = f.log.len();
        let removed = resolve(&cfg(), &ds, None);
        run_pass(&mut f, &removed, &ds, &BTreeSet::new(), &AtomicBool::new(false), Some(tmem(&mut mem)), false).unwrap();
        assert_eq!(f.log[n..], [Cmd::Tile { id: 105 }, Cmd::Tile { id: 300 }], "V20: removal needs no events");
        assert_eq!(mem, TilingMemory::default());
    }

    #[test]
    fn edit_and_profile_switch_converge_removal_retiles() {
        let mut f = docked_kitty();
        let mut mem = TilingMemory::default();
        tiling_pass(&mut f, &cfg_with(RULE), &mut mem, &[], false);
        // A profile matching desk3 raises kitty's limit: the effective rule changed.
        let prof = format!("{RULE}\n[[profile]]\nname = \"desk3\"\nwhen = {{ count = 3 }}\n[[profile.exclusive-tiling]]\nworkspaces = [\"T\"]\ntiling-allowlist = [{{ app = \"net.kovidgoyal.kitty\" }}]\n");
        let n = f.log.len();
        let rep = tiling_pass(&mut f, &cfg_with(&prof), &mut mem, &[], false);
        assert_eq!(f.log[n..], [Cmd::Tile { id: 300 }], "rule-floated kitty now admitted");
        assert_eq!(rep.converged, ["T"]);
        // Rule removed: the rule's own floats re-tile, its record goes.
        let n = f.log.len();
        tiling_pass(&mut f, &cfg(), &mut mem, &[], false);
        assert_eq!(f.log[n..], [Cmd::Tile { id: 105 }]);
        assert_eq!(mem, TilingMemory::default());
    }

    #[test]
    fn an_aborted_converge_is_redone() {
        let mut f = docked_kitty();
        pass(&mut f, &[]); // placement and layout settle first
        let n = f.log.len();
        let mut mem = TilingMemory::default();
        let rep = tiling_pass(&mut f, &cfg_with(RULE), &mut mem, &[], true);
        assert!(rep.aborted && f.log.len() == n);
        assert!(mem.records.is_empty(), "record moves only when the converge completes");
        tiling_pass(&mut f, &cfg_with(RULE), &mut mem, &[], false);
        assert_eq!(f.log[n..], [Cmd::Float { id: 105 }, Cmd::Float { id: 300 }]);
    }

    #[test]
    fn a_failed_converge_command_is_a_pass_error() {
        let mut mem = TilingMemory::default();
        let ds = desk3();
        let r = resolve(&cfg_with(RULE), &ds, None);
        let mut fake_err = FailTile(docked_kitty()); // e.g. the window closed after the read
        let err = run_pass(&mut fake_err, &r, &ds, &BTreeSet::new(), &AtomicBool::new(false), Some(tmem(&mut mem)), true).unwrap_err();
        assert!(format!("{err:#}").contains("layout floating --window-id 105"), "{err:#}");
        assert!(mem.records.is_empty());
    }

    // ---------- workspace template rebuild (T36) ----------

    /// Built-in wants `h`, the portrait flattens to `v`; `C` on the built-in gets `v[LINE, h[IGCL, Msgr]]`,
    /// so a layout check that looked at `C` would report its root.
    const TPL: &str = r#"
[[layout]]
when = { portrait = true }
orientation = "v"
flatten = true
[[layout]]
when = { builtin = true }
orientation = "h"
flatten = false
[[workspace-template]]
workspaces = ["C"]
when = { builtin = true }
root = "v"
tree = [{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]
"#;

    fn tpl_cfg(extra: &str) -> crate::config::Config {
        parse(&format!("{TPL}{extra}")).unwrap().config
    }

    /// `C` on the built-in (2) with LINE 44, IGCL 10, Messenger 49, flat under an `h` root.
    fn tpl_fake(monitor: u32) -> FakeAero {
        let mut f = FakeAero::new(&desk3(), &[("C", monitor, true, 0, Axis::H)], "C");
        f.add_window("C", 44, "line", "LINE", false);
        f.add_window("C", 10, "igcl", "IGCL", false);
        f.add_window("C", 49, "msgr", "Messenger", false);
        f
    }

    fn built() -> Tree {
        Tree::Split(Axis::V, vec![Tree::Win(44), Tree::Split(Axis::H, vec![Tree::Win(10), Tree::Win(49)])])
    }

    /// Persisted template records plus every save the pass made, newest last.
    #[derive(Default)]
    struct Disk {
        records: TemplateRecords,
        saves: Vec<TemplateRecords>,
    }

    fn tpass(f: &mut dyn Aero, cfg: &crate::config::Config, disk: &mut Disk, pinned: &[&str], abort: &AtomicBool) -> Result<PassReport> {
        let ds = desk3();
        let r = resolve(cfg, &ds, None);
        let pinned = pinned.iter().map(|s| s.to_string()).collect();
        let mut tiling = TilingMemory::default();
        let saves = &mut disk.saves;
        let mut save = |recs: &TemplateRecords| saves.push(recs.clone());
        let mem = Memory { tiling: &mut tiling, templates: &mut disk.records, save: &mut save };
        run_pass(f, &r, &ds, &pinned, abort, Some(mem), true)
    }

    fn ok_pass(f: &mut dyn Aero, cfg: &crate::config::Config, disk: &mut Disk, pinned: &[&str]) -> PassReport {
        tpass(f, cfg, disk, pinned, &AtomicBool::new(false)).unwrap()
    }

    fn template_cmds(log: &[Cmd]) -> usize {
        log.iter().filter(|c| matches!(c, Cmd::MoveWindow { .. } | Cmd::JoinWith { .. })).count()
    }

    #[test]
    fn first_run_rebuilds_and_the_layout_rule_leaves_the_workspace_alone() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert_eq!(f.tree("C"), built());
        assert_eq!(rep.rebuilt, ["C"]);
        assert!(rep.mismatches.is_empty(), "no mismatch for an applied template: {:?}", rep.mismatches);
        assert!(!f.log.contains(&Cmd::Layout { ws: "C".into(), axis: Axis::H }), "the h rule must not touch C: {:?}", f.log);
        assert_eq!(disk.saves.last(), Some(&disk.records), "saved after the last command");
        assert!(disk.records.contains_key("C"));
        // Verify-only uses the same diff: the v root on an h monitor is not a mismatch there either.
        let r = resolve(&tpl_cfg(""), &desk3(), None);
        assert!(diff(&r, &f.windows().unwrap(), &BTreeSet::new(), &BTreeSet::new()).is_empty());
        f.log.clear();
        let again = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert!(f.log.is_empty() && again.rebuilt.is_empty(), "equal record: nothing to do: {:?}", f.log);
    }

    #[test]
    fn a_daemon_restart_sends_no_commands() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        let mut restarted = Disk { records: disk.saves.last().unwrap().clone(), saves: vec![] };
        f.log.clear();
        ok_pass(&mut f, &tpl_cfg(""), &mut restarted, &[]);
        assert!(f.log.is_empty() && restarted.saves.is_empty(), "{:?}", f.log);
    }

    #[test]
    fn a_converge_with_commands_drops_the_record_and_one_without_keeps_it() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        let ruled = tpl_cfg("[[exclusive-tiling]]\nworkspaces = [\"C\"]\ntiling-allowlist = [{ app = \"line\" }, { app = \"igcl\" }]\n");
        f.log.clear();
        let rep = ok_pass(&mut f, &ruled, &mut disk, &[]);
        assert!(f.log.contains(&Cmd::Float { id: 49 }) && rep.rebuilt == ["C"], "V52: {:?}", f.log);
        assert_eq!(f.tree("C"), Tree::Split(Axis::V, vec![Tree::Win(44), Tree::Win(10)]));
        // A fresh memory makes the rule converge again, now with nothing to float or tile.
        f.log.clear();
        let rep = ok_pass(&mut f, &ruled, &mut disk, &[]);
        assert_eq!(rep.converged, ["C"]);
        assert!(f.log.is_empty() && rep.rebuilt.is_empty(), "no command, no drop: {:?}", f.log);
    }

    #[test]
    fn a_template_edit_rebuilds() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        let edited = parse(&TPL.replace(r#"tree = [{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]"#, r#"tree = [[{ app = "igcl" }, { app = "msgr" }], { app = "line" }]"#)).unwrap().config;
        f.log.clear();
        let rep = ok_pass(&mut f, &edited, &mut disk, &[]);
        assert_eq!(rep.rebuilt, ["C"]);
        assert_eq!(f.tree("C"), Tree::Split(Axis::V, vec![Tree::Split(Axis::H, vec![Tree::Win(10), Tree::Win(49)]), Tree::Win(44)]));
    }

    #[test]
    fn dock_undock_dock_rebuilds_on_every_return_to_the_builtin() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        let i = f.ws.iter().position(|w| w.name == "C").unwrap();
        for _ in 0..2 {
            f.ws[i].monitor = 1; // dock: C on the portrait, whose layout rule owns it
            f.log.clear();
            let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
            assert_eq!(template_cmds(&f.log), 0, "{:?}", f.log);
            assert!(rep.rebuilt.is_empty() && rep.mismatches.is_empty(), "{:?}", rep.mismatches);
            assert!(disk.records.is_empty() && disk.saves.last() == Some(&TemplateRecords::new()), "stale record removed and saved");
            f.run(&Cmd::Flatten { ws: "C".into() }).unwrap(); // the user, or the rule on an h template
            f.ws[i].monitor = 2; // undock
            let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
            assert_eq!(rep.rebuilt, ["C"]);
            assert_eq!(f.tree("C"), built());
        }
    }

    #[test]
    fn when_is_judged_on_the_monitor_placement_lands_on() {
        let mut f = tpl_fake(1);
        let mut disk = Disk::default();
        let rep = ok_pass(&mut f, &tpl_cfg("[[placement]]\nworkspaces = [\"C\"]\nmonitor = { builtin = true }\n"), &mut disk, &[]);
        assert!(matches!(&f.log[0], Cmd::Move { ws, monitor: 2, .. } if ws == "C"), "{:?}", f.log);
        assert_eq!(rep.rebuilt, ["C"]);
        assert_eq!(f.tree("C"), built());
    }

    #[test]
    fn a_pinned_workspace_is_neither_rebuilt_nor_laid_out() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &["C"]);
        assert!(f.log.is_empty() && rep.rebuilt.is_empty(), "{:?}", f.log);
        assert!(disk.records.is_empty());
        // A pin made after a rebuild keeps the record (V46: unpin removes it).
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        f.log.clear();
        let i = f.ws.iter().position(|w| w.name == "C").unwrap();
        f.ws[i].tree = None; // hand-made change
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &["C"]);
        assert!(f.log.is_empty() && disk.records.contains_key("C"));
    }

    #[test]
    fn removing_the_template_drops_the_record_without_commands() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        f.log.clear();
        let gone = parse(&TPL[..TPL.find("[[workspace-template]]").unwrap()]).unwrap().config;
        ok_pass(&mut f, &gone, &mut disk, &[]);
        assert_eq!(template_cmds(&f.log), 0, "V50: {:?}", f.log);
        assert!(disk.records.is_empty());
    }

    #[test]
    fn a_command_failing_halfway_leaves_no_record_and_the_repass_rebuilds() {
        let mut f = Trip { f: tpl_fake(2), on: |c| matches!(c, Cmd::JoinWith { .. }), trap: Trap::Fail, abort: None };
        let mut disk = Disk::default();
        let err = tpass(&mut f, &tpl_cfg(""), &mut disk, &[], &AtomicBool::new(false)).unwrap_err();
        assert!(format!("{err:#}").contains("join-with"), "{err:#}");
        assert!(disk.records.is_empty() && disk.saves.iter().all(|s| s.is_empty()));
        let mut f = f.f;
        f.log.clear();
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert_eq!(rep.rebuilt, ["C"]);
        assert_eq!(f.log[0], Cmd::Flatten { ws: "C".into() }, "a full rebuild from the top");
        assert_eq!(f.tree("C"), built());
    }

    #[test]
    fn an_abort_mid_rebuild_stops_and_leaves_no_record() {
        let abort = AtomicBool::new(false);
        let mut f = Trip { f: tpl_fake(2), on: |c| matches!(c, Cmd::MoveWindow { .. }), trap: Trap::Abort, abort: Some(&abort) };
        let mut disk = Disk::default();
        ok_pass(&mut f.f, &tpl_cfg(""), &mut disk, &[]);
        disk.records.clear(); // force a rebuild
        f.f.log.clear();
        let rep = tpass(&mut f, &tpl_cfg(""), &mut disk, &[], &abort).unwrap();
        assert!(rep.aborted && rep.rebuilt.is_empty());
        assert_eq!(template_cmds(&f.f.log), 1, "nothing after the abort: {:?}", f.f.log);
        assert!(disk.records.is_empty());
    }

    // ---------- drift (T43, V56) ----------

    /// `C` built, then regrouped by hand: IGCL and Messenger out of their h-stack into the v root.
    fn drifted_by_hand(f: &mut FakeAero, disk: &mut Disk) {
        ok_pass(f, &tpl_cfg(""), disk, &[]);
        f.set_tree("C", &Tree::Split(Axis::V, vec![Tree::Win(44), Tree::Win(10), Tree::Win(49)]), 10);
        f.log.clear();
    }

    #[test]
    fn v56_a_drifted_tree_with_an_equal_record_rebuilds() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        drifted_by_hand(&mut f, &mut disk);
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert_eq!(rep.rebuilt, ["C"], "V40 (d): {:?}", f.log);
        assert_eq!(f.tree("C"), built());
        assert!(rep.stuck.is_empty() && !disk.records["C"].stuck);
        f.log.clear();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert_eq!(template_cmds(&f.log), 0, "rebuilt tree does not drift: {:?}", f.log);
    }

    #[test]
    fn v56_drift_a_rebuild_cannot_fix_rebuilds_once_then_waits_for_the_record_to_change() {
        let mut f = Trip { f: tpl_fake(2), on: |c| matches!(c, Cmd::JoinWith { .. }), trap: Trap::Swallow, abort: None };
        let mut disk = Disk::default();
        drifted_by_hand(&mut f.f, &mut disk);
        let rep = tpass(&mut f, &tpl_cfg(""), &mut disk, &[], &AtomicBool::new(false)).unwrap();
        assert_eq!(rep.rebuilt, ["C"]);
        assert_eq!(rep.stuck, ["C"], "the re-read still drifts");
        assert!(disk.records["C"].stuck && disk.saves.last().unwrap()["C"].stuck, "marked and saved");
        f.f.log.clear();
        let rep = tpass(&mut f, &tpl_cfg(""), &mut disk, &[], &AtomicBool::new(false)).unwrap();
        assert_eq!(template_cmds(&f.f.log), 0, "no loop: {:?}", f.f.log);
        assert!(rep.rebuilt.is_empty() && rep.stuck.is_empty());
        // A new window changes the record: that rebuild leaves an unmarked one.
        f.f.add_window("C", 50, "zed", "Zed", false);
        let rep = tpass(&mut f, &tpl_cfg(""), &mut disk, &[], &AtomicBool::new(false)).unwrap();
        assert_eq!(rep.rebuilt, ["C"]);
        assert!(!disk.records["C"].stuck && rep.stuck.is_empty(), "a windows-changed rebuild is not judged for stuck");
    }

    #[test]
    fn v56_a_closed_window_ends_the_stuck_mark() {
        let mut recs = TemplateRecords::from([(
            "C".to_string(),
            TemplateRecord { fingerprint: "f".into(), slots: BTreeMap::from([("1".to_string(), vec![44, 10])]), rest: vec![], stuck: true },
        )]);
        assert!(!template::forget(&mut recs, 99) && recs["C"].stuck, "not held: unchanged");
        assert!(template::forget(&mut recs, 10) && !recs["C"].stuck);
    }

    #[test]
    fn v57_a_close_then_a_pass_sends_no_template_command() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        f.close_window(49);
        template::forget(&mut disk.records, 49);
        assert_eq!(f.tree("C"), Tree::Split(Axis::V, vec![Tree::Win(44), Tree::Split(Axis::H, vec![Tree::Win(10)])]), "normalization off");
        f.log.clear();
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert!(f.log.is_empty() && rep.rebuilt.is_empty(), "V40, V57: {:?}", f.log);
    }

    #[test]
    fn v56_a_pin_keeps_the_hand_made_tree() {
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        drifted_by_hand(&mut f, &mut disk);
        let hand = f.tree("C");
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &["C"]);
        assert!(f.log.is_empty() && rep.rebuilt.is_empty(), "V46: {:?}", f.log);
        assert_eq!(f.tree("C"), hand);
        let r = resolve(&tpl_cfg(""), &desk3(), None);
        let pinned = BTreeSet::from(["C".to_string()]);
        let (s, d) = (f.windows().unwrap(), f.window_details().unwrap());
        assert!(template_mismatches(&r, &s, &pinned, &disk.records, &d, &BTreeSet::new()).is_empty(), "nor a verify mismatch");
        assert_eq!(template_mismatches(&r, &s, &BTreeSet::new(), &disk.records, &d, &BTreeSet::new()), ["workspace C tree drifted"]);
    }

    #[test]
    fn v56_drift_is_not_judged_where_when_fails() {
        // Docked to the portrait: the template does not apply, the `[[layout]]` rule flattens.
        let mut f = tpl_fake(2);
        let mut disk = Disk::default();
        drifted_by_hand(&mut f, &mut disk);
        let i = f.ws.iter().position(|w| w.name == "C").unwrap();
        f.ws[i].monitor = 1;
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert!(rep.rebuilt.is_empty() && template_cmds(&f.log) == 0, "{:?}", f.log);
    }

    enum Trap {
        Fail,
        Abort,
        /// Answers ok without running it: AeroSpace takes the command and leaves the tree as is.
        Swallow,
        /// Refuses it, and AeroSpace's template store stops answering right after.
        Down,
    }

    /// FakeAero that fails, or raises the abort flag, on the commands `on` picks.
    struct Trip<'a> {
        f: FakeAero,
        on: fn(&Cmd) -> bool,
        trap: Trap,
        abort: Option<&'a AtomicBool>,
    }
    impl Aero for Trip<'_> {
        fn monitors(&mut self) -> Result<Vec<crate::world::AeroMonitor>> {
            self.f.monitors()
        }
        fn windows(&mut self) -> Result<Snapshot> {
            self.f.windows()
        }
        fn workspaces(&mut self) -> Result<Vec<crate::world::WorkspaceRow>> {
            self.f.workspaces()
        }
        fn window_details(&mut self) -> Result<Vec<crate::world::WinInfo>> {
            self.f.window_details()
        }
        fn templates(&mut self) -> crate::native::Probe {
            self.f.templates()
        }
        fn run(&mut self, cmd: &Cmd) -> Result<(), String> {
            if (self.on)(cmd) {
                match self.trap {
                    Trap::Fail => return Err("Invalid window-id".into()),
                    Trap::Abort => self.abort.unwrap().store(true, Ordering::SeqCst),
                    Trap::Swallow => return Ok(()),
                    Trap::Down => {
                        self.f.fail_templates = true;
                        return Err("Stale template generation".into());
                    }
                }
            }
            self.f.run(cmd)
        }
        fn subscribe(&mut self, sink: crate::aero::Sink) -> Result<crate::aero::Subscription> {
            self.f.subscribe(sink)
        }
    }

    /// FakeAero whose window-id commands fail.
    struct FailTile(FakeAero);
    impl Aero for FailTile {
        fn monitors(&mut self) -> Result<Vec<crate::world::AeroMonitor>> {
            self.0.monitors()
        }
        fn windows(&mut self) -> Result<Snapshot> {
            self.0.windows()
        }
        fn workspaces(&mut self) -> Result<Vec<crate::world::WorkspaceRow>> {
            self.0.workspaces()
        }
        fn window_details(&mut self) -> Result<Vec<crate::world::WinInfo>> {
            self.0.window_details()
        }
        fn templates(&mut self) -> crate::native::Probe {
            self.0.templates()
        }
        fn run(&mut self, cmd: &Cmd) -> Result<(), String> {
            match cmd {
                Cmd::Float { .. } | Cmd::Tile { .. } => Err("Invalid window-id".into()),
                c => self.0.run(c),
            }
        }
        fn subscribe(&mut self, sink: crate::aero::Sink) -> Result<crate::aero::Subscription> {
            self.0.subscribe(sink)
        }
    }

    #[test]
    fn dry_run_predicts_the_rebuild_after_the_converge() {
        // C's rule floats Messenger first; the rebuild then sees LINE and IGCL only (V44, V45).
        let cfg = tpl_cfg("\n[[exclusive-tiling]]\nworkspaces = [\"C\"]\ntiling-allowlist = [{ app = \"line\" }, { app = \"igcl\" }]\n");
        let mut f = tpl_fake(2);
        let ds = desk3();
        let r = resolve(&cfg, &ds, None);
        let details = f.window_details().unwrap();
        let plans: Vec<Plan> =
            tiling::plan_converge(&r.exclusive_tiling, &TilingMemory::default(), &details).into_iter().filter(|p| tiling::runnable(p, true)).collect();
        let mut disk = Disk::default();
        let (predicted, rebuilds) = dry_run(&r, &f.windows().unwrap(), &ds, &BTreeSet::new(), &plans, &disk.records, &details, &[], &BTreeSet::new());
        assert_eq!(rebuilds.len(), 1);
        assert_eq!(rebuilds[0].why, Some(template::Pending::FirstRun));
        assert_eq!(rebuilds[0].record.slots["2.2"], Vec::<u32>::new(), "Messenger floats before the rebuild");
        ok_pass(&mut f, &cfg, &mut disk, &[]);
        assert_eq!(predicted, f.log);
        assert_eq!(disk.records["C"], rebuilds[0].record);
        let (cmds, rebuilds) = dry_run(&r, &f.windows().unwrap(), &ds, &BTreeSet::new(), &[], &disk.records, &f.window_details().unwrap(), &[], &BTreeSet::new());
        assert!(cmds.is_empty() && rebuilds.is_empty(), "steady state: {cmds:?}");
    }

    // ---------- native workspace templates (T50) ----------

    /// `tpl_fake` on a fork AeroSpace that holds templates, behind the guard.
    fn native_fake(monitor: u32) -> native::Guarded<FakeAero> {
        native::Guarded::new(tpl_fake(monitor).with_native("S1"))
    }

    /// Tree commands on `C`: everything a legacy writer sends there (V63).
    fn tree_cmds_on_c(log: &[Cmd]) -> Vec<&Cmd> {
        log.iter()
            .filter(|c| match c {
                Cmd::Flatten { ws } | Cmd::Layout { ws, .. } | Cmd::LayoutKind { ws, .. } => ws == "C",
                Cmd::MoveWindow { .. } | Cmd::JoinWith { .. } => true,
                _ => false,
            })
            .collect()
    }

    fn applies(log: &[Cmd]) -> usize {
        log.iter().filter(|c| matches!(c, Cmd::ApplyTemplate { ws } if ws == "C")).count()
    }

    #[test]
    fn v59_the_first_pass_pushes_then_applies_and_the_next_pass_sends_nothing() {
        let mut f = native_fake(2);
        let mut disk = Disk::default();
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert!(matches!(&f.log[..], [Cmd::PushTemplate { ws, payload }, Cmd::ApplyTemplate { .. }] if ws == "C" && payload.generation == 0 && payload.server_instance == "S1"), "{:?}", f.log);
        assert!(tree_cmds_on_c(&f.log).is_empty(), "{:?}", f.log);
        assert_eq!(f.tree("C"), built(), "AeroSpace built it");
        assert_eq!((rep.rebuilt.as_slice(), f.guard.owned().len()), (["C".to_string()].as_slice(), 1));
        assert!(disk.records.contains_key("C"), "the record follows the --apply (V61 b)");
        f.log.clear();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert!(f.log.is_empty(), "stored = wanted and record equal: {:?}", f.log);
        assert_eq!(f.guard.line(&resolve(&tpl_cfg(""), &desk3(), None).templates[0].template, &BTreeSet::new()), "owned (generation 0)");
    }

    #[test]
    fn v60_a_push_refused_once_rereads_and_retries_with_the_fresh_instance() {
        let mut f = native_fake(2);
        f.replace_on_push = Some(crate::testutil::FakeNative { instance: "S2".into(), store: Default::default() });
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        let pushes: Vec<&Cmd> = f.log.iter().filter(|c| matches!(c, Cmd::PushTemplate { .. })).collect();
        assert!(matches!(pushes[..], [Cmd::PushTemplate { payload: a, .. }, Cmd::PushTemplate { payload: b, .. }] if a.server_instance == "S1" && b.server_instance == "S2"), "{pushes:?}");
        assert_eq!(f.guard.synced.support, Native::Present { instance: "S2".into() });
        assert!(f.guard.owned().contains("C") && tree_cmds_on_c(&f.log).is_empty(), "{:?}", f.log);
    }

    const D_TPL: &str = "[[workspace-template]]\nworkspaces = [\"D\"]\nroot = \"h\"\ntree = [{ app = \"x\" }]\n";

    /// `C` already synced on S1; AeroSpace restarts as S2 right before the push for `D` lands.
    fn c_held_then_restart(cfg: &crate::config::Config) -> native::Guarded<FakeAero> {
        let mut f = native_fake(2);
        let c = resolve(cfg, &desk3(), None).templates.iter().find(|d| d.template.workspace == "C").unwrap().template.clone();
        let held = crate::testutil::FakeTemplate { generation: 0, template: Some(native::export(&c).unwrap()), membership: None };
        f.native.as_mut().unwrap().store.insert("C".into(), held);
        f.replace_on_push = Some(crate::testutil::FakeNative { instance: "S2".into(), store: Default::default() });
        f
    }

    #[test]
    fn v60_a_retry_on_a_new_server_instance_recomputes_ownership_from_the_fresh_listing() {
        let cfg = tpl_cfg(D_TPL);
        let mut f = c_held_then_restart(&cfg);
        let mut disk = Disk::default();
        ok_pass(&mut f, &cfg, &mut disk, &[]);
        let held: BTreeSet<String> = f.native.as_ref().unwrap().store.iter().filter(|(_, e)| e.template.is_some()).map(|(ws, _)| ws.clone()).collect();
        assert_eq!(f.native.as_ref().unwrap().instance, "S2");
        assert_eq!(f.guard.owned(), held, "owned = what the new server holds: {:?}", f.log);
        assert_eq!(held, BTreeSet::from(["C".to_string(), "D".to_string()]), "S2 got both: {:?}", f.log);
    }

    #[test]
    fn v60_a_refused_push_whose_retry_probe_fails_owns_nothing() {
        let cfg = tpl_cfg(D_TPL);
        let mut fake = c_held_then_restart(&cfg).inner;
        fake.replace_on_push = None;
        let mut f = native::Guarded::new(Trip { f: fake, on: |c| matches!(c, Cmd::PushTemplate { ws, .. } if ws == "D"), trap: Trap::Down, abort: None });
        ok_pass(&mut f, &cfg, &mut Disk::default(), &[]);
        assert_eq!((f.guard.owned(), &f.guard.synced.support), (BTreeSet::new(), &Native::Unknown), "C was held by a listing no probe confirmed: {:?}", f.f.log);
        assert!(applies(&f.f.log) == 0 && template_cmds(&f.f.log) > 0, "legacy recipe on C: {:?}", f.f.log);
    }

    fn other_template() -> native::Exported {
        native::Exported { monitor: native::Monitor::Any, root: native::TemplateSplit { orientation: Axis::H, layout: Kind::Tiles, children: vec![native::TemplateNode::Slot { app: "zzz".into() }] } }
    }

    #[test]
    fn v59_an_exhausted_generation_leaves_that_workspace_not_owned_and_the_others_sync() {
        let mut f = native_fake(2);
        let at_max = crate::testutil::FakeTemplate { generation: u64::MAX, template: Some(other_template()), membership: None };
        f.native.as_mut().unwrap().store.insert("C".into(), at_max);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(D_TPL), &mut disk, &[]);
        assert_eq!(f.guard.owned(), BTreeSet::from(["D".to_string()]), "{:?}", f.log);
        assert_eq!(f.guard.synced.exhausted, BTreeSet::from(["C".to_string()]));
        assert!(f.log.iter().all(|c| !matches!(c, Cmd::PushTemplate { ws, .. } if ws == "C")), "no push that cannot succeed: {:?}", f.log);
    }

    #[test]
    fn v59_an_empty_snapshot_still_syncs_so_the_first_window_lands_in_the_template() {
        let mut f = native::Guarded::new(FakeAero::new(&desk3(), &[("C", 2, true, 0, Axis::H)], "C").with_native("S1"));
        let rep = ok_pass(&mut f, &tpl_cfg(""), &mut Disk::default(), &[]);
        assert!(rep.empty_snapshot);
        assert!(matches!(&f.log[..], [Cmd::PushTemplate { ws, payload }] if ws == "C" && payload.root.is_some()), "{:?}", f.log);
        assert!(f.guard.owned().contains("C"));
        f.log.clear();
        ok_pass(&mut f, &parse("").unwrap().config, &mut Disk::default(), &[]);
        assert!(matches!(&f.log[..], [Cmd::PushTemplate { ws, payload }] if ws == "C" && payload.root.is_none()), "a removed template is cleared: {:?}", f.log);
    }

    #[test]
    fn v44_an_abort_stops_the_sync_before_the_next_push_and_before_the_retry() {
        let abort = AtomicBool::new(false);
        let mut fake = tpl_fake(2).with_native("S1");
        fake.replace_on_push = Some(crate::testutil::FakeNative { instance: "S2".into(), store: Default::default() });
        let mut f = native::Guarded::new(Trip { f: fake, on: |c| matches!(c, Cmd::PushTemplate { .. }), trap: Trap::Abort, abort: Some(&abort) });
        let rep = tpass(&mut f, &tpl_cfg(D_TPL), &mut Disk::default(), &[], &abort).unwrap();
        let pushes: Vec<&Cmd> = f.f.log.iter().filter(|c| matches!(c, Cmd::PushTemplate { .. })).collect();
        assert_eq!(pushes.len(), 1, "the display changed during the first push: no D, no retry: {pushes:?}");
        assert!(rep.aborted && f.guard.owned().is_empty(), "{rep:?}");
    }

    #[test]
    fn v60_a_push_refused_because_aerospace_already_holds_the_template_owns_it() {
        let mut f = native_fake(2);
        let t = resolve(&tpl_cfg(""), &desk3(), None).templates[0].template.clone();
        let theirs = crate::testutil::FakeTemplate { generation: 5, template: Some(native::export(&t).unwrap()), membership: None };
        f.replace_on_push = Some(crate::testutil::FakeNative { instance: "S1".into(), store: BTreeMap::from([("C".to_string(), theirs)]) });
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert_eq!(f.log.iter().filter(|c| matches!(c, Cmd::PushTemplate { .. })).count(), 1, "stale, and nothing left to retry: {:?}", f.log);
        assert_eq!((f.guard.synced.owned.get("C").map(|o| o.generation), f.guard.synced.refused.get("C")), (Some(5), None), "owned at the generation AeroSpace holds");
        assert!(tree_cmds_on_c(&f.log).is_empty() && applies(&f.log) == 1, "one writer: {:?}", f.log);
    }

    #[test]
    fn v60_a_push_refused_twice_leaves_the_workspace_on_the_legacy_path() {
        let mut f = native::Guarded::new(Trip { f: tpl_fake(2).with_native("S1"), on: |c| matches!(c, Cmd::PushTemplate { .. }), trap: Trap::Fail, abort: None });
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert_eq!(f.f.log.iter().filter(|c| matches!(c, Cmd::PushTemplate { .. })).count(), 0, "the trap refuses before the fake sees it");
        assert!(f.guard.owned().is_empty());
        assert_eq!(f.guard.synced.refused["C"], "Invalid window-id");
        assert!(template_cmds(&f.f.log) > 0 && applies(&f.f.log) == 0, "legacy recipe: {:?}", f.f.log);
        assert_eq!(f.f.tree("C"), built());
    }

    #[test]
    fn v61_dock_undock_dock_sends_one_apply_per_return_and_no_tree_command_while_owned() {
        let mut f = native_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        let mut all = std::mem::take(&mut f.log);
        for round in 0..2 {
            // Docked: C sits on the landscape panel, where its `when` fails and the layout fallback
            // turns its root to `h`.
            f.run(&Cmd::Move { ws: "C".into(), monitor: 3, target: "3".into() }).unwrap();
            all.append(&mut f.log);
            ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
            assert!(!disk.records.contains_key("C"), "round {round}: stale record dropped (V41)");
            assert_eq!(applies(&f.log), 0, "round {round}: {:?}", f.log);
            assert!(f.guard.owned().contains("C"), "AeroSpace still holds it; its monitor condition is unmet");
            assert!(f.log.contains(&Cmd::Layout { ws: "C".into(), axis: Axis::H }) && f.guard.tripped == 0, "V63: owned but not applying passes the tripwire: {:?}", f.log);
            // Undocked: back on the built-in. AeroSpace does not re-project a return by itself.
            all.append(&mut f.log.clone());
            f.run(&Cmd::Move { ws: "C".into(), monitor: 2, target: "2".into() }).unwrap();
            f.log.clear();
            ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
            assert_eq!(applies(&f.log), 1, "round {round}: one --apply per return: {:?}", f.log);
            assert!(tree_cmds_on_c(&f.log).is_empty(), "round {round}: {:?}", f.log);
            assert_eq!(f.tree("C"), built(), "round {round}");
            assert!(disk.records.contains_key("C"));
            all.append(&mut f.log);
        }
        let banned: Vec<&Cmd> = all.iter().filter(|c| matches!(c, Cmd::MoveWindow { .. } | Cmd::JoinWith { .. }) || **c == Cmd::Flatten { ws: "C".into() }).collect();
        assert!(banned.is_empty(), "no flatten, move or join on C at any point while it is owned: {banned:?}");
        assert_eq!(applies(&all), 3, "the first pass, then one per return");
    }

    #[test]
    fn v62_a_refused_apply_is_not_a_pass_error_and_the_next_trigger_tries_again() {
        let mut f = native::Guarded::new(Trip { f: tpl_fake(2).with_native("S1"), on: |c| matches!(c, Cmd::ApplyTemplate { .. }), trap: Trap::Fail, abort: None });
        let mut disk = Disk::default();
        let rep = tpass(&mut f, &tpl_cfg(""), &mut disk, &[], &AtomicBool::new(false)).expect("V62: not a pass error");
        assert!(rep.mismatches.is_empty() && rep.rebuilt.is_empty(), "{rep:?}");
        assert!(rep.executed.iter().any(|e| e.cmd.ends_with("--apply") && e.error.is_some()));
        assert!(!disk.records.contains_key("C"), "no record");
        let again = ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert_eq!(again.executed.iter().filter(|e| e.cmd.ends_with("--apply")).count(), 1, "C30: no timer, the next pass tries once more: {:?}", again.executed);
        assert!(tree_cmds_on_c(&f.f.log).is_empty(), "{:?}", f.f.log);
    }

    #[test]
    fn v61_owned_drift_is_not_judged_and_a_missing_record_is_a_verify_mismatch() {
        let mut f = native_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        // A hand regroup: AeroSpace keeps it until the next arrival (C28).
        f.set_tree("C", &Tree::Split(Axis::V, vec![Tree::Win(44), Tree::Win(10), Tree::Win(49)]), 10);
        f.log.clear();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        assert!(f.log.is_empty(), "V61 c: {:?}", f.log);
        let (r, owned) = (resolve(&tpl_cfg(""), &desk3(), None), f.guard.owned());
        let (s, d) = (f.windows().unwrap(), f.window_details().unwrap());
        assert!(template_mismatches(&r, &s, &BTreeSet::new(), &disk.records, &d, &owned).is_empty());
        disk.records.clear();
        assert_eq!(template_mismatches(&r, &s, &BTreeSet::new(), &disk.records, &d, &owned), ["workspace C template not applied"], "V61 e");
    }

    #[test]
    fn v61_an_owned_workspace_with_only_floating_windows_is_no_verify_mismatch() {
        let mut f = native_fake(2);
        let mut disk = Disk::default();
        ok_pass(&mut f, &tpl_cfg(""), &mut disk, &[]);
        for w in &mut f.ws.iter_mut().find(|w| w.name == "C").unwrap().windows {
            w.floating = true;
        }
        disk.records.clear();
        let (r, owned) = (resolve(&tpl_cfg(""), &desk3(), None), f.guard.owned());
        let (s, d) = (f.windows().unwrap(), f.window_details().unwrap());
        assert!(r.applying(&s, &BTreeSet::new()).contains("C"), "still a template workspace with windows");
        assert_eq!(template_mismatches(&r, &s, &BTreeSet::new(), &disk.records, &d, &owned), Vec::<String>::new(), "a re-pass would send no --apply, so it could never settle this");
    }

    #[test]
    fn v66_absent_or_unknown_support_runs_the_legacy_pass_command_for_command() {
        let legacy = {
            let mut f = tpl_fake(2);
            ok_pass(&mut f, &tpl_cfg(""), &mut Disk::default(), &[]);
            f.log
        };
        assert!(template_cmds(&legacy) > 0, "the scenario rebuilds: {legacy:?}");
        let mut absent = native::Guarded::new(tpl_fake(2));
        ok_pass(&mut absent, &tpl_cfg(""), &mut Disk::default(), &[]);
        assert_eq!((&absent.log, &absent.guard.synced.support), (&legacy, &Native::Absent));
        let mut unknown = native::Guarded::new(tpl_fake(2).with_native("S1"));
        unknown.fail_templates = true;
        ok_pass(&mut unknown, &tpl_cfg(""), &mut Disk::default(), &[]);
        assert_eq!((&unknown.log, &unknown.guard.synced.support), (&legacy, &Native::Unknown));
    }
}
