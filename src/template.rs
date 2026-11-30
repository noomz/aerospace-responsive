//! Workspace templates (SPEC "workspace template" §G): a per-workspace rule naming the tiling
//! tree to rebuild. This module resolves which template applies to which workspace.

use crate::aero::{Cmd, Dir};
use crate::config::{Axis, Config, Kind, Node, Pred, Profile, TemplateBlock};
use crate::state::{TemplateRecord, TemplateRecords};
use crate::world::WinInfo;
use anyhow::Result;
use serde::Serialize;
use std::collections::BTreeMap;
use std::fmt;

/// A workspace's effective template. Rule identity = workspace name (V48).
#[derive(Debug, Clone, PartialEq)]
pub struct Template {
    pub workspace: String,
    pub when: Option<Pred>,
    pub root: Axis,
    pub tree: Vec<Node>,
    /// The block it came from: `top-level #1`, `profile desk3 #1`.
    pub source: String,
}

/// V48: per workspace the last block wins whole, `when` included: top-level blocks in file
/// order, then the active profile's. No per-field merge and no fallback to an earlier block
/// whose `when` would match; `when` is judged later, against the landed monitor (V42).
pub fn effective(cfg: &Config, profile: Option<&Profile>) -> Vec<Template> {
    let label = |at: String, blocks: &[TemplateBlock]| -> Vec<(String, TemplateBlock)> {
        blocks.iter().enumerate().map(|(i, b)| (format!("{at} #{}", i + 1), b.clone())).collect()
    };
    let mut blocks = label("top-level".into(), &cfg.workspace_template);
    if let Some(p) = profile {
        blocks.extend(label(format!("profile {}", p.name), &p.workspace_template));
    }
    let mut out: BTreeMap<String, Template> = BTreeMap::new();
    for (source, b) in blocks {
        for ws in &b.workspaces {
            let t = Template { workspace: ws.clone(), when: b.when.clone(), root: b.root, tree: b.tree.clone(), source: source.clone() };
            out.insert(ws.clone(), t);
        }
    }
    out.into_values().collect()
}

/// V38: window ids per slot, depth-first slot order (empty slots kept), plus the rest.
/// Every list is lowest id first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Assignment {
    pub slots: Vec<Vec<u32>>,
    pub rest: Vec<u32>,
}

/// V38: each tiled window goes to the first slot (depth-first) whose `app` equals its bundle
/// id and whose `title`, if set, matches; no match → rest. Floating windows are not counted (C23).
pub fn assign(tree: &[Node], windows: &[WinInfo]) -> Assignment {
    fn slots<'a>(nodes: &'a [Node], out: &mut Vec<&'a crate::config::Slot>) {
        for n in nodes {
            match n {
                Node::Slot(s) => out.push(s),
                Node::Container(c) => slots(c, out),
            }
        }
    }
    let mut flat = Vec::new();
    slots(tree, &mut flat);
    let mut a = Assignment { slots: vec![Vec::new(); flat.len()], rest: Vec::new() };
    let mut tiled: Vec<&WinInfo> = windows.iter().filter(|w| w.tiled()).collect();
    tiled.sort_by_key(|w| w.id);
    for w in tiled {
        match flat.iter().position(|s| s.app == w.app && s.title.as_ref().is_none_or(|t| t.is_match(&w.title))) {
            Some(i) => a.slots[i].push(w.id),
            None => a.rest.push(w.id),
        }
    }
    a
}

/// A tiling tree to build. The root is always a `Split`; its kind is tiles (V39).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Tree {
    Win(u32),
    Split(Axis, Vec<Tree>),
}

/// V39: the canonical tree for `root` + `tree` filled by `a`. A slot's windows sit side by side
/// in the slot's container, rest windows go to the end of the root. The result has no empty or
/// one-child container below the root and no same-axis nesting; a root whose only child is a
/// container takes that container's axis and children.
pub fn canonical(root: Axis, tree: &[Node], a: &Assignment) -> Tree {
    fn fill(axis: Axis, nodes: &[Node], a: &Assignment, next_slot: &mut usize) -> Tree {
        let mut kids = Vec::new();
        for n in nodes {
            match n {
                Node::Slot(_) => {
                    kids.extend(a.slots[*next_slot].iter().map(|&id| Tree::Win(id)));
                    *next_slot += 1;
                }
                Node::Container(c) => kids.push(fill(axis.opposite(), c, a, next_slot)),
            }
        }
        Tree::Split(axis, kids)
    }
    let Tree::Split(_, mut kids) = fill(root, tree, a, &mut 0) else { unreachable!() };
    kids.extend(a.rest.iter().map(|&id| Tree::Win(id)));
    normalize_root(root, kids)
}

/// Steps (1)–(3) of V39 bottom-up, so children are canonical before their parent looks at them;
/// then step (4) at the root. One pass reaches the fixed point: a spliced or promoted container
/// is already canonical.
fn normalize_root(axis: Axis, kids: Vec<Tree>) -> Tree {
    let mut kids = normalize_kids(axis, kids);
    let mut axis = axis;
    while let [Tree::Split(..)] = kids.as_slice() {
        let Some(Tree::Split(a, k)) = kids.pop() else { unreachable!() };
        (axis, kids) = (a, k);
    }
    Tree::Split(axis, kids)
}

fn normalize_kids(axis: Axis, kids: Vec<Tree>) -> Vec<Tree> {
    let mut out = Vec::new();
    for k in kids {
        let k = match k {
            Tree::Split(a, sub) => {
                let mut sub = normalize_kids(a, sub);
                match sub.len() {
                    0 => continue,
                    1 => sub.pop().unwrap(),
                    _ => Tree::Split(a, sub),
                }
            }
            w => w,
        };
        match k {
            Tree::Split(a, sub) if a == axis => out.extend(sub),
            k => out.push(k),
        }
    }
    out
}

/// V43: the commands that rebuild `t` from the workspace's windows. Empty workspace → none.
pub fn rebuild(t: &Template, windows: &[WinInfo]) -> Vec<Cmd> {
    plan(&t.workspace, &canonical(t.root, &t.tree, &assign(&t.tree, windows)))
}

/// V43 recipe (T31) for a canonical tree. It reads neither the order windows have after flatten
/// nor any most-recent child it did not set itself, and every command targets an id or `ws` (V54).
/// The axis comes from the tree, not the template: V39 step (4) may have promoted the root.
pub fn plan(ws: &str, tree: &Tree) -> Vec<Cmd> {
    let leaves = tree.leaves();
    let (Tree::Split(axis, kids), [_, rest @ ..]) = (tree, leaves.as_slice()) else { return vec![] };
    let mut cmds = vec![
        Cmd::Flatten { ws: ws.into() },
        Cmd::LayoutKind { ws: ws.into(), layout: Kind::Tiles },
        Cmd::Layout { ws: ws.into(), axis: *axis },
    ];
    // Push L2..Ln to the end in turn: on a flat root each move swaps, and at the edge it stops.
    for &id in rest {
        cmds.extend(std::iter::repeat_n(Cmd::MoveWindow { id, dir: Dir::pos(*axis) }, rest.len()));
    }
    nest(*axis, kids, &mut cmds);
    cmds
}

/// Builds each container of `kids` from its flat, contiguous leaves, then recurses into it. A
/// container takes all its leaves before any sub-container exists: a move enters a container
/// after its most-recent child, and a sub-container there (the move's own axis) would swallow it.
fn nest(parent: Axis, kids: &[Tree], cmds: &mut Vec<Cmd>) {
    for k in kids {
        let Tree::Split(axis, sub) = k else { continue };
        let leaves = k.leaves();
        // The joiner is bound last, so it is the most-recent child the next move lands after.
        cmds.push(Cmd::JoinWith { id: leaves[1], dir: Dir::neg(parent) });
        cmds.extend(leaves[2..].iter().map(|&id| Cmd::MoveWindow { id, dir: Dir::neg(parent) }));
        nest(*axis, sub, cmds);
    }
}

/// The parts of `t` that decide the built tree: `root` and `tree`, titles included. `when` and
/// the source block are left out, so moving a template between blocks, or narrowing its
/// monitor, rebuilds nothing. Plain text, so it stays stable across builds of this tool.
pub fn fingerprint(t: &Template) -> String {
    fn node(n: &Node, axis: Axis, out: &mut String) {
        match n {
            Node::Slot(s) => {
                out.push_str(&s.app);
                if let Some(re) = &s.title {
                    out.push_str(&format!(" title {:?}", re.as_str()));
                }
            }
            Node::Container(c) => nodes(axis.opposite(), c, out),
        }
    }
    fn nodes(axis: Axis, ns: &[Node], out: &mut String) {
        out.push_str(match axis {
            Axis::H => "h[",
            Axis::V => "v[",
        });
        for (i, n) in ns.iter().enumerate() {
            if i > 0 {
                out.push_str(", ");
            }
            node(n, axis, out);
        }
        out.push(']');
    }
    let mut out = String::new();
    nodes(t.root, &t.tree, &mut out);
    out
}

/// V41: the record a rebuild of `t` over `windows` would leave. Slot paths are 1-based and
/// dotted by depth (`2.1`), in the depth-first order `assign` uses.
pub fn wanted(t: &Template, windows: &[WinInfo]) -> TemplateRecord {
    fn paths(nodes: &[Node], prefix: &str, out: &mut Vec<String>) {
        for (i, n) in nodes.iter().enumerate() {
            let p = if prefix.is_empty() { (i + 1).to_string() } else { format!("{prefix}.{}", i + 1) };
            match n {
                Node::Slot(_) => out.push(p),
                Node::Container(c) => paths(c, &p, out),
            }
        }
    }
    let mut keys = Vec::new();
    paths(&t.tree, "", &mut keys);
    let a = assign(&t.tree, windows);
    TemplateRecord { fingerprint: fingerprint(t), slots: keys.into_iter().zip(a.slots).collect(), rest: a.rest, stuck: false }
}

/// Why a pass would rebuild (V40 (a), (d)); the text is explain's `record:` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pending {
    FirstRun,
    TemplateChanged,
    WindowsChanged,
    /// V56: the record is equal but the live tree is not the canonical one.
    TreeDrifted,
}

impl Pending {
    /// The dry-run block's reason: `first run`, `template changed`, `windows changed`, `tree drifted`.
    pub fn reason(self) -> &'static str {
        match self {
            Pending::FirstRun => "first run",
            Pending::TemplateChanged => "template changed",
            Pending::WindowsChanged => "windows changed",
            Pending::TreeDrifted => "tree drifted",
        }
    }
}

impl fmt::Display for Pending {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "pending: {}", self.reason())
    }
}

/// V41 pass rule: no record → rebuild; equal → nothing; differs → rebuild. The V56 `stuck`
/// mark is not compared.
pub fn pending(have: Option<&TemplateRecord>, want: &TemplateRecord) -> Option<Pending> {
    match have {
        None => Some(Pending::FirstRun),
        Some(h) if h.fingerprint != want.fingerprint => Some(Pending::TemplateChanged),
        Some(h) if h.slots != want.slots || h.rest != want.rest => Some(Pending::WindowsChanged),
        Some(_) => None,
    }
}

/// V56: a tiled window whose live parent layout is not the one the canonical tree gives it.
/// `app` = its app name, as explain lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Drift {
    pub id: u32,
    pub app: String,
    pub want: String,
    pub have: String,
}

impl fmt::Display for Drift {
    /// `IGCL: v_tiles wanted, h_tiles live` (the id when the app name is empty).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let who = if self.app.is_empty() { self.id.to_string() } else { self.app.clone() };
        write!(f, "{who}: {} wanted, {} live", self.want, self.have)
    }
}

/// The one text every surface shows for why a template rebuilds: `tree drifted (IGCL: v_tiles
/// wanted, h_tiles live)` names the first drifted window (V56); other reasons as `reason`.
pub fn reason(why: Pending, first: Option<&Drift>) -> String {
    match first {
        Some(d) => format!("{} ({d})", why.reason()),
        None => why.reason().into(),
    }
}

/// The single owner of "would a pass rebuild `t` now" (V40 a, d): the record compare (V41),
/// else drift (V56) unless the record is marked stuck or AeroSpace owns the workspace
/// (`owned`, V61 c). `wins` = `t`'s workspace windows, `want` = `wanted(t, wins)`. Returns the
/// reason and, for drift, the first drifted window in `drift`'s depth-first order.
pub fn judge(t: &Template, wins: &[WinInfo], have: Option<&TemplateRecord>, want: &TemplateRecord, owned: bool) -> (Option<Pending>, Option<Drift>) {
    if let Some(p) = pending(have, want) {
        return (Some(p), None);
    }
    if owned || have.is_some_and(|h| h.stuck) {
        return (None, None);
    }
    match drift(t, wins).into_iter().next() {
        Some(d) => (Some(Pending::TreeDrifted), Some(d)),
        None => (None, None),
    }
}

/// V56: the tiled windows of `t`'s workspace (`windows`, as `wanted` takes them) whose parent
/// layout differs from the canonical tree's, depth-first. Finds regrouping, not reordering:
/// a reorder inside one container or a swap between same-layout containers is not seen.
pub fn drift(t: &Template, windows: &[WinInfo]) -> Vec<Drift> {
    let a = assign(&t.tree, windows);
    let lone = lone_layouts(t.root, &t.tree, &a);
    layout_drift(&canonical(t.root, &t.tree, &a), windows).into_iter().filter(|d| !lone.contains(&(d.id, d.have.clone()))).collect()
}

/// V57: the layouts a lone window may show besides its canonical parent's: the `<axis>_tiles` of
/// each template container below the root that holds it and no other tiled window. V39
/// collapses such a container, but a close with normalization off leaves it (V41).
fn lone_layouts(root: Axis, tree: &[Node], a: &Assignment) -> Vec<(u32, String)> {
    fn go(axis: Axis, nodes: &[Node], a: &Assignment, next: &mut usize, nested: bool, out: &mut Vec<(u32, String)>) -> Vec<u32> {
        let mut ids = Vec::new();
        for n in nodes {
            match n {
                Node::Slot(_) => {
                    ids.extend(&a.slots[*next]);
                    *next += 1;
                }
                Node::Container(c) => ids.extend(go(axis.opposite(), c, a, next, true, out)),
            }
        }
        if let ([id], true) = (ids.as_slice(), nested) {
            out.push((*id, format!("{}_tiles", axis_word(axis))));
        }
        ids
    }
    let mut out = Vec::new();
    go(root, tree, a, &mut 0, false, &mut out);
    out
}

fn layout_drift(want: &Tree, windows: &[WinInfo]) -> Vec<Drift> {
    fn walk(t: &Tree, out: &mut Vec<(u32, Axis)>) {
        if let Tree::Split(axis, kids) = t {
            for k in kids {
                match k {
                    Tree::Win(id) => out.push((*id, *axis)),
                    split => walk(split, out),
                }
            }
        }
    }
    let mut parents = Vec::new();
    walk(want, &mut parents);
    parents
        .into_iter()
        .filter_map(|(id, axis)| {
            let w = windows.iter().find(|w| w.id == id && w.tiled())?;
            let want = format!("{}_tiles", axis_word(axis));
            (w.layout != want).then(|| Drift { id, app: w.app_name.clone(), want, have: w.layout.clone() })
        })
        .collect()
}

/// V41: runs a rebuild of `ws` so that only a completed one leaves a record. The old record is
/// removed and saved before the first command; `want` is stored and saved after the last
/// command succeeds. `run` executes one command and returns `Ok(false)` when it stopped before
/// running it (abort). A failure or abort halfway leaves no record, so the next pass rebuilds.
/// Returns true when every command ran. No commands (empty workspace) → no record.
pub fn execute(
    records: &mut TemplateRecords,
    ws: &str,
    want: TemplateRecord,
    cmds: &[Cmd],
    save: &mut dyn FnMut(&TemplateRecords),
    mut run: impl FnMut(&Cmd) -> Result<bool>,
) -> Result<bool> {
    if records.remove(ws).is_some() {
        save(records);
    }
    if cmds.is_empty() {
        return Ok(true);
    }
    for cmd in cmds {
        if !run(cmd)? {
            return Ok(false);
        }
    }
    records.insert(ws.to_string(), want);
    save(records);
    Ok(true)
}

/// V53: on a (re)connect, the workspaces whose record holds other window ids than the tiled
/// windows listed there (events missed while disconnected). A set compare, no config: an empty
/// workspace with an all-empty record is equal (V41).
pub fn stale_records(records: &TemplateRecords, windows: &[WinInfo]) -> Vec<String> {
    use std::collections::BTreeSet;
    records
        .iter()
        .filter(|(ws, rec)| {
            let held: BTreeSet<u32> = rec.slots.values().chain([&rec.rest]).flatten().copied().collect();
            let live: BTreeSet<u32> = windows.iter().filter(|w| &w.workspace == *ws && w.tiled()).map(|w| w.id).collect();
            held != live
        })
        .map(|(ws, _)| ws.clone())
        .collect()
}

/// V41: a closed window leaves every record it is in; no commands. True when one changed.
pub fn forget(records: &mut TemplateRecords, id: u32) -> bool {
    let mut changed = false;
    for rec in records.values_mut() {
        let mut here = false;
        for list in rec.slots.values_mut().chain([&mut rec.rest]) {
            let before = list.len();
            list.retain(|x| *x != id);
            here |= list.len() != before;
        }
        rec.stuck &= !here; // V56: a new window set ends the stuck mark
        changed |= here;
    }
    changed
}

/// `explain`'s view of one workspace's template (I.tpl.cli.explain). Plain strings, so it
/// serializes as is for `--json`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct View {
    pub workspace: String,
    pub root: &'static str,
    /// The `when` predicate in words (`builtin`), `None` when absent.
    pub when: Option<String>,
    pub source: String,
    /// The monitor the workspace is on now, `None` when AeroSpace lists no such workspace.
    pub monitor: Option<String>,
    pub applies: bool,
    /// `up to date` | `pending: <reason>` | `not applied: when does not match <monitor>` |
    /// `not applied: pinned`. Drift reads `pending: tree drifted (IGCL: v_tiles wanted, h_tiles live)`.
    pub record: String,
    /// V56: the first drifted window while `record` is `pending: tree drifted`.
    pub drift: Option<Drift>,
    /// I.nat.cli.explain: `owned (generation G)` | `not exported: title slot` | `not exported:
    /// when <pred>` | `not owned: <why>` | `absent` | `unknown`.
    pub native: String,
    pub tree: Vec<Row>,
    pub rest: Vec<Win>,
}

/// One node of the template tree: a container (`label` = its axis) or a slot (`label` = its app,
/// plus the title pattern) with the windows assigned to it now.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Row {
    /// `1`, `2`, `2.1`: the record's slot paths.
    pub path: String,
    pub depth: usize,
    pub slot: bool,
    pub label: String,
    pub windows: Vec<Win>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Win {
    pub id: u32,
    pub app_name: String,
}

/// Every effective template against where its workspace is now. `monitor_of` = each
/// workspace's monitor id (AeroSpace's workspace rows, so an empty workspace has one too).
/// `owned` = the workspaces AeroSpace holds the template of (V60); `native` = each template's
/// `native:` line (I.nat.cli.explain).
#[allow(clippy::too_many_arguments)]
pub fn view(
    decisions: &[crate::rules::TemplateDecision],
    records: &TemplateRecords,
    pinned: &std::collections::BTreeSet<String>,
    owned: &std::collections::BTreeSet<String>,
    native: &dyn Fn(&Template) -> String,
    monitor_of: &BTreeMap<String, u32>,
    displays: &[crate::display::Display],
    details: &[WinInfo],
) -> Vec<View> {
    fn rows(nodes: &[Node], axis: Axis, prefix: &str, depth: usize, slots: &mut std::slice::Iter<'_, Vec<u32>>, win: &dyn Fn(u32) -> Win, out: &mut Vec<Row>) {
        for (i, n) in nodes.iter().enumerate() {
            let path = if prefix.is_empty() { (i + 1).to_string() } else { format!("{prefix}.{}", i + 1) };
            match n {
                Node::Slot(s) => {
                    let label = s.title.as_ref().map_or(s.app.clone(), |t| format!("{} title~{:?}", s.app, t.as_str()));
                    let windows = slots.next().map_or(vec![], |ids| ids.iter().map(|&id| win(id)).collect());
                    out.push(Row { path, depth, slot: true, label, windows });
                }
                Node::Container(c) => {
                    let sub = axis.opposite();
                    out.push(Row { path: path.clone(), depth, slot: false, label: axis_word(sub).into(), windows: vec![] });
                    rows(c, sub, &path, depth + 1, slots, win, out);
                }
            }
        }
    }
    decisions
        .iter()
        .map(|d| {
            let t = &d.template;
            let wins: Vec<WinInfo> = details.iter().filter(|w| w.workspace == t.workspace).cloned().collect();
            let win = |id: u32| Win { id, app_name: wins.iter().find(|w| w.id == id).map_or(String::new(), |w| w.app_name.clone()) };
            let want = wanted(t, &wins);
            let at = monitor_of.get(&t.workspace).copied();
            let name = at.map(|m| displays.iter().find(|x| x.aero_id == m).map_or(format!("monitor {m}"), |x| x.aero_name.clone()));
            let when_ok = at.is_some_and(|m| d.monitors.contains(&m));
            let (record, drift) = if !when_ok {
                (format!("not applied: when does not match {}", name.as_deref().unwrap_or("(no monitor)")), None)
            } else if pinned.contains(&t.workspace) {
                ("not applied: pinned".into(), None)
            } else {
                let (why, first) = judge(t, &wins, records.get(&t.workspace), &want, owned.contains(&t.workspace));
                (why.map_or("up to date".into(), |p| format!("pending: {}", reason(p, first.as_ref()))), first)
            };
            let mut tree = vec![];
            let a = assign(&t.tree, &wins); // depth-first, unlike the record's path-keyed map
            rows(&t.tree, t.root, "", 0, &mut a.slots.iter(), &win, &mut tree);
            View {
                workspace: t.workspace.clone(),
                root: axis_word(t.root),
                when: t.when.as_ref().map(pred_words),
                source: t.source.clone(),
                monitor: name,
                applies: when_ok && !pinned.contains(&t.workspace),
                record,
                drift,
                native: native(t),
                tree,
                rest: a.rest.iter().map(|&id| win(id)).collect(),
            }
        })
        .collect()
}

fn axis_word(a: Axis) -> &'static str {
    match a {
        Axis::H => "h",
        Axis::V => "v",
    }
}

/// `{ builtin = true, portrait = false }` → `builtin !portrait`; other values as `key value`.
pub(crate) fn pred_words(p: &Pred) -> String {
    let Ok(serde_json::Value::Object(m)) = serde_json::to_value(p) else { return String::new() };
    let words: Vec<String> = m
        .iter()
        .map(|(k, v)| match v {
            serde_json::Value::Bool(true) => k.clone(),
            serde_json::Value::Bool(false) => format!("!{k}"),
            v => format!("{k} {v}"),
        })
        .collect();
    words.join(" ")
}

impl Tree {
    /// Window ids, depth-first.
    pub fn leaves(&self) -> Vec<u32> {
        match self {
            Tree::Win(id) => vec![*id],
            Tree::Split(_, kids) => kids.iter().flat_map(Tree::leaves).collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;

    fn get<'a>(ts: &'a [Template], ws: &str) -> &'a Template {
        ts.iter().find(|t| t.workspace == ws).unwrap_or_else(|| panic!("no template for {ws}"))
    }

    const TWO_BLOCKS: &str = r#"
[[workspace-template]]
workspaces = ["C", "D"]
root = "h"
tree = [{ app = "a" }, { app = "b" }]

[[workspace-template]]
workspaces = ["C"]
when = { builtin = true }
root = "v"
tree = [{ app = "z" }]

[[profile]]
name = "desk3"
when = {}

[[profile.workspace-template]]
workspaces = ["D"]
root = "v"
tree = [{ app = "p" }]
"#;

    #[test]
    fn one_block_names_many_workspaces_with_one_source() {
        let cfg = parse("[[workspace-template]]\nworkspaces = [\"C\", \"D\"]\nroot = \"h\"\ntree = [{ app = \"a\" }]\n").unwrap().config;
        let ts = effective(&cfg, None);
        assert_eq!(ts.len(), 2);
        assert_eq!((get(&ts, "C").source.as_str(), get(&ts, "D").source.as_str()), ("top-level #1", "top-level #1"));
        assert_eq!(get(&ts, "C").tree, get(&ts, "D").tree);
    }

    #[test]
    fn last_block_wins_whole_when_included_and_names_its_source() {
        let cfg = parse(TWO_BLOCKS).unwrap().config;
        let ts = effective(&cfg, None);
        let c = get(&ts, "C");
        assert_eq!((c.root, c.source.as_str()), (Axis::V, "top-level #2"));
        assert_eq!(c.tree.len(), 1);
        // Block #1's `when`-less template does not survive as a fallback for other monitors.
        assert_eq!(c.when.as_ref().and_then(|w| w.builtin), Some(true));
        assert_eq!(get(&ts, "D").source, "top-level #1", "block #2 leaves D alone");
    }

    #[test]
    fn the_active_profile_comes_after_top_level() {
        let cfg = parse(TWO_BLOCKS).unwrap().config;
        let ts = effective(&cfg, Some(&cfg.profile[0]));
        let d = get(&ts, "D");
        assert_eq!((d.root, d.source.as_str()), (Axis::V, "profile desk3 #1"));
        assert_eq!(get(&ts, "C").source, "top-level #2", "profile leaves C alone");
        assert_eq!(get(&effective(&cfg, None), "D").source, "top-level #1", "inactive profile adds nothing");
    }

    fn tpl(root: &str, tree: &str) -> Template {
        let src = format!("[[workspace-template]]\nworkspaces = [\"X\"]\nroot = \"{root}\"\ntree = {tree}\n");
        effective(&parse(&src).unwrap().config, None).remove(0)
    }

    fn win(id: u32, app: &str, title: &str, layout: &str) -> WinInfo {
        WinInfo { id, workspace: "X".into(), app: app.into(), app_name: app.into(), title: title.into(), layout: layout.into() }
    }

    fn tiled(id: u32, app: &str) -> WinInfo {
        win(id, app, "", "h_tiles")
    }

    fn built(t: &Template, ws: &[WinInfo]) -> Tree {
        canonical(t.root, &t.tree, &assign(&t.tree, ws))
    }

    use Tree::{Split, Win};

    #[test]
    fn first_slot_wins_and_title_narrows() {
        let t = tpl("h", r#"[{ app = "m", title = "^inbox" }, { app = "m" }, { app = "m", title = "never" }]"#);
        let ws = [win(3, "m", "Inbox (2)", "h_tiles"), win(1, "m", "Drafts", "h_tiles"), win(2, "m", "inbox", "v_tiles")];
        assert_eq!(assign(&t.tree, &ws), Assignment { slots: vec![vec![2, 3], vec![1], vec![]], rest: vec![] });
        // Depth-first: a nested slot comes before a later top-level one.
        let t = tpl("h", r#"[[{ app = "x" }, { app = "m" }], { app = "m" }]"#);
        assert_eq!(assign(&t.tree, &[tiled(1, "m")]), Assignment { slots: vec![vec![], vec![1], vec![]], rest: vec![] });
    }

    #[test]
    fn many_windows_in_a_slot_sit_side_by_side_lowest_id_first() {
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, { app = "c" }]]"#);
        let ws = [tiled(9, "b"), tiled(4, "b"), tiled(1, "a"), tiled(5, "c")];
        assert_eq!(built(&t, &ws), Split(Axis::H, vec![Win(1), Split(Axis::V, vec![Win(4), Win(9), Win(5)])]));
    }

    #[test]
    fn rest_goes_to_the_end_of_the_root_and_floating_is_not_counted() {
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, { app = "c" }]]"#);
        let ws = [tiled(7, "z"), tiled(2, "y"), win(3, "a", "", "floating"), tiled(1, "a"), tiled(5, "b"), tiled(6, "c")];
        let a = assign(&t.tree, &ws);
        assert_eq!(a, Assignment { slots: vec![vec![1], vec![5], vec![6]], rest: vec![2, 7] });
        assert_eq!(canonical(t.root, &t.tree, &a), Split(Axis::H, vec![Win(1), Split(Axis::V, vec![Win(5), Win(6)]), Win(2), Win(7)]));
    }

    #[test]
    fn empty_container_is_dropped_and_one_child_container_collapses() {
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, { app = "c" }], { app = "d" }]"#);
        assert_eq!(built(&t, &[tiled(1, "a"), tiled(4, "d")]), Split(Axis::H, vec![Win(1), Win(4)]));
        assert_eq!(built(&t, &[tiled(1, "a"), tiled(3, "c"), tiled(4, "d")]), Split(Axis::H, vec![Win(1), Win(3), Win(4)]));
    }

    #[test]
    fn collapse_exposes_same_axis_nesting_which_merges_in_place() {
        // h[a, v[h[b, c]], d]: v has one child, so h[b, c] lands inside the h root and merges.
        let t = tpl("h", r#"[{ app = "a" }, [[{ app = "b" }, { app = "c" }]], { app = "d" }]"#);
        let ws = [tiled(1, "a"), tiled(2, "b"), tiled(3, "c"), tiled(4, "d")];
        assert_eq!(built(&t, &ws), Split(Axis::H, vec![Win(1), Win(2), Win(3), Win(4)]));
        // One level down: v[h[v[b, c]], d] -> the h collapses, its v merges into the outer v.
        let t = tpl("h", r#"[{ app = "a" }, [[[{ app = "b" }, { app = "c" }]], { app = "d" }]]"#);
        let ws = [tiled(1, "a"), tiled(2, "b"), tiled(3, "c"), tiled(4, "d")];
        assert_eq!(built(&t, &ws), Split(Axis::H, vec![Win(1), Split(Axis::V, vec![Win(2), Win(3), Win(4)])]));
        // An opposite-axis child stays nested: v[h[b], h[c, e]] -> v[b, h[c, e]].
        let t = tpl("h", r#"[{ app = "a" }, [[{ app = "b" }], [{ app = "c" }, { app = "e" }]]]"#);
        let ws = [tiled(1, "a"), tiled(2, "b"), tiled(3, "c"), tiled(5, "e")];
        assert_eq!(built(&t, &ws), Split(Axis::H, vec![Win(1), Split(Axis::V, vec![Win(2), Split(Axis::H, vec![Win(3), Win(5)])])]));
    }

    #[test]
    fn root_takes_the_axis_of_its_only_container() {
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, [{ app = "c" }, { app = "d" }]]]"#);
        assert_eq!(built(&t, &[tiled(2, "b"), tiled(3, "c"), tiled(4, "d")]), Split(Axis::V, vec![Win(2), Split(Axis::H, vec![Win(3), Win(4)])]));
        // A rest window keeps the root two-child, so no promotion.
        let ws = [tiled(2, "b"), tiled(3, "c"), tiled(9, "z")];
        assert_eq!(built(&t, &ws), Split(Axis::H, vec![Split(Axis::V, vec![Win(2), Win(3)]), Win(9)]));
    }

    #[test]
    fn single_window_and_empty_workspace() {
        let t = tpl("v", r#"[[{ app = "a" }, { app = "b" }]]"#);
        assert_eq!(built(&t, &[tiled(1, "b")]), Split(Axis::V, vec![Win(1)]));
        assert_eq!(built(&t, &[]), Split(Axis::V, vec![]));
    }

    #[test]
    fn motivating_case_and_canonical_is_a_fixed_point() {
        let t = tpl("h", r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]"#);
        let ws = [tiled(49, "msgr"), tiled(10, "igcl"), tiled(44, "line")];
        let tree = built(&t, &ws);
        assert_eq!(tree, Split(Axis::H, vec![Win(44), Split(Axis::V, vec![Win(10), Win(49)])]));
        let Split(axis, kids) = tree.clone() else { unreachable!() };
        assert_eq!(normalize_root(axis, kids), tree);
    }

    // --- V43 rebuild plan, against the FakeAero tree model (T34) ---

    use crate::aero::Aero;
    use crate::testutil::{FakeAero, desk3};

    fn h(kids: Vec<Tree>) -> Tree {
        Split(Axis::H, kids)
    }

    fn v(kids: Vec<Tree>) -> Tree {
        Split(Axis::V, kids)
    }

    /// Hidden `X` (V54: not focused, not visible) holding a tiled window per leaf.
    fn fake_with(leaves: &[u32]) -> FakeAero {
        let mut f = FakeAero::new(&desk3(), &[("X", 2, false, 0, Axis::H), ("T", 2, true, 0, Axis::H)], "T");
        for &id in leaves {
            f.add_window("X", id, "com.example.app", "", false);
        }
        f.add_window("X", 999, "com.example.app", "floating", true);
        f
    }

    fn run(f: &mut FakeAero, cmds: &[Cmd]) -> Result<(), String> {
        cmds.iter().try_for_each(|c| f.run(c).map_err(|e| format!("{c}: {e}")))
    }

    fn perms(xs: &[u32]) -> Vec<Vec<u32>> {
        if xs.len() <= 1 {
            return vec![xs.to_vec()];
        }
        (0..xs.len())
            .flat_map(|i| {
                let mut rest = xs.to_vec();
                let x = rest.remove(i);
                perms(&rest).into_iter().map(move |mut p| {
                    p.insert(0, x);
                    p
                })
            })
            .collect()
    }

    /// Start trees for one start order: flat, and nested two deep, both on the other root axis.
    fn starts(order: &[u32], want: Axis) -> Vec<Tree> {
        let w = |ids: &[u32]| ids.iter().map(|&i| Win(i)).collect::<Vec<_>>();
        let mut out = vec![Split(want.opposite(), w(order))];
        if order.len() >= 3 {
            let mut kids = vec![Split(want, w(&order[..2]))];
            kids.extend(w(&order[2..]));
            out.push(Split(want.opposite(), kids));
        }
        out
    }

    /// The trees T31 proved live, the motivating case, and sub-containers placed first and in
    /// the middle of their parent (T31 only had them last).
    fn targets() -> Vec<(Tree, usize)> {
        vec![
            (h(vec![Win(44), v(vec![Win(10), Win(49)])]), 8),
            (v(vec![Win(5), h(vec![Win(3), Win(8), Win(1)])]), 14),
            (h(vec![Win(1), v(vec![Win(2), h(vec![Win(3), Win(4)])]), Win(5)]), 22),
            (v(vec![h(vec![Win(6), Win(5), Win(4)]), h(vec![Win(3), v(vec![Win(2), Win(1)])])]), 33),
            (h(vec![v(vec![h(vec![Win(1), Win(2)]), Win(3)]), Win(4)]), 3 + 9 + 2 + 1),
            (h(vec![Win(1), v(vec![Win(2), h(vec![Win(3), Win(4)]), Win(5)])]), 3 + 16 + 3 + 1),
        ]
    }

    /// V54: every command names a window id or the workspace, so focus is never needed.
    fn targets_by_id(cmds: &[Cmd]) -> bool {
        cmds.iter().all(|c| match c {
            Cmd::MoveWindow { .. } | Cmd::JoinWith { .. } => true,
            Cmd::Flatten { ws } | Cmd::LayoutKind { ws, .. } | Cmd::Layout { ws, .. } => ws == "X",
            _ => false,
        })
    }

    #[test]
    fn plan_count_matches_the_t31_formula() {
        for (tree, n) in targets() {
            let cmds = plan("X", &tree);
            assert_eq!(cmds.len(), n, "{tree:?}");
            assert!(targets_by_id(&cmds));
            assert_eq!(cmds[..3], [Cmd::Flatten { ws: "X".into() }, Cmd::LayoutKind { ws: "X".into(), layout: Kind::Tiles }, Cmd::Layout {
                ws: "X".into(),
                axis: match &tree {
                    Split(a, _) => *a,
                    Win(_) => unreachable!(),
                }
            }]);
        }
    }

    #[test]
    fn empty_workspace_sends_nothing_and_one_window_only_sets_the_root() {
        assert!(plan("X", &h(vec![])).is_empty());
        let t = tpl("h", r#"[{ app = "a" }]"#);
        assert!(rebuild(&t, &[]).is_empty());
        assert!(rebuild(&t, &[win(3, "a", "", "floating")]).is_empty(), "floating is not counted");
        assert_eq!(plan("X", &v(vec![Win(7)])), [
            Cmd::Flatten { ws: "X".into() },
            Cmd::LayoutKind { ws: "X".into(), layout: Kind::Tiles },
            Cmd::Layout { ws: "X".into(), axis: Axis::V }
        ]);
    }

    #[test]
    fn every_start_order_and_most_recent_window_builds_the_canonical_tree_and_twice_is_the_same() {
        for (want, _) in targets() {
            let Split(axis, _) = want else { unreachable!() };
            let leaves = want.leaves();
            let cmds = plan("X", &want);
            for order in perms(&leaves) {
                for start in starts(&order, axis) {
                    for &recent in &leaves {
                        let mut f = fake_with(&leaves);
                        f.set_tree("X", &start, recent);
                        run(&mut f, &cmds).unwrap_or_else(|e| panic!("{want:?} from {start:?}: {e}"));
                        assert_eq!(f.tree("X"), want, "from {start:?}, most recent {recent}");
                        run(&mut f, &cmds).unwrap();
                        assert_eq!(f.tree("X"), want, "twice, from {start:?}");
                        assert_eq!(f.focused, "T", "focus does not move");
                        assert!(f.win(999).is_some_and(|w| w.floating), "a floating window is left alone");
                    }
                }
            }
        }
    }

    #[test]
    fn rebuild_uses_the_promoted_root_axis() {
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, [{ app = "c" }, { app = "d" }]]]"#);
        let ws = [tiled(2, "b"), tiled(3, "c"), tiled(4, "d")];
        let cmds = rebuild(&t, &ws);
        assert_eq!(cmds[2], Cmd::Layout { ws: "X".into(), axis: Axis::V });
        let mut f = fake_with(&[2, 3, 4]);
        run(&mut f, &cmds).unwrap();
        assert_eq!(f.tree("X"), v(vec![Win(2), h(vec![Win(3), Win(4)])]));
    }

    #[test]
    fn motivating_case_from_its_template() {
        let t = tpl("h", r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]"#);
        let ws = [tiled(49, "msgr"), tiled(10, "igcl"), tiled(44, "line")];
        let mut f = fake_with(&[49, 10, 44]);
        run(&mut f, &rebuild(&t, &ws)).unwrap();
        assert_eq!(f.tree("X"), h(vec![Win(44), v(vec![Win(10), Win(49)])]));
    }

    // --- V56 drift (T42) ---

    /// The live read of `tree`: each window with its parent's layout, the way AeroSpace reports
    /// `%{window-layout}`. Written apart from `layout_drift`'s walk on purpose.
    fn live(tree: &Tree, kind: &str) -> Vec<WinInfo> {
        fn go(t: &Tree, kind: &str, out: &mut Vec<WinInfo>) {
            let Split(a, kids) = t else { return };
            let l = format!("{}_{kind}", if *a == Axis::H { "h" } else { "v" });
            for k in kids {
                match k {
                    Win(id) => out.push(win(*id, "app", "", &l)),
                    s => go(s, "tiles", out),
                }
            }
        }
        let mut out = Vec::new();
        go(tree, kind, &mut out);
        out
    }

    fn drifted(want: &Tree, ws: &[WinInfo]) -> Vec<(u32, String, String)> {
        layout_drift(want, ws).into_iter().map(|d| (d.id, d.want, d.have)).collect()
    }

    #[test]
    fn v56_b10_tree_drifts_on_the_window_that_left_its_stack() {
        let t = tpl("h", r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]"#);
        // B10 live read: IGCL out of the v-stack, Messenger alone in it.
        let ws = [win(3, "line", "", "h_tiles"), win(5, "igcl", "", "h_tiles"), win(20, "msgr", "", "v_tiles")];
        assert_eq!(drift(&t, &ws), [Drift { id: 5, app: "igcl".into(), want: "v_tiles".into(), have: "h_tiles".into() }]);
        let ok = [win(3, "line", "", "h_tiles"), win(5, "igcl", "", "v_tiles"), win(20, "msgr", "", "v_tiles")];
        assert!(drift(&t, &ok).is_empty());
    }

    #[test]
    fn v56_canonical_tree_built_from_every_start_does_not_drift() {
        for (want, _) in targets() {
            let Split(axis, _) = want else { unreachable!() };
            let leaves = want.leaves();
            let cmds = plan("X", &want);
            for order in perms(&leaves) {
                for start in starts(&order, axis) {
                    let mut f = fake_with(&leaves);
                    f.set_tree("X", &start, leaves[0]);
                    run(&mut f, &cmds).unwrap();
                    assert_eq!(drifted(&want, &live(&f.tree("X"), "tiles")), [], "built from {start:?}");
                }
            }
        }
    }

    #[test]
    fn v56_rest_windows_want_the_root_and_a_promoted_root_its_axis() {
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, { app = "c" }]]"#);
        let ws = [tiled(1, "a"), win(2, "b", "", "v_tiles"), win(3, "c", "", "v_tiles"), win(9, "z", "", "v_tiles")];
        assert_eq!(drift(&t, &ws), [Drift { id: 9, app: "z".into(), want: "h_tiles".into(), have: "v_tiles".into() }]);
        // Root promoted to v (V39 (4)): its direct children want v_tiles.
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, [{ app = "c" }, { app = "d" }]]]"#);
        let ws = [win(2, "b", "", "v_tiles"), win(3, "c", "", "h_tiles"), win(4, "d", "", "h_tiles")];
        assert!(drift(&t, &ws).is_empty());
    }

    #[test]
    fn v56_floating_is_not_compared() {
        let t = tpl("h", r#"[{ app = "a" }, [{ app = "b" }, { app = "c" }]]"#);
        let ws = [tiled(1, "a"), win(2, "b", "", "v_tiles"), win(3, "c", "", "v_tiles"), win(4, "b", "", "floating")];
        assert!(drift(&t, &ws).is_empty());
    }

    #[test]
    fn v56_accordion_root_drifts() {
        let want = h(vec![Win(3), v(vec![Win(5), Win(20)])]);
        assert_eq!(drifted(&want, &live(&want, "accordion")), [(3, "h_tiles".into(), "h_accordion".into())]);
    }

    #[test]
    fn v57_a_close_leaves_a_lone_window_in_its_container_and_that_is_not_drift() {
        let t = tpl("v", r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]"#);
        // Messenger closed: IGCL alone in h[IGCL] (normalization off), or under the root (on).
        for have in ["h_tiles", "v_tiles"] {
            assert!(drift(&t, &[win(44, "line", "", "v_tiles"), win(10, "igcl", "", have)]).is_empty(), "{have}");
        }
        assert_eq!(drift(&t, &[win(44, "line", "", "v_tiles"), win(10, "igcl", "", "h_accordion")]).len(), 1, "any other layout is drift");
        // Built with IGCL alone (its container collapsed), then LINE's sibling closed: any lone
        // template container's axis passes. v[a, h[b, v[c]]] with b gone: c may show h or v.
        let t = tpl("v", r#"[{ app = "a" }, [{ app = "b" }, [{ app = "c" }]]]"#);
        for have in ["h_tiles", "v_tiles"] {
            assert!(drift(&t, &[win(1, "a", "", "v_tiles"), win(3, "c", "", have)]).is_empty(), "{have}");
        }
        // b and c share h, so b is not lone there; c is lone in its inner v.
        let ws = [win(1, "a", "", "v_tiles"), win(2, "b", "", "v_tiles"), win(3, "c", "", "v_tiles")];
        assert_eq!(drift(&t, &ws), [Drift { id: 2, app: "b".into(), want: "h_tiles".into(), have: "v_tiles".into() }]);
        // A container holding two windows is not lone: regrouped out of it, both drift.
        let t = tpl("v", r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]"#);
        let ws = [win(44, "line", "", "v_tiles"), win(10, "igcl", "", "v_tiles"), win(49, "msgr", "", "v_tiles")];
        assert_eq!(drift(&t, &ws).len(), 2);
    }

    /// Documented limit (V56): order is not read (C20), so these pass as up to date.
    #[test]
    fn v56_reorder_and_same_layout_swap_are_not_seen() {
        let want = h(vec![Win(3), v(vec![Win(5), Win(20)])]);
        assert!(drifted(&want, &live(&h(vec![v(vec![Win(20), Win(5)]), Win(3)]), "tiles")).is_empty());
        let want = h(vec![v(vec![Win(1), Win(2)]), v(vec![Win(3), Win(4)])]);
        assert!(drifted(&want, &live(&h(vec![v(vec![Win(1), Win(3)]), v(vec![Win(2), Win(4)])]), "tiles")).is_empty());
    }

    /// Negative control 1 (from source, T31): join from the first leaf toward pos also wraps
    /// both leaves, but leaves the first one most recent, so the next move lands in the wrong slot.
    #[test]
    fn joining_toward_pos_puts_the_next_leaf_in_the_wrong_slot() {
        let want = h(vec![Win(1), v(vec![Win(2), Win(3), Win(4)])]);
        let cmds: Vec<Cmd> = plan("X", &want)
            .into_iter()
            .map(|c| match c {
                Cmd::JoinWith { id: 3, dir: Dir::Left } => Cmd::JoinWith { id: 2, dir: Dir::Right },
                c => c,
            })
            .collect();
        let mut f = fake_with(&[1, 2, 3, 4]);
        run(&mut f, &cmds).unwrap();
        assert_eq!(f.tree("X"), h(vec![Win(1), v(vec![Win(2), Win(4), Win(3)])]));
    }

    /// Negative control 2: building a sub-container before its parent has all its leaves makes
    /// the sub-container the parent's most recent child, and its axis is the move's axis, so
    /// deep move-in drops the next leaf at its index 0.
    #[test]
    fn building_a_sub_container_early_swallows_the_next_leaf() {
        let want = h(vec![Win(1), v(vec![Win(2), h(vec![Win(3), Win(4)]), Win(5)])]);
        let good = plan("X", &want);
        let ordered = 3 + 16;
        let mut early = good[..ordered].to_vec();
        early.extend([
            Cmd::JoinWith { id: 3, dir: Dir::Left },
            Cmd::MoveWindow { id: 4, dir: Dir::Left },
            Cmd::JoinWith { id: 4, dir: Dir::Up },
            Cmd::MoveWindow { id: 5, dir: Dir::Left },
        ]);
        let mut f = fake_with(&[1, 2, 3, 4, 5]);
        run(&mut f, &early).unwrap();
        assert_eq!(f.tree("X"), h(vec![Win(1), v(vec![Win(2), h(vec![Win(5), Win(3), Win(4)])])]));
        assert_eq!(good[ordered..], [
            Cmd::JoinWith { id: 3, dir: Dir::Left },
            Cmd::MoveWindow { id: 4, dir: Dir::Left },
            Cmd::MoveWindow { id: 5, dir: Dir::Left },
            Cmd::JoinWith { id: 4, dir: Dir::Up },
        ]);
    }

    #[test]
    fn fake_refuses_what_a_rebuild_never_sends() {
        let mut f = fake_with(&[1, 2, 3]);
        f.set_tree("X", &h(vec![Win(1), v(vec![Win(2), Win(3)])]), 3);
        // Move-out of a container (at its edge, or across its axis) and a floating window.
        assert!(f.run(&Cmd::MoveWindow { id: 3, dir: Dir::Down }).is_err());
        assert!(f.run(&Cmd::MoveWindow { id: 2, dir: Dir::Left }).is_err());
        assert!(f.run(&Cmd::MoveWindow { id: 999, dir: Dir::Left }).is_err());
        // At the root's edge `stop` is a no-op success.
        let mut f = fake_with(&[1, 2]);
        f.run(&Cmd::MoveWindow { id: 2, dir: Dir::Right }).unwrap();
        assert_eq!(f.tree("X"), h(vec![Win(1), Win(2)]));
        // A root whose only child is a container: normalization would change it.
        assert!(f.run(&Cmd::JoinWith { id: 2, dir: Dir::Left }).is_err());
    }

    #[test]
    fn no_blocks_no_templates() {
        assert!(effective(&parse("").unwrap().config, None).is_empty());
    }

    // --- V41 record (T35) ---

    const C: &str = r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr", title = "^Messenger" }], { app = "none" }]"#;

    #[test]
    fn wanted_keeps_one_list_per_slot_path_empty_slots_included() {
        let t = tpl("h", C);
        let ws = [tiled(49, "msgr"), tiled(10, "igcl"), tiled(44, "line"), tiled(7, "kitty"), win(8, "msgr", "Messenger", "floating")];
        let mut r = wanted(&t, &ws);
        assert_eq!(r.fingerprint, r#"h[line, v[igcl, msgr title "^Messenger"], none]"#);
        let slots: Vec<(&str, Vec<u32>)> = r.slots.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
        // msgr 49 has an empty title, so its slot misses it: it is a rest window.
        assert_eq!(slots, [("1", vec![44]), ("2.1", vec![10]), ("2.2", vec![]), ("3", vec![])]);
        assert_eq!(r.rest, [7, 49]);
        r = wanted(&t, &[]);
        assert_eq!(r.slots.len(), 4, "an empty workspace still names every slot");
    }

    #[test]
    fn fingerprint_sees_the_tree_not_when_or_source() {
        let t = tpl("h", C);
        let moved = Template { when: Some(Pred { builtin: Some(true), ..Pred::default() }), source: "profile desk3 #1".into(), ..t.clone() };
        assert_eq!(fingerprint(&moved), fingerprint(&t));
        for other in [tpl("v", C), tpl("h", r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }], { app = "none" }]"#), tpl("h", r#"[{ app = "line" }, { app = "igcl" }]"#)] {
            assert_ne!(fingerprint(&other), fingerprint(&t));
        }
    }

    #[test]
    fn pass_compares_the_record_with_the_wanted_one() {
        let t = tpl("h", C);
        let ws = [tiled(44, "line"), tiled(10, "igcl")];
        let want = wanted(&t, &ws);
        assert_eq!(pending(None, &want), Some(Pending::FirstRun));
        assert_eq!(pending(Some(&want), &want), None);
        let arrived = wanted(&t, &[tiled(44, "line"), tiled(10, "igcl"), tiled(12, "igcl")]);
        assert_eq!(pending(Some(&want), &arrived), Some(Pending::WindowsChanged));
        let edited = wanted(&tpl("v", C), &ws);
        assert_eq!(pending(Some(&want), &edited), Some(Pending::TemplateChanged));
        assert_eq!(Pending::TemplateChanged.to_string(), "pending: template changed");
    }

    fn rec(fp: &str) -> TemplateRecord {
        TemplateRecord { fingerprint: fp.into(), slots: BTreeMap::new(), rest: vec![], stuck: false }
    }

    /// Runs `execute` for `X` over three commands; `stop_at` = (index, fails?) aborts or fails there.
    fn exec(stop_at: Option<(usize, bool)>) -> (Result<bool>, TemplateRecords, Vec<Option<String>>, usize) {
        let mut records = TemplateRecords::from([("X".into(), rec("old")), ("Y".into(), rec("y"))]);
        let cmds = vec![Cmd::Flatten { ws: "X".into() }; 3];
        let mut saves = vec![];
        let mut ran = 0;
        let out = execute(
            &mut records,
            "X",
            rec("new"),
            &cmds,
            &mut |r| saves.push(r.get("X").map(|x| x.fingerprint.clone())),
            |_| match stop_at {
                Some((i, fail)) if i == ran => if fail { anyhow::bail!("refused") } else { Ok(false) },
                _ => {
                    ran += 1;
                    Ok(true)
                }
            },
        );
        (out, records, saves, ran)
    }

    #[test]
    fn record_is_removed_before_the_first_command_and_saved_after_the_last() {
        let (out, records, saves, ran) = exec(None);
        assert!(out.unwrap());
        assert_eq!((ran, saves), (3, vec![None, Some("new".into())]));
        assert_eq!(records["X"].fingerprint, "new");
        assert_eq!(records["Y"].fingerprint, "y", "other workspaces keep theirs");
    }

    #[test]
    fn a_rebuild_that_fails_or_aborts_halfway_leaves_no_record() {
        for fail in [true, false] {
            let (out, records, saves, ran) = exec(Some((1, fail)));
            assert_eq!(out.is_err(), fail);
            assert_eq!(out.ok(), (!fail).then_some(false));
            assert_eq!((ran, saves), (1, vec![None]), "saved without a record before the first command, never after");
            assert!(!records.contains_key("X") && records.contains_key("Y"));
        }
    }

    #[test]
    fn an_empty_workspace_gets_no_commands_and_no_record() {
        let t = tpl("h", C);
        assert!(rebuild(&t, &[]).is_empty());
        let mut records = TemplateRecords::from([("X".into(), rec("old"))]);
        let mut saves = 0;
        assert!(execute(&mut records, "X", wanted(&t, &[]), &[], &mut |_| saves += 1, |_| unreachable!()).unwrap());
        assert!(records.is_empty());
        assert_eq!(saves, 1);
    }

    #[test]
    fn stale_records_compare_id_sets_and_ignore_config() {
        let t = tpl("h", r#"[{ app = "a" }, { app = "b" }]"#);
        let ws = [tiled(1, "a"), tiled(2, "b"), tiled(3, "z")];
        let mut records = TemplateRecords::new();
        records.insert("X".into(), wanted(&t, &ws));
        records.insert("E".into(), wanted(&t, &[]));
        let mut other = tiled(9, "a");
        other.workspace = "Y".into();
        let mut floating = win(8, "b", "", "floating");
        floating.workspace = "X".into();
        // Same ids (daemon restart; dock -> undock -> dock flattened them), in any order, plus a
        // floating window and a window elsewhere: equal. An empty workspace with an all-empty record: equal.
        let same = [ws[2].clone(), ws[0].clone(), ws[1].clone(), other.clone(), floating];
        assert!(stale_records(&records, &same).is_empty());
        // A window closed while disconnected, or a new one arrived: differs.
        assert_eq!(stale_records(&records, &ws[..2]), ["X"]);
        assert_eq!(stale_records(&records, &[ws[0].clone(), ws[1].clone(), ws[2].clone(), tiled(4, "a")]), ["X"]);
        let mut e = tiled(5, "a");
        e.workspace = "E".into();
        assert_eq!(stale_records(&records, &[ws[0].clone(), ws[1].clone(), ws[2].clone(), e]), ["E"]);
    }
}
