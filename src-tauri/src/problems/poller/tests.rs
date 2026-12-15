use super::*;
use crate::key::{HelperKey, KeyEngine, SecretStore, Site, StoreError};
use crate::raids::{RaidsState, RaidsView};
use crate::savedvars::{Reading, Selection};
use serde_json::json;
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::{Arc, Mutex};

fn raid(id: &str, start: i64, duration: i64) -> Raid {
    Raid {
        id: id.into(),
        code: "c".into(),
        name: format!("Raid {id}"),
        starts_at: start,
        duration_min: duration,
        instance: None,
        has_loot_table: true,
    }
}
fn reading(raid: &str, at: i64) -> Reading {
    let mut awards = BTreeMap::new();
    awards.insert(raid.into(), vec![json!({"id": "award", "at": at})]);
    Reading {
        account: "a".into(),
        saved_at: at,
        selection: Selection::default(),
        operations: BTreeMap::new(),
        awards,
        no_raid: vec![],
        no_raid_ops: vec![],
    }
}

#[test]
fn selects_reserves_raids_and_the_last_awarded_raid_through_twelve_hours_after_its_end() {
    let current = vec![raid("upcoming", 100, 60), raid("cancelled", 200, 60)];
    let mut known = HashMap::new();
    remember_raids(&mut known, &current);
    known.insert(
        "last".into(),
        StoredRaid {
            raid: ProblemRaid {
                id: "last".into(),
                name: "Last".into(),
                starts_at: 0,
                ends_at: 3_600,
                cancelled: false,
            },
            ends_at: 3_600,
        },
    );
    known.insert(
        "ended-cancelled".into(),
        StoredRaid {
            raid: ProblemRaid {
                id: "ended-cancelled".into(),
                name: "Cancelled raid".into(),
                starts_at: 0,
                ends_at: 3_600,
                cancelled: true,
            },
            ends_at: 3_600,
        },
    );
    let readings = vec![reading("last", 50), reading("older", 40)];
    assert_eq!(
        select_raids(&current, &known, &readings, 3_600 + KEEP_AFTER_END)
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["upcoming", "cancelled", "last"]
    );
    assert_eq!(
        select_raids(&current, &known, &readings, 3_601 + KEEP_AFTER_END)
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        ["upcoming", "cancelled"]
    );

    let ended = vec![reading("ended-cancelled", 60)];
    let selected = select_raids(&[], &known, &ended, 3_600 + KEEP_AFTER_END);
    assert_eq!(selected.len(), 1);
    assert_eq!(selected[0].id, "ended-cancelled");
    assert!(selected[0].cancelled);
    assert!(select_raids(&[], &known, &ended, 3_601 + KEEP_AFTER_END).is_empty());
}

#[derive(Default)]
struct Store;
impl SecretStore for Store {
    fn save(&self, _: Site, _: &HelperKey) -> Result<(), StoreError> {
        Ok(())
    }
    fn read(&self, _: Site) -> Result<Option<HelperKey>, StoreError> {
        Ok(Some(
            HelperKey::parse("bfh_q7Xk2mP9vR4tW8yZ1aB3cD5eF6gH0iJ-kL_nO2pQ4sA").unwrap(),
        ))
    }
    fn delete(&self, _: Site) -> Result<(), StoreError> {
        Ok(())
    }
}
#[derive(Clone, Default)]
struct Source(Arc<Mutex<usize>>);
impl ProblemsSource for Source {
    fn problems(
        &self,
        _: Site,
        _: &HelperKey,
        raid: &str,
    ) -> Result<super::super::ProblemsAnswer, ProblemsFailure> {
        *self.0.lock().unwrap() += 1;
        Ok(super::super::ProblemsAnswer {
            raid: raid.into(),
            generated: 1_000,
            rejected: vec![],
            pending: vec![],
        })
    }
}
struct ScriptedSource(Mutex<VecDeque<Result<super::super::ProblemsAnswer, ProblemsFailure>>>);
impl ProblemsSource for ScriptedSource {
    fn problems(
        &self,
        _: Site,
        _: &HelperKey,
        _: &str,
    ) -> Result<super::super::ProblemsAnswer, ProblemsFailure> {
        self.0
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or(Err(ProblemsFailure::TryLater { retry_after: None }))
    }
}

fn engine() -> Engine<Store> {
    let path = std::env::temp_dir().join(format!("bf-problems-poller-{}", std::process::id()));
    Engine::new(KeyEngine::open(
        path,
        Store,
        crate::key::SiteClient::default(),
    ))
}
fn wait_for(done: impl Fn() -> bool) {
    for _ in 0..100 {
        if done() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out");
}

#[test]
fn reads_on_open_each_tick_and_after_upload_but_never_while_hidden() {
    let source = Source::default();
    let calls = source.0.clone();
    let poller = Poller::start(
        engine(),
        Inputs {
            source,
            raids: || RaidsView {
                state: RaidsState::Fresh,
                raids: vec![raid("r", 1, 60)],
            },
            readings: Vec::new,
            own_refusals: |_: &[Reading]| Vec::new(),
            now: || 1,
            history_path: std::env::temp_dir()
                .join(format!("bf-problems-history-{}", std::process::id())),
        },
        Timing {
            tick: Duration::from_millis(30),
        },
        |_| {},
    );
    std::thread::sleep(Duration::from_millis(50));
    assert_eq!(*calls.lock().unwrap(), 0);
    poller.set_visible(true);
    wait_for(|| *calls.lock().unwrap() >= 2);
    poller.set_visible(false);
    let hidden = *calls.lock().unwrap();
    std::thread::sleep(Duration::from_millis(70));
    assert_eq!(*calls.lock().unwrap(), hidden);
    poller.set_visible(true);
    wait_for(|| *calls.lock().unwrap() > hidden);
    let before = *calls.lock().unwrap();
    poller.upload_answered();
    wait_for(|| *calls.lock().unwrap() > before);
    poller.stop();
    poller.join();
}

#[test]
fn saves_current_raid_timing_for_a_restart_while_the_window_is_hidden() {
    let path =
        std::env::temp_dir().join(format!("bf-problems-history-save-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let mut history = HashMap::new();
    remember_raids(&mut history, &[raid("r", 100, 60)]);
    save_history(&path, &history);
    let restored = load_history(&path);
    assert_eq!(restored["r"].ends_at, 3_700);
    assert_eq!(restored["r"].raid.ends_at, 3_700);
    let _ = std::fs::remove_file(path);
}

#[test]
fn emits_a_stale_retained_view_after_a_failed_read() {
    let views = Arc::new(Mutex::new(Vec::new()));
    let source = ScriptedSource(Mutex::new(VecDeque::from([
        Ok(super::super::ProblemsAnswer {
            raid: "r".into(),
            generated: 1_000,
            rejected: vec![super::super::SiteProblem {
                id: "refused".into(),
                code: Some("unknown-character".into()),
                kind: "award".into(),
                key: None,
                at: 900,
            }],
            pending: vec![],
        }),
        Err(ProblemsFailure::TryLater { retry_after: None }),
    ])));
    let path =
        std::env::temp_dir().join(format!("bf-problems-history-stale-{}", std::process::id()));
    let _ = std::fs::remove_file(&path);
    let poller = Poller::start(
        engine(),
        Inputs {
            source,
            raids: || RaidsView {
                state: RaidsState::Fresh,
                raids: vec![raid("r", 1, 60)],
            },
            readings: Vec::new,
            own_refusals: |_: &[Reading]| Vec::new(),
            now: || 1,
            history_path: path.clone(),
        },
        Timing {
            tick: Duration::from_millis(20),
        },
        {
            let views = Arc::clone(&views);
            move |view| views.lock().unwrap().push(view.clone())
        },
    );
    poller.set_visible(true);
    wait_for(|| views.lock().unwrap().len() >= 2);
    poller.stop();
    poller.join();
    let views = views.lock().unwrap();
    assert_eq!(views[1].raids, views[0].raids);
    assert_eq!(views[1].checked_at, Some(1_000));
    assert_eq!(views[1].stale_at, Some(1_000));
    let _ = std::fs::remove_file(path);
}

#[test]
fn maps_a_runner_refusal_back_to_its_raid() {
    let mut saved = reading("r1", 1);
    saved
        .operations
        .insert("r1".into(), vec![json!({"id": "refused"})]);
    let status = SyncStatus::Refused {
        records: vec![Refused {
            seq: 1,
            id: "refused".into(),
            item: None,
            character: None,
            code: "x".into(),
        }],
        other_site: 0,
    };
    assert_eq!(own_refusals(&[saved], &status)[0].raid, "r1");
}
