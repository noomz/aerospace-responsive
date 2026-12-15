//! Native workspace templates (SPEC "native workspace templates"): a fork AeroSpace that holds
//! templates itself. This module owns the wire format it speaks (I.nat.push), what the daemon
//! exports there (C29), and the projection both sides share (V64).

use crate::config::{Axis, Kind, Node, Pred, Slot};
use crate::template::{self, Template, Tree};
use crate::world::WinInfo;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

/// A template split as AeroSpace stores it (`TemplateSplit` in the fork). Its children alternate
/// orientation when the daemon writes it (C22); AeroSpace accepts any.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TemplateSplit {
    pub orientation: Axis,
    pub layout: Kind,
    pub children: Vec<TemplateNode>,
}

/// One child of a split, tagged by `type` like the fork's `TemplateNode` Codable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "kebab-case")]
pub enum TemplateNode {
    Split(TemplateSplit),
    Slot {
        #[serde(rename = "app-bundle-id")]
        app: String,
    },
}

/// Where AeroSpace applies a template (`TemplateMonitorCondition`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Monitor {
    Any,
    BuiltIn,
    Portrait,
}

/// What the daemon wants AeroSpace to hold for one workspace.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exported {
    pub monitor: Monitor,
    pub root: TemplateSplit,
}

/// Why a template stays on the legacy path (C29).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotExported {
    /// AeroSpace slots match by app only.
    TitleSlot,
    /// AeroSpace matches the raw optional bundle id, never `NULL-APP-BUNDLE-ID` (V64).
    BundlelessSlot,
    /// More than `MAX_DEPTH` nested splits, the root counted as one.
    TooDeep,
    /// A `when` other than absent, `{ builtin = true }` or `{ portrait = true }`, in words.
    When(String),
}

impl fmt::Display for NotExported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NotExported::TitleSlot => write!(f, "title slot"),
            NotExported::BundlelessSlot => write!(f, "bundle-less slot"),
            NotExported::TooDeep => write!(f, "deeper than {MAX_DEPTH} levels"),
            NotExported::When(words) => write!(f, "when {words}"),
        }
    }
}

/// C29: the deepest template the daemon pushes, in splits with the root as level 1. The probe
/// decodes AeroSpace's listing, and serde_json's recursion limit sits above this depth.
pub const MAX_DEPTH: usize = 32;

/// C29: `t` as AeroSpace can hold it, or why it cannot.
pub fn export(t: &Template) -> Result<Exported, NotExported> {
    fn split(axis: Axis, nodes: &[Node], depth: usize) -> Result<TemplateSplit, NotExported> {
        if depth > MAX_DEPTH {
            return Err(NotExported::TooDeep);
        }
        let children = nodes
            .iter()
            .map(|n| match n {
                Node::Slot(Slot { title: Some(_), .. }) => Err(NotExported::TitleSlot),
                Node::Slot(Slot { app, .. }) if app == crate::aero::NULL_APP => {
                    Err(NotExported::BundlelessSlot)
                }
                Node::Slot(Slot { app, title: None }) => {
                    Ok(TemplateNode::Slot { app: app.clone() })
                }
                Node::Container(c) => {
                    split(axis.opposite(), c, depth + 1).map(TemplateNode::Split)
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(TemplateSplit {
            orientation: axis,
            layout: Kind::Tiles,
            children,
        })
    }
    let builtin = Pred { builtin: Some(true), ..Pred::default() };
    let portrait = Pred { portrait: Some(true), ..Pred::default() };
    let monitor = match &t.when {
        None => Monitor::Any,
        Some(p) if *p == builtin => Monitor::BuiltIn,
        Some(p) if *p == portrait => Monitor::Portrait,
        Some(p) => return Err(NotExported::When(template::pred_words(p))),
    };
    Ok(Exported {
        monitor,
        root: split(t.root, &t.tree, 1)?,
    })
}

/// The `set-workspace-template --stdin` payload's version this daemon writes.
pub const VERSION: u32 = 1;

/// One `set-workspace-template --stdin` line (I.nat.push). `root: None` clears the template.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Payload {
    pub version: u32,
    pub server_instance: String,
    pub generation: u64,
    pub monitor: Monitor,
    #[serde(with = "tagged")]
    pub root: Option<TemplateSplit>,
}

/// `list-workspace-templates --json` (I.nat.probe).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Listing {
    pub server_instance: String,
    pub workspaces: Vec<Stored>,
    /// I.rst.probe: how this server run started. Absent on stock-adjacent and older fork builds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<SessionInfo>,
}

/// I.rst.probe `session`: latched once AeroSpace is ready, so every probe of one server run
/// answers the same. Ids parse as `u64` so one odd id cannot make the whole probe Unknown.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct SessionInfo {
    pub restored: bool,
    #[serde(default)]
    pub source_instance: Option<String>,
    #[serde(default)]
    pub checkpoint_generation: Option<u64>,
    pub window_ids_stable: bool,
    #[serde(default)]
    pub restored_window_ids: Vec<u64>,
    #[serde(default)]
    pub unmatched_window_ids: Vec<u64>,
}

/// One workspace AeroSpace holds, or held, a template for. A clear keeps the entry and its
/// generation, with `monitor` and `root` null.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub struct Stored {
    pub workspace: String,
    pub generation: u64,
    pub monitor: Option<Monitor>,
    #[serde(with = "tagged")]
    pub root: Option<TemplateSplit>,
    pub last_result: Option<String>,
}

/// A root split on the wire carries `"type": "split"` like every nested one.
mod tagged {
    use super::{TemplateNode, TemplateSplit};
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    pub fn serialize<S: Serializer>(root: &Option<TemplateSplit>, s: S) -> Result<S::Ok, S::Error> {
        root.clone().map(TemplateNode::Split).serialize(s)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Option<TemplateSplit>, D::Error> {
        match Option::<TemplateNode>::deserialize(d)? {
            None => Ok(None),
            Some(TemplateNode::Split(s)) => Ok(Some(s)),
            Some(TemplateNode::Slot { .. }) => Err(D::Error::custom("a template root is a split")),
        }
    }
}

/// One push a sync sends (I.nat.push).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Push {
    pub ws: String,
    pub payload: Payload,
}

impl From<Push> for crate::aero::Cmd {
    fn from(p: Push) -> Self {
        crate::aero::Cmd::PushTemplate {
            ws: p.ws,
            payload: p.payload,
        }
    }
}

/// V59: what the daemon wants AeroSpace to hold. Every template that exports (C29) and whose
/// workspace is not pinned (V46).
pub fn wanted<'a>(
    templates: impl IntoIterator<Item = &'a Template>,
    pinned: &BTreeSet<String>,
) -> BTreeMap<String, Exported> {
    templates
        .into_iter()
        .filter(|t| !pinned.contains(&t.workspace))
        .filter_map(|t| Some((t.workspace.clone(), export(t).ok()?)))
        .collect()
}

/// V59: what one sync sends, and the workspaces it cannot update or clear because AeroSpace
/// holds them at generation `u64::MAX`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub pushes: Vec<Push>,
    pub exhausted: Vec<String>,
}

/// V59, desired vs stored: a push per wanted template AeroSpace does not hold as is, and a
/// null root per template it holds that is not wanted. Generation = stored + 1, or 0 when
/// AeroSpace never held one there; none past `u64::MAX`.
pub fn plan_sync(wanted: &BTreeMap<String, Exported>, stored: &Listing) -> Plan {
    let held = |ws: &str| stored.workspaces.iter().find(|s| s.workspace == ws);
    let mut plan = Plan::default();
    let mut push = |ws: &str, monitor: Monitor, root: Option<TemplateSplit>| {
        match held(ws).map_or(Some(0), |s| s.generation.checked_add(1)) {
            Some(generation) => plan.pushes.push(Push {
                ws: ws.into(),
                payload: Payload {
                    version: VERSION,
                    server_instance: stored.server_instance.clone(),
                    generation,
                    monitor,
                    root,
                },
            }),
            None => plan.exhausted.push(ws.into()),
        }
    };
    for (ws, e) in wanted.iter().filter(|(ws, e)| {
        !held(ws).is_some_and(|s| s.monitor == Some(e.monitor) && s.root.as_ref() == Some(&e.root))
    }) {
        push(ws, e.monitor, Some(e.root.clone()));
    }
    for s in stored
        .workspaces
        .iter()
        .filter(|s| s.root.is_some() && !wanted.contains_key(&s.workspace))
    {
        push(&s.workspace, Monitor::Any, None);
    }
    plan
}

/// V60: the wanted templates `stored` already holds as they are, with their generation.
pub fn held(wanted: &BTreeMap<String, Exported>, stored: &Listing) -> BTreeMap<String, Owned> {
    wanted
        .iter()
        .filter_map(|(ws, e)| {
            let s = stored.workspaces.iter().find(|s| &s.workspace == ws)?;
            (s.monitor == Some(e.monitor) && s.root.as_ref() == Some(&e.root)).then(|| {
                (ws.clone(), Owned { generation: s.generation, template: e.clone() })
            })
        })
        .collect()
}

/// What AeroSpace answered to the probe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Probe {
    Present(Listing),
    /// This AeroSpace build has no template store.
    Absent,
    /// Anything else: timeout, socket down, bad JSON. Says nothing about support.
    Unknown(String),
}

/// The one answer that means no support (V58), as the stock CLI prints it.
pub const UNRECOGNIZED: &str = "Unrecognized subcommand 'list-workspace-templates'";

/// V58: `Absent` only on the exact unrecognized-subcommand stderr; any other failure is `Unknown`.
pub fn classify(success: bool, stdout: &[u8], stderr: &str) -> Probe {
    if !success {
        return if stderr.trim() == UNRECOGNIZED {
            Probe::Absent
        } else {
            Probe::Unknown(stderr.trim().to_string())
        };
    }
    match serde_json::from_slice(stdout) {
        Ok(listing) => Probe::Present(listing),
        Err(e) => Probe::Unknown(format!("list-workspace-templates: unexpected output: {e}")),
    }
}

/// V58: what the running AeroSpace server supports, as the last probe found it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Native {
    #[default]
    Unknown,
    Absent,
    Present {
        instance: String,
    },
}

/// V60: what AeroSpace holds for an owned workspace, as the last sync left it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Owned {
    pub generation: u64,
    pub template: Exported,
}

/// What one sync left (V59, V60).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Synced {
    pub support: Native,
    pub owned: BTreeMap<String, Owned>,
    /// Workspace → AeroSpace's stderr, for pushes refused twice.
    pub refused: BTreeMap<String, String>,
    /// Workspaces AeroSpace holds at generation `u64::MAX`: no push can change them.
    pub exhausted: BTreeSet<String>,
}

/// The daemon's view of AeroSpace's template store for this server run. It sits where every
/// command passes (`Guarded`), so owned is never a copy that can go stale.
#[derive(Debug, Default)]
pub struct Guard {
    pub synced: Synced,
    /// Workspace → the monitors its template applies on (V42), from the last resolve.
    pub applies_on: BTreeMap<String, BTreeSet<u32>>,
    /// Workspace → monitor, from the latest window read and the moves since.
    monitor_of: BTreeMap<String, u32>,
    /// Window id → workspace, from the latest window read: a window command's target (V63).
    window_ws: BTreeMap<u32, String>,
    /// Tree commands the tripwire stopped this daemon run (V63).
    pub tripped: u64,
}

impl Guard {
    /// V58: an `AeroSocket` edge. The next pass probes again; nothing is owned until it does.
    pub fn reset(&mut self) {
        self.synced = Synced::default();
    }

    pub fn adopt(
        &mut self,
        synced: Synced,
        applies_on: BTreeMap<String, BTreeSet<u32>>,
    ) {
        self.synced = synced;
        self.applies_on = applies_on;
    }

    pub fn owned(&self) -> BTreeSet<String> {
        self.synced.owned.keys().cloned().collect()
    }

    /// V60: AeroSpace holds `t` as it exports now. An owned entry for another template (a reload
    /// or a profile lock before the next sync) is dropped, so the legacy path and the tripwire
    /// treat the workspace as not owned until that sync.
    pub fn owns(&mut self, t: &Template) -> bool {
        match self.synced.owned.get(&t.workspace) {
            None => false,
            Some(_) if self.holds(t) => true,
            Some(_) => {
                crate::log!("workspace template: {} changed since AeroSpace took it; legacy path until the next sync", t.workspace);
                self.disown(&t.workspace);
                false
            }
        }
    }

    /// V60: AeroSpace holds `t` as it exports now; `owns` without dropping a stale entry.
    pub fn holds(&self, t: &Template) -> bool {
        self.synced.owned.get(&t.workspace).is_some_and(|o| export(t).as_ref() == Ok(&o.template))
    }

    /// V61: owned, and its template applies on the monitor the workspace is on now.
    pub fn owns_applying(&self, ws: &str) -> bool {
        self.synced.owned.contains_key(ws)
            && self
                .monitor_of
                .get(ws)
                .is_some_and(|m| self.applies_on.get(ws).is_some_and(|on| on.contains(m)))
    }

    /// V63: the owned, applying workspace a tree command targets, if any. Such a command must
    /// never run: AeroSpace is that workspace's only tree writer (C27).
    pub fn trips(&self, cmd: &crate::aero::Cmd) -> Option<String> {
        use crate::aero::Cmd;
        let ws = match cmd {
            Cmd::Flatten { ws } | Cmd::Layout { ws, .. } | Cmd::LayoutKind { ws, .. } => ws.clone(),
            Cmd::MoveWindow { id, .. } | Cmd::JoinWith { id, .. } => {
                self.window_ws.get(id)?.clone()
            }
            _ => return None,
        };
        self.owns_applying(&ws).then_some(ws)
    }

    /// I.nat.cli.status: `absent` | `unknown` | `{instance, owned}`.
    pub fn status(&self) -> serde_json::Value {
        match &self.synced.support {
            Native::Absent => "absent".into(),
            Native::Unknown => "unknown".into(),
            Native::Present { instance } => {
                serde_json::json!({ "instance": instance, "owned": self.owned() })
            }
        }
    }

    /// I.nat.cli.explain: `t`'s `native:` line.
    pub fn line(&self, t: &Template, pinned: &BTreeSet<String>) -> String {
        match &self.synced.support {
            Native::Absent => "absent".into(),
            Native::Unknown => "unknown".into(),
            Native::Present { .. } => match (export(t), self.synced.owned.get(&t.workspace)) {
                (Err(why), _) => format!("not exported: {why}"),
                (Ok(e), Some(o)) if e == o.template => format!("owned (generation {})", o.generation),
                (Ok(_), _) if pinned.contains(&t.workspace) => "not owned: pinned".into(),
                (Ok(_), _) if self.synced.exhausted.contains(&t.workspace) => {
                    "not owned: generation exhausted".into()
                }
                (Ok(_), _) => self
                    .synced
                    .refused
                    .get(&t.workspace)
                    .map_or("not owned: not synced yet".into(), |e| {
                        format!("not owned: {e}")
                    }),
            },
        }
    }

    /// Drops `ws` from the owned set (a pin, before its sync lands).
    pub fn disown(&mut self, ws: &str) {
        self.synced.owned.remove(ws);
    }
}

pub struct Guarded<A> {
    pub inner: A,
    pub guard: Guard,
}

impl<A> Guarded<A> {
    pub fn new(inner: A) -> Self {
        Guarded {
            inner,
            guard: Guard::default(),
        }
    }
}

/// Tests only: in the daemon every call must go through the guard (V63).
#[cfg(test)]
impl<A> std::ops::Deref for Guarded<A> {
    type Target = A;
    fn deref(&self) -> &A {
        &self.inner
    }
}

#[cfg(test)]
impl<A> std::ops::DerefMut for Guarded<A> {
    fn deref_mut(&mut self) -> &mut A {
        &mut self.inner
    }
}

impl<A: crate::aero::Aero> crate::aero::Aero for Guarded<A> {
    fn monitors(&mut self) -> anyhow::Result<Vec<crate::world::AeroMonitor>> {
        self.inner.monitors()
    }
    fn windows(&mut self) -> anyhow::Result<crate::world::Snapshot> {
        let s = self.inner.windows()?;
        self.guard.monitor_of = s
            .windows
            .iter()
            .map(|w| (w.workspace.clone(), w.monitor))
            .collect();
        self.guard.window_ws = s
            .windows
            .iter()
            .map(|w| (w.id, w.workspace.clone()))
            .collect();
        Ok(s)
    }
    fn workspaces(&mut self) -> anyhow::Result<Vec<crate::world::WorkspaceRow>> {
        self.inner.workspaces()
    }
    fn window_details(&mut self) -> anyhow::Result<Vec<WinInfo>> {
        let d = self.inner.window_details()?;
        self.guard.window_ws = d.iter().map(|w| (w.id, w.workspace.clone())).collect();
        Ok(d)
    }
    fn templates(&mut self) -> Probe {
        self.inner.templates()
    }
    /// The one place every command passes (V63): a tree command on an owned, applying workspace
    /// is skipped, logged and counted.
    fn run(&mut self, cmd: &crate::aero::Cmd) -> Result<(), String> {
        if let Some(ws) = self.guard.trips(cmd) {
            crate::log!("tripwire: {cmd} on owned {ws}");
            self.guard.tripped += 1;
            return Ok(());
        }
        let result = self.inner.run(cmd);
        if let (Ok(()), crate::aero::Cmd::Move { ws, monitor, .. }) = (&result, cmd) {
            self.guard.monitor_of.insert(ws.clone(), *monitor);
        }
        result
    }
    fn subscribe(&mut self, sink: crate::aero::Sink) -> anyhow::Result<crate::aero::Subscription> {
        self.inner.subscribe(sink)
    }
    fn guard(&mut self) -> Option<&mut Guard> {
        Some(&mut self.guard)
    }
}

/// The daemon's reading of an AeroSpace split: root axis and tree (I.tpl.cfg shape). Only what
/// `export` writes reads back: tiles everywhere, each nested split across its parent.
pub fn tree_of(root: &TemplateSplit) -> Result<(Axis, Vec<Node>), String> {
    fn nodes(s: &TemplateSplit) -> Result<Vec<Node>, String> {
        if s.layout != Kind::Tiles {
            return Err(format!("{} layout is not tiles", s.layout.as_str()));
        }
        s.children
            .iter()
            .map(|c| match c {
                TemplateNode::Slot { app } => Ok(Node::Slot(Slot {
                    app: app.clone(),
                    title: None,
                })),
                TemplateNode::Split(sub) if sub.orientation == s.orientation => {
                    Err("a nested split has its parent's orientation (C22)".into())
                }
                TemplateNode::Split(sub) => nodes(sub).map(Node::Container),
            })
            .collect()
    }
    Ok((root.orientation, nodes(root)?))
}

/// V38 + V39 over an AeroSpace split: the tree AeroSpace's `project` + `canonical` builds for the
/// same windows when they are listed in ascending id (C31).
pub fn project(root: &TemplateSplit, windows: &[WinInfo]) -> Result<Tree, String> {
    let (axis, tree) = tree_of(root)?;
    Ok(template::canonical(
        axis,
        &tree,
        &template::assign(&tree, windows),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse;
    use serde_json::{Value, json};
    use sha2::{Digest, Sha256};

    const FIXTURE: &[u8] = include_bytes!("../tests/fixtures/template-projection.json");
    /// V64: the fork's Swift suite pins the same hash. Change both suites together.
    const FIXTURE_SHA256: &str = "afcf34f55d291c469042cd68433c05cc3ad894b9a92668cdce854f9a4f0d9812";

    fn win(id: u32, app: &str) -> WinInfo {
        WinInfo {
            id,
            workspace: "X".into(),
            app: app.into(),
            app_name: String::new(),
            title: String::new(),
            layout: "h_tiles".into(),
        }
    }

    /// I.nat.fixture's `TREE`.
    fn tree_json(t: &Tree) -> Value {
        match t {
            Tree::Win(id) => json!({ "type": "window", "window-id": id }),
            Tree::Split(axis, kids) => {
                json!({ "type": "split", "orientation": axis, "layout": "tiles", "children": kids.iter().map(tree_json).collect::<Vec<_>>() })
            }
        }
    }

    #[test]
    fn the_published_package_carries_the_fixture_the_tests_include() {
        let manifest: toml::Table = include_str!("../Cargo.toml").parse().unwrap();
        let include = manifest["package"]["include"].as_array().unwrap();
        assert!(
            include.iter().any(|p| p.as_str().is_some_and(|p| "/tests/fixtures/template-projection.json".starts_with(p))),
            "cargo package would drop the fixture: {include:?}"
        );
    }

    #[test]
    fn v64_the_shared_fixture_is_the_pinned_one() {
        assert_eq!(
            format!("{:x}", Sha256::digest(FIXTURE)),
            FIXTURE_SHA256,
            "the fork's copy must move with this one"
        );
    }

    #[test]
    fn v64_every_fixture_case_projects_as_aerospace_does_and_exports_back() {
        let doc: Value = serde_json::from_slice(FIXTURE).unwrap();
        assert_eq!(doc["version"], 1);
        let cases = doc["cases"].as_array().unwrap();
        assert!(cases.len() >= 10, "{}", cases.len());
        for c in cases {
            let name = c["name"].as_str().unwrap();
            let TemplateNode::Split(root) = serde_json::from_value(c["template"].clone()).unwrap()
            else {
                panic!("{name}: root is a split")
            };
            let ids: Vec<u64> = c["windows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| w["id"].as_u64().unwrap())
                .collect();
            assert!(
                ids.windows(2).all(|p| p[0] < p[1]),
                "{name}: windows in ascending id (C31)"
            );
            let windows: Vec<WinInfo> = c["windows"]
                .as_array()
                .unwrap()
                .iter()
                .map(|w| win(w["id"].as_u64().unwrap() as u32, w["app"].as_str().unwrap()))
                .collect();
            assert_eq!(
                tree_json(&project(&root, &windows).unwrap()),
                c["expected"],
                "{name}"
            );
            let (axis, tree) = tree_of(&root).unwrap();
            let t = Template {
                workspace: "X".into(),
                when: None,
                root: axis,
                tree,
                source: "fixture".into(),
            };
            let back = export(&t).unwrap();
            assert_eq!(back.monitor, Monitor::Any);
            assert_eq!(
                serde_json::to_value(TemplateNode::Split(back.root)).unwrap(),
                c["template"],
                "{name}: export round-trip"
            );
        }
    }

    fn one(toml: &str) -> Template {
        crate::template::effective(&parse(toml).unwrap().config, None).remove(0)
    }

    #[test]
    fn v58_only_the_exact_unrecognized_subcommand_means_absent() {
        assert_eq!(
            classify(
                false,
                b"",
                "Unrecognized subcommand 'list-workspace-templates'\n"
            ),
            Probe::Absent
        );
        for err in [
            "Unrecognized subcommand 'list-workspaces'",
            "Can't connect to AeroSpace server",
            "",
        ] {
            assert!(
                matches!(classify(false, b"", err), Probe::Unknown(_)),
                "{err:?}"
            );
        }
        assert!(matches!(classify(true, b"not json", ""), Probe::Unknown(_)));
        let listing = br#"{"server-instance":"S1","workspaces":[{"generation":3,"last-result":null,"monitor":null,"root":null,"workspace":"C"}]}"#;
        let Probe::Present(l) = classify(true, listing, "") else {
            panic!("present")
        };
        assert_eq!(
            (
                l.server_instance.as_str(),
                l.workspaces[0].generation,
                l.workspaces[0].root.is_none()
            ),
            ("S1", 3, true)
        );
    }

    #[test]
    fn a_payload_matches_the_fork_documentation() {
        let root = TemplateSplit {
            orientation: Axis::H,
            layout: Kind::Tiles,
            children: vec![TemplateNode::Slot { app: "a".into() }],
        };
        let p = Payload {
            version: VERSION,
            server_instance: "S".into(),
            generation: 3,
            monitor: Monitor::Any,
            root: Some(root),
        };
        assert_eq!(
            serde_json::to_string(&p).unwrap(),
            r#"{"version":1,"server-instance":"S","generation":3,"monitor":"any","root":{"type":"split","orientation":"h","layout":"tiles","children":[{"type":"slot","app-bundle-id":"a"}]}}"#
        );
        assert!(
            serde_json::to_string(&Payload { root: None, ..p })
                .unwrap()
                .ends_with(r#""root":null}"#),
            "a clear sends root null"
        );
    }

    fn tpl(toml_when: &str, tree: &str) -> Template {
        one(&format!(
            "[[workspace-template]]\nworkspaces = [\"C\"]\n{toml_when}root = \"h\"\ntree = {tree}\n"
        ))
    }

    #[test]
    fn c29_export_names_why_a_template_stays_on_the_legacy_path() {
        let plain = r#"[{ app = "a" }]"#;
        assert_eq!(
            export(&tpl("", r#"[{ app = "a", title = "x" }]"#)),
            Err(NotExported::TitleSlot)
        );
        assert_eq!(
            export(&tpl("", r#"[[{ app = "a" }, { app = "b", title = "x" }]]"#))
                .unwrap_err()
                .to_string(),
            "title slot"
        );
        assert_eq!(
            export(&tpl("when = { external = true }\n", plain))
                .unwrap_err()
                .to_string(),
            "when external"
        );
        assert_eq!(
            export(&tpl("when = { builtin = true, portrait = false }\n", plain))
                .unwrap_err()
                .to_string(),
            "when builtin !portrait"
        );
        assert_eq!(
            export(&tpl("when = { builtin = false }\n", plain))
                .unwrap_err()
                .to_string(),
            "when !builtin"
        );
        assert_eq!(export(&tpl("", plain)).unwrap().monitor, Monitor::Any);
        assert_eq!(
            export(&tpl("when = { portrait = true }\n", plain))
                .unwrap()
                .monitor,
            Monitor::Portrait
        );
    }

    #[test]
    fn c29_a_bundle_less_slot_stays_on_the_legacy_path() {
        // AeroSpace's projector matches the raw optional bundle id; the daemon's reads say
        // NULL-APP-BUNDLE-ID for such apps, so the two would place those windows apart (V64).
        let e = export(&tpl("", r#"[{ app = "a" }, [{ app = "NULL-APP-BUNDLE-ID" }]]"#)).unwrap_err();
        assert_eq!((e.clone(), e.to_string()), (NotExported::BundlelessSlot, "bundle-less slot".to_string()));
    }

    /// A template whose root split holds `levels - 1` nested splits around one slot.
    fn deep(levels: usize) -> Template {
        let mut tree = vec![Node::Slot(Slot { app: "a".into(), title: None })];
        for _ in 1..levels {
            tree = vec![Node::Container(tree)];
        }
        Template { workspace: "C".into(), when: None, root: Axis::H, tree, source: "test".into() }
    }

    #[test]
    fn c29_export_refuses_a_template_deeper_than_32_levels_and_the_probe_reads_one_of_32() {
        assert_eq!(export(&deep(33)).map_err(|e| e.to_string()), Err("deeper than 32 levels".into()));
        let e = export(&deep(32)).expect("32 levels export");
        let stored = Stored { workspace: "C".into(), generation: 0, monitor: Some(e.monitor), root: Some(e.root), last_result: None };
        let wire = serde_json::to_vec(&Listing { server_instance: "S1".into(), workspaces: vec![stored], session: None }).unwrap();
        assert!(matches!(classify(true, &wire, ""), Probe::Present(_)), "serde_json's recursion limit must not make the probe Unknown");
    }

    #[test]
    fn i_rst_probe_session_parses_and_its_absence_is_none() {
        let old = br#"{"server-instance":"S1","workspaces":[]}"#;
        let Probe::Present(l) = classify(true, old, "") else { panic!("an older fork build") };
        assert_eq!(l.session, None);
        let new = br#"{"server-instance":"S2","workspaces":[],"session":{"restored":true,"source-instance":"S1","checkpoint-generation":42,"window-ids-stable":true,"restored-window-ids":[272991,267945],"unmatched-window-ids":[275001]}}"#;
        let Probe::Present(l) = classify(true, new, "") else { panic!("a restoring fork build") };
        let s = l.session.expect("session");
        assert_eq!((s.restored, s.source_instance.as_deref(), s.checkpoint_generation, s.window_ids_stable), (true, Some("S1"), Some(42), true));
        assert_eq!((s.restored_window_ids, s.unmatched_window_ids), (vec![272991, 267945], vec![275001]));
        let fresh = br#"{"server-instance":"S3","workspaces":[],"session":{"restored":false,"source-instance":null,"checkpoint-generation":null,"window-ids-stable":true,"restored-window-ids":[],"unmatched-window-ids":[]}}"#;
        let Probe::Present(l) = classify(true, fresh, "") else { panic!("a fresh fork start") };
        assert_eq!(l.session.map(|s| (s.restored, s.source_instance)), Some((false, None)));
    }

    fn listing(entries: &[(&str, u64, Option<&Exported>)]) -> Listing {
        let workspaces = entries
            .iter()
            .map(|(ws, generation, e)| Stored {
                workspace: ws.to_string(),
                generation: *generation,
                monitor: e.map(|e| e.monitor),
                root: e.map(|e| e.root.clone()),
                last_result: None,
            })
            .collect();
        Listing {
            server_instance: "S1".into(),
            workspaces,
            session: None,
        }
    }

    fn c() -> Exported {
        export(&tpl(
            "when = { builtin = true }\n",
            r#"[{ app = "line" }, [{ app = "igcl" }, { app = "msgr" }]]"#,
        ))
        .unwrap()
    }

    #[test]
    fn v59_plan_sync_pushes_only_what_aerospace_does_not_hold() {
        let want = BTreeMap::from([("C".to_string(), c())]);
        assert_eq!(
            plan_sync(&want, &listing(&[("C", 4, Some(&c()))])).pushes,
            [],
            "equal stored template: no push"
        );
        let first = plan_sync(&want, &listing(&[])).pushes;
        assert_eq!(first.len(), 1);
        assert_eq!(
            (
                first[0].ws.as_str(),
                first[0].payload.generation,
                first[0].payload.server_instance.as_str()
            ),
            ("C", 0, "S1")
        );
        assert_eq!(first[0].payload.root.as_ref(), Some(&c().root));
        let other = Exported {
            monitor: Monitor::Any,
            ..c()
        };
        let changed = plan_sync(&want, &listing(&[("C", 4, Some(&other))])).pushes;
        assert_eq!(
            (changed[0].payload.generation, changed[0].payload.monitor),
            (5, Monitor::BuiltIn),
            "changed: stored + 1"
        );
        let cleared = plan_sync(&want, &listing(&[("C", 6, None)])).pushes;
        assert_eq!(
            cleared[0].payload.generation, 7,
            "a cleared entry keeps its generation"
        );
    }

    #[test]
    fn v59_plan_sync_clears_what_is_no_longer_wanted() {
        let none = BTreeMap::new();
        let pushes = plan_sync(&none, &listing(&[("C", 2, Some(&c())), ("D", 3, None)])).pushes;
        assert_eq!(pushes.len(), 1, "D is already clear: {pushes:?}");
        assert_eq!(
            (
                pushes[0].ws.as_str(),
                pushes[0].payload.generation,
                pushes[0].payload.root.is_none()
            ),
            ("C", 3, true)
        );
        // Removed, pinned or not exported: none is in `wanted`.
        let titled = tpl("", r#"[{ app = "a", title = "x" }]"#);
        let pinned_c = Template {
            workspace: "P".into(),
            ..tpl("", r#"[{ app = "a" }]"#)
        };
        let w = wanted(
            [&titled, &pinned_c],
            &BTreeSet::from(["P".to_string()]),
        );
        assert!(w.is_empty(), "{w:?}");
    }

    #[test]
    fn v59_plan_sync_sends_nothing_where_the_generation_is_exhausted() {
        let want = BTreeMap::from([("C".to_string(), c()), ("D".to_string(), c())]);
        let other = Exported { monitor: Monitor::Any, ..c() };
        let stored = listing(&[("C", u64::MAX, Some(&other)), ("E", u64::MAX, Some(&c()))]);
        let plan = plan_sync(&want, &stored);
        assert_eq!(plan.pushes.iter().map(|p| p.ws.as_str()).collect::<Vec<_>>(), ["D"]);
        assert_eq!(plan.exhausted, ["C", "E"], "an update and a clear that cannot succeed");
    }

    #[test]
    fn v59_a_new_server_instance_starts_over_at_generation_zero() {
        let want = BTreeMap::from([("C".to_string(), c())]);
        let fresh = Listing {
            server_instance: "S2".into(),
            workspaces: vec![],
            session: None,
        };
        let p = &plan_sync(&want, &fresh).pushes[0];
        assert_eq!(
            (p.payload.server_instance.as_str(), p.payload.generation),
            ("S2", 0)
        );
    }

    #[test]
    fn export_writes_the_fork_payload_shape() {
        let t = one(
            "[[workspace-template]]\nworkspaces = [\"C\"]\nwhen = { builtin = true }\nroot = \"h\"\ntree = [{ app = \"a\" }, [{ app = \"b\" }]]\n",
        );
        let e = export(&t).unwrap();
        assert_eq!(e.monitor, Monitor::BuiltIn);
        assert_eq!(
            serde_json::to_string(&TemplateNode::Split(e.root)).unwrap(),
            r#"{"type":"split","orientation":"h","layout":"tiles","children":[{"type":"slot","app-bundle-id":"a"},{"type":"split","orientation":"v","layout":"tiles","children":[{"type":"slot","app-bundle-id":"b"}]}]}"#
        );
        assert_eq!(serde_json::to_value(Monitor::BuiltIn).unwrap(), "built-in");
    }
}
