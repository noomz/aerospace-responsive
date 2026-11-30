//! Native workspace templates (SPEC "native workspace templates"): a fork AeroSpace that holds
//! templates itself. This module owns the wire format it speaks (I.nat.push), what the daemon
//! exports there (C29), and the projection both sides share (V64).

use crate::config::{Axis, Kind, Node, Pred, Slot};
use crate::template::{self, Template, Tree};
use crate::world::WinInfo;
use serde::{Deserialize, Serialize};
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
    /// A `when` other than absent, `{ builtin = true }` or `{ portrait = true }`, in words.
    When(String),
}

impl fmt::Display for NotExported {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NotExported::TitleSlot => write!(f, "title slot"),
            NotExported::When(words) => write!(f, "when {words}"),
        }
    }
}

/// C29: `t` as AeroSpace can hold it, or why it cannot.
pub fn export(t: &Template) -> Result<Exported, NotExported> {
    fn split(axis: Axis, nodes: &[Node]) -> Result<TemplateSplit, NotExported> {
        let children = nodes
            .iter()
            .map(|n| match n {
                Node::Slot(Slot { title: Some(_), .. }) => Err(NotExported::TitleSlot),
                Node::Slot(Slot { app, title: None }) => {
                    Ok(TemplateNode::Slot { app: app.clone() })
                }
                Node::Container(c) => split(axis.opposite(), c).map(TemplateNode::Split),
            })
            .collect::<Result<_, _>>()?;
        Ok(TemplateSplit {
            orientation: axis,
            layout: Kind::Tiles,
            children,
        })
    }
    let monitor = match &t.when {
        None => Monitor::Any,
        Some(p)
            if *p
                == (Pred {
                    builtin: Some(true),
                    ..Pred::default()
                }) =>
        {
            Monitor::BuiltIn
        }
        Some(p)
            if *p
                == (Pred {
                    portrait: Some(true),
                    ..Pred::default()
                }) =>
        {
            Monitor::Portrait
        }
        Some(p) => return Err(NotExported::When(template::pred_words(p))),
    };
    Ok(Exported {
        monitor,
        root: split(t.root, &t.tree)?,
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
