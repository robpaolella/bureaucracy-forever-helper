//! The window-only poller for the site's per-raid problems lists.

use super::{
    build_with_names, OwnRefusal, ProblemRaid, ProblemsFailure, ProblemsInput, ProblemsView,
};
use crate::commands::Engine;
use crate::key::{HelperKey, SecretStore, Site, SiteClient};
use crate::raids::{Raid, RaidsView};
use crate::savedvars::Reading;
use crate::upload::{Refused, SyncStatus};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The event that carries each new problems view to the window.
pub const PROBLEMS_EVENT: &str = "problems";
const KEEP_AFTER_END: i64 = 12 * 60 * 60;

pub trait ProblemsSource {
    fn problems(
        &self,
        site: Site,
        key: &HelperKey,
        raid: &str,
    ) -> Result<super::ProblemsAnswer, ProblemsFailure>;
}
impl ProblemsSource for SiteClient {
    fn problems(
        &self,
        site: Site,
        key: &HelperKey,
        raid: &str,
    ) -> Result<super::ProblemsAnswer, ProblemsFailure> {
        SiteClient::problems(self, site, key, raid)
    }
}

#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub tick: Duration,
}
impl Default for Timing {
    fn default() -> Self {
        Self {
            tick: Duration::from_secs(60),
        }
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct StoredRaid {
    raid: ProblemRaid,
    ends_at: i64,
}

fn load_history(path: &Path) -> HashMap<String, StoredRaid> {
    let mut history = std::fs::read(path)
        .ok()
        .and_then(|bytes| serde_json::from_slice::<HashMap<String, StoredRaid>>(&bytes).ok())
        .unwrap_or_default();
    // Histories written before `ProblemRaid` carried its end time retain it on StoredRaid.
    for stored in history.values_mut() {
        stored.raid.ends_at = stored.ends_at;
    }
    history
}
fn save_history(path: &Path, history: &HashMap<String, StoredRaid>) {
    let Ok(bytes) = serde_json::to_vec(history) else {
        return;
    };
    let temp = path.with_extension("tmp");
    if std::fs::write(&temp, bytes)
        .and_then(|()| std::fs::rename(temp, path))
        .is_err()
    {
        let _ = std::fs::remove_file(path.with_extension("tmp"));
    }
}

#[derive(Default)]
struct Control {
    stopped: bool,
    visible: bool,
    refresh: bool,
}
struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
    view: Mutex<ProblemsView>,
    history: Mutex<HashMap<String, StoredRaid>>,
    history_path: PathBuf,
}
impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn wait(&self, wait: Duration) {
        let deadline = Instant::now() + wait;
        let mut control = self.control();
        while !control.stopped && control.visible && !control.refresh {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return;
            }
            control = self
                .wake
                .wait_timeout(control, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        control.refresh = false;
    }
    fn wait_hidden(&self, wait: Duration) {
        let mut control = self.control();
        if !control.stopped && !control.visible {
            control = self
                .wake
                .wait_timeout(control, wait)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        control.refresh = false;
    }
}

/// What the poller reads from the app.
pub struct Inputs<P, R, L, O, N> {
    pub source: P,
    pub raids: R,
    pub readings: L,
    pub own_refusals: O,
    pub now: N,
    /// App-data file retaining current raid timing across helper restarts.
    pub history_path: PathBuf,
}

/// The running poller. It makes no calls while the window is hidden.
#[derive(Clone)]
pub struct Poller {
    shared: Arc<Shared>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}
impl Poller {
    pub fn start<S, P, R, L, O, N>(
        engine: Engine<S>,
        inputs: Inputs<P, R, L, O, N>,
        timing: Timing,
        on_change: impl Fn(&ProblemsView) + Send + Sync + 'static,
    ) -> Self
    where
        S: SecretStore + Send + Sync + 'static,
        P: ProblemsSource + Send + 'static,
        R: Fn() -> RaidsView + Send + 'static,
        L: Fn() -> Vec<Reading> + Send + 'static,
        O: Fn(&[Reading]) -> Vec<OwnRefusal> + Send + 'static,
        N: Fn() -> i64 + Send + 'static,
    {
        let history_path = inputs.history_path.clone();
        let shared = Arc::new(Shared {
            control: Mutex::default(),
            wake: Condvar::new(),
            view: Mutex::new(ProblemsView::default()),
            history: Mutex::new(load_history(&history_path)),
            history_path,
        });
        let thread = {
            let shared = Arc::clone(&shared);
            let changed = Arc::new(on_change);
            std::thread::spawn(move || run(&shared, &engine, inputs, timing, &*changed))
        };
        Self {
            shared,
            thread: Arc::new(Mutex::new(Some(thread))),
        }
    }
    pub fn view(&self) -> ProblemsView {
        self.shared
            .view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
    /// Opens or hides the reading schedule. Opening immediately reads; hiding never does.
    pub fn set_visible(&self, visible: bool) {
        let mut control = self.shared.control();
        control.visible = visible;
        control.refresh = visible;
        drop(control);
        self.shared.wake.notify_all();
    }
    /// An upload reached a `rejected` or `pending` answer. This only wakes an open window.
    pub fn upload_answered(&self) {
        let mut control = self.shared.control();
        if control.visible {
            control.refresh = true;
            self.shared.wake.notify_all();
        }
    }
    pub fn stop(&self) {
        self.shared.control().stopped = true;
        self.shared.wake.notify_all();
    }
    pub fn join(&self) {
        if let Some(thread) = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take() {
            let _ = thread.join();
        }
    }
}

fn run<S, P, R, L, O, N>(
    shared: &Shared,
    engine: &Engine<S>,
    inputs: Inputs<P, R, L, O, N>,
    timing: Timing,
    on_change: &dyn Fn(&ProblemsView),
) where
    S: SecretStore,
    P: ProblemsSource,
    R: Fn() -> RaidsView,
    L: Fn() -> Vec<Reading>,
    O: Fn(&[Reading]) -> Vec<OwnRefusal>,
    N: Fn() -> i64,
{
    let Inputs {
        source,
        raids,
        readings,
        own_refusals,
        now,
        ..
    } = inputs;
    loop {
        let visible = {
            let control = shared.control();
            if control.stopped {
                return;
            }
            control.visible
        };
        // Keep timing data fresh even while hidden, but never call the problems endpoint.
        let current = raids();
        {
            let mut history = shared.history.lock().unwrap_or_else(|e| e.into_inner());
            remember_raids(&mut history, &current.raids);
            history.retain(|_, raid| now() <= raid.ends_at + KEEP_AFTER_END);
            save_history(&shared.history_path, &history);
        }
        if !visible {
            shared.wait_hidden(timing.tick);
            continue;
        }
        let readings = readings();
        let history = shared
            .history
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let selected = select_raids(&current.raids, &history, &readings, now());
        let (site, key) = engine.upload_target();
        let inputs = match key {
            Ok(Some(key)) => selected
                .into_iter()
                .map(|raid| ProblemsInput {
                    answer: source.problems(site, &key, &raid.id),
                    raid,
                    snapshot: None,
                })
                .collect(),
            _ => Vec::new(),
        };
        let previous = shared
            .view
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let next = build_with_names(
            inputs,
            &readings,
            &own_refusals(&readings),
            &HashMap::new(),
            site,
            &previous,
        );
        if next != previous {
            *shared.view.lock().unwrap_or_else(|e| e.into_inner()) = next.clone();
            on_change(&next);
        }
        shared.wait(timing.tick);
    }
}

fn remember_raids(known: &mut HashMap<String, StoredRaid>, raids: &[Raid]) {
    for raid in raids {
        let raid = ProblemRaid::from(raid);
        known.insert(
            raid.id.clone(),
            StoredRaid {
                ends_at: raid.ends_at,
                raid,
            },
        );
    }
}

/// Current reserves raids plus the raid with the most recent saved award until twelve hours
/// after it ended. `known` is deliberately retained after a raid leaves the upcoming list.
fn select_raids(
    current: &[Raid],
    known: &HashMap<String, StoredRaid>,
    readings: &[Reading],
    now: i64,
) -> Vec<ProblemRaid> {
    let mut selected: Vec<_> = current.iter().map(ProblemRaid::from).collect();
    let ids: HashSet<_> = selected.iter().map(|raid| raid.id.as_str()).collect();
    if let Some(id) = last_awarded_raid(readings) {
        if let Some(raid) = known
            .get(id.as_str())
            .filter(|raid| now <= raid.ends_at + KEEP_AFTER_END)
        {
            if !ids.contains(id.as_str()) {
                selected.push(raid.raid.clone());
            }
        }
    }
    selected
}

fn last_awarded_raid(readings: &[Reading]) -> Option<String> {
    readings
        .iter()
        .flat_map(|reading| reading.awards.iter())
        .flat_map(|(raid, awards)| {
            awards
                .iter()
                .filter_map(move |award| award["at"].as_i64().map(|at| (at, raid)))
        })
        .max_by_key(|(at, _)| *at)
        .map(|(_, raid)| raid.clone())
}

/// Associates a runner refusal with its saved operation so the builder can mark it "yours".
pub fn own_refusals(readings: &[Reading], status: &SyncStatus) -> Vec<OwnRefusal> {
    let SyncStatus::Refused { records, .. } = status else {
        return Vec::new();
    };
    records
        .iter()
        .filter_map(|refusal| {
            find_raid(readings, refusal).map(|raid| OwnRefusal {
                raid,
                refusal: refusal.clone(),
            })
        })
        .collect()
}
fn find_raid(readings: &[Reading], refusal: &Refused) -> Option<String> {
    readings
        .iter()
        .flat_map(|reading| reading.operations.iter().chain(reading.awards.iter()))
        .find_map(|(raid, records)| {
            records
                .iter()
                .any(|record| {
                    record["id"] == refusal.id
                        || record["key"] == refusal.id
                        || record["award"]["id"] == refusal.id
                })
                .then(|| raid.clone())
        })
}

#[cfg(test)]
mod tests;
