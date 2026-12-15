//! V74, V82: what an AeroSpace restart means for the daemon's records. A new server run gets
//! new window ids unless it restored the old run's session exactly (I.rst.probe), so the
//! records are kept only when the probe proves they still name the same windows.

use crate::aero::WindowEvent;
use crate::native::{Listing, Probe};
use crate::state::{Persisted, ServerProvenance};
use std::collections::BTreeSet;
use std::time::{Duration, Instant};

/// V74: bounded retries while the probe says nothing; later triggers retry after these.
pub const RETRY: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(5)];

/// Whether the records may be used. `Pending` holds every write that depends on them.
#[derive(Debug, Default)]
pub enum Gate {
    #[default]
    Idle,
    Pending {
        /// The server generation this gate judges.
        server_gen: u64,
        /// Current-generation window events, in arrival order, replayed once resolved.
        buffered: Vec<WindowEvent>,
        retries: usize,
        retry_at: Option<Instant>,
        /// Why it is still pending (the last probe's answer).
        why: String,
    },
}

impl Gate {
    pub fn is_pending(&self) -> bool {
        matches!(self, Gate::Pending { .. })
    }

    pub fn retry_at(&self) -> Option<Instant> {
        match self {
            Gate::Pending { retry_at, .. } => *retry_at,
            Gate::Idle => None,
        }
    }
}

/// What a probe says about the records.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    /// The probe did not answer: nothing is known yet.
    Wait(String),
    /// The same server run: only the daemon restarted (V7, V14).
    DaemonOnly,
    /// The new run restored the saved run's session with the same window ids.
    Restored { restored: BTreeSet<u32>, unmatched: Vec<u32>, provenance: ServerProvenance },
    /// Window ids are void: V51 + V67. `restored`: AeroSpace still restored its session, so its rule
    /// floats are still floating and carry over by app (V85).
    Fallback { provenance: Option<ServerProvenance>, why: String, restored: bool },
}

pub fn provenance_of(l: &Listing) -> ServerProvenance {
    ServerProvenance { server_instance: l.server_instance.clone(), checkpoint_generation: l.session.as_ref().and_then(|s| s.checkpoint_generation) }
}

fn ids(v: &[u64]) -> BTreeSet<u32> {
    v.iter().filter_map(|&i| u32::try_from(i).ok()).collect()
}

/// V74: judge `probe` against the saved provenance (C39 fallbacks included).
pub fn verdict(saved: Option<&ServerProvenance>, probe: &Probe) -> Verdict {
    let l = match probe {
        Probe::Unknown(e) => return Verdict::Wait(e.clone()),
        Probe::Absent => return Verdict::Fallback { provenance: None, why: "stock AeroSpace restores no session".into(), restored: false },
        Probe::Present(l) => l,
    };
    let saved = saved.map(|s| s.server_instance.as_str());
    if saved == Some(l.server_instance.as_str()) {
        return Verdict::DaemonOnly;
    }
    let why = match (&l.session, saved) {
        (_, None) => "no server provenance saved",
        (None, _) => "this AeroSpace build reports no session",
        (Some(s), _) if !s.restored => "AeroSpace started without restoring a session",
        (Some(s), _) if !s.window_ids_stable => "window ids are not stable (experimental-native-tabs)",
        (Some(s), Some(i)) if s.source_instance.as_deref() != Some(i) => "the restored session came from another server run",
        (Some(s), _) => {
            return Verdict::Restored { restored: ids(&s.restored_window_ids), unmatched: ids(&s.unmatched_window_ids).into_iter().collect(), provenance: provenance_of(l) };
        }
    };
    let restored = l.session.as_ref().is_some_and(|s| s.restored);
    Verdict::Fallback { provenance: Some(provenance_of(l)), why: why.into(), restored }
}

/// The record changes a verdict makes, and nothing else (no command, no save): the worker and
/// `reconcile --dry-run`'s peek share it. `Restored` keeps the rule and template records and
/// prunes rule floats to restored windows; `Fallback` voids every record (V51, V67).
pub fn apply(v: &Verdict, p: &mut Persisted) {
    match v {
        Verdict::Wait(_) | Verdict::DaemonOnly => {}
        Verdict::Restored { restored, provenance, .. } => {
            p.server_provenance = Some(provenance.clone());
            let floated = &mut p.exclusive_tiling.rule_floated;
            for set in floated.values_mut() {
                set.retain(|f| restored.contains(&f.window_id));
            }
            floated.retain(|_, set| !set.is_empty());
        }
        Verdict::Fallback { provenance, restored, .. } => {
            if let Some(prov) = provenance {
                p.server_provenance = Some(prov.clone());
            }
            p.template_records.clear();
            p.exclusive_tiling.records.clear();
            let tiling = &mut p.exclusive_tiling;
            if *restored {
                for (ws, set) in std::mem::take(&mut tiling.rule_floated) {
                    let carry = tiling.carried_floats.entry(ws).or_default();
                    for f in set {
                        *carry.entry(f.app).or_default() += 1;
                    }
                }
            } else {
                tiling.rule_floated.clear();
                tiling.carried_floats.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::native::SessionInfo;
    use crate::state::{Floated, RuleRecord, TemplateRecord};

    fn saved(i: &str) -> ServerProvenance {
        ServerProvenance { server_instance: i.into(), checkpoint_generation: None }
    }

    fn session(source: Option<&str>, restored: bool, stable: bool) -> SessionInfo {
        SessionInfo {
            restored,
            source_instance: source.map(Into::into),
            checkpoint_generation: source.map(|_| 42),
            window_ids_stable: stable,
            restored_window_ids: vec![300, 800],
            unmatched_window_ids: vec![905, 901, u64::from(u32::MAX) + 1],
        }
    }

    fn present(instance: &str, s: Option<SessionInfo>) -> Probe {
        Probe::Present(Listing { server_instance: instance.into(), workspaces: vec![], session: s })
    }

    #[test]
    fn v74_same_instance_is_a_daemon_restart() {
        assert_eq!(verdict(Some(&saved("S1")), &present("S1", None)), Verdict::DaemonOnly);
    }

    #[test]
    fn v74_restored_exact_session_keeps_records_and_orders_unmatched() {
        let v = verdict(Some(&saved("S1")), &present("S2", Some(session(Some("S1"), true, true))));
        let Verdict::Restored { restored, unmatched, provenance } = v else { panic!("{v:?}") };
        assert_eq!(restored, BTreeSet::from([300, 800]));
        assert_eq!(unmatched, [901, 905], "ascending, an id past u32 dropped");
        assert_eq!(provenance, ServerProvenance { server_instance: "S2".into(), checkpoint_generation: Some(42) });
    }

    #[test]
    fn v74_c39_every_other_answer_falls_back() {
        let s1 = saved("S1");
        let cases = [
            (Some(&s1), present("S2", None), "no session"),
            (Some(&s1), present("S2", Some(session(None, false, true))), "not restored"),
            (Some(&s1), present("S2", Some(session(Some("S1"), true, false))), "unstable ids"),
            (Some(&s1), present("S2", Some(session(Some("S0"), true, true))), "another source"),
            (None, present("S2", Some(session(Some("S1"), true, true))), "nothing saved"),
        ];
        for (sv, probe, what) in cases {
            assert!(matches!(verdict(sv, &probe), Verdict::Fallback { provenance: Some(ref p), .. } if p.server_instance == "S2"), "{what}");
        }
        assert!(matches!(verdict(Some(&s1), &Probe::Absent), Verdict::Fallback { provenance: None, .. }));
        assert_eq!(verdict(Some(&s1), &Probe::Unknown("timeout".into())), Verdict::Wait("timeout".into()));
    }

    fn records() -> Persisted {
        let mut p = Persisted { server_provenance: Some(saved("S1")), ..Default::default() };
        p.exclusive_tiling.rule_floated.insert("T".into(), BTreeSet::from([Floated { window_id: 800, app: "a".into() }, Floated { window_id: 9, app: "b".into() }]));
        p.exclusive_tiling.rule_floated.insert("C".into(), BTreeSet::from([Floated { window_id: 7, app: "c".into() }]));
        p.exclusive_tiling.records.insert("T".into(), RuleRecord { else_action: Default::default(), tiling_allowlist: vec![] });
        p.template_records.insert("C".into(), TemplateRecord { fingerprint: "h[a]".into(), slots: Default::default(), rest: vec![], stuck: false });
        p
    }

    #[test]
    fn v74_apply_restored_prunes_floats_to_restored_windows_only() {
        let mut p = records();
        let v = verdict(Some(&saved("S1")), &present("S2", Some(session(Some("S1"), true, true))));
        apply(&v, &mut p);
        assert_eq!(p.exclusive_tiling.rule_floated.len(), 1, "C held only a window that did not come back");
        assert_eq!(p.exclusive_tiling.rule_floated["T"].iter().map(|f| f.window_id).collect::<Vec<_>>(), [800]);
        assert!(p.exclusive_tiling.records.contains_key("T") && p.template_records.contains_key("C"));
        assert_eq!(p.server_provenance.map(|s| s.server_instance), Some("S2".into()));
    }

    #[test]
    fn v74_apply_fallback_voids_every_record_and_wait_changes_nothing() {
        let mut p = records();
        apply(&Verdict::Wait("x".into()), &mut p);
        apply(&Verdict::DaemonOnly, &mut p);
        assert_eq!(p, records());
        apply(&Verdict::Fallback { provenance: None, why: String::new(), restored: false }, &mut p);
        assert!(p.template_records.is_empty() && p.exclusive_tiling.records.is_empty() && p.exclusive_tiling.rule_floated.is_empty());
        assert_eq!(p.server_provenance, Some(saved("S1")), "Absent names no new run");
    }

    #[test]
    fn v85_fallback_flags_a_restored_session_and_apply_carries_floats_by_app() {
        use std::collections::BTreeMap;
        let s1 = saved("S1");
        let flag = |p: Probe| matches!(verdict(Some(&s1), &p), Verdict::Fallback { restored: true, .. });
        assert!(flag(present("S2", Some(session(Some("S1"), true, false)))), "unstable ids");
        assert!(flag(present("S2", Some(session(Some("S0"), true, true)))), "another source");
        assert!(!flag(present("S2", Some(session(None, false, true)))), "not restored");
        assert!(!flag(present("S2", None)), "no session");
        assert!(!flag(Probe::Absent), "stock AeroSpace");
        let mut p = records();
        p.exclusive_tiling.carried_floats.insert("T".into(), BTreeMap::from([("a".to_string(), 1)]));
        apply(&Verdict::Fallback { provenance: None, why: String::new(), restored: true }, &mut p);
        assert!(p.exclusive_tiling.rule_floated.is_empty() && p.exclusive_tiling.records.is_empty());
        assert_eq!(p.exclusive_tiling.carried_floats["T"], BTreeMap::from([("a".to_string(), 2), ("b".to_string(), 1)]), "merged with the unused carry");
        assert_eq!(p.exclusive_tiling.carried_floats["C"], BTreeMap::from([("c".to_string(), 1)]));
        apply(&Verdict::Fallback { provenance: None, why: String::new(), restored: false }, &mut p);
        assert!(p.exclusive_tiling.carried_floats.is_empty(), "plain V67: AeroSpace re-tiled every float");
    }
}
