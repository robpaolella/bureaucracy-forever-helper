//! Keeps the add-on's inbox current: for every raid on the upcoming list it fetches the
//! snapshot and the catch-up (ADDON-SPEC 7.1), writes them with the inbox writer, and tells
//! the window when the officer has to type `/reload` for the game to read them. The last
//! snapshots' raids and bosses stay readable for the chat log follower (`known_raids`).
//!
//! Each pass waits for the raids list to be good, fetches every raid's two documents one
//! request at a time, and only then compares the result with what was last written, ignoring
//! the `written` time. A result that is the same writes nothing and says nothing. Any failed
//! fetch ends the pass with the old file untouched, so the game never gets half a list.
//!
//! The site allows a key 30 requests a minute (7.6). This timer never sends two requests closer
//! than `spacing`: at most 20 a minute whatever the number of raids, and the real site client
//! also makes every request wait its turn on the one budget the raids list and the uploader
//! share (`throttle`). A `429` is waited out as the site asks.
//!
//! The first file written (none there) is "in the game"; a later change is a reload prompt,
//! and so is a file on disk from an earlier run that differs, but only if the game was
//! running at the write or can't be told: a game that is closed reads the file when it
//! starts. The prompt stays until the game saves its variables after the write, which it
//! does at `/reload`, or until a game process is seen that started after the write.
//!
//! Once a raid's `reservesLockAt` has passed, the first snapshot built at or after it is
//! written even if nothing else changed (ADDON-SPEC 7.3), once per raid and lock time; that
//! write asks for no reload and leaves one already asked for as it is.

use crate::chatlog::{Env, KnownRaid, NamedRaid};
use crate::commands::Engine;
use crate::game_running::GameStatus;
use crate::inbox::{self, InboxError, OnDisk, RaidData};
use crate::key::{HelperKey, SecretStore, Site, SiteClient, SiteError};
use crate::raids::{Raid, RaidsFailure, RaidsState, RaidsView};
use serde::Serialize;
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// The event that carries each new reserves view to the window.
pub const RESERVES_EVENT: &str = "reserves";

/// Which document of a raid to fetch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Snapshot,
    Catchup,
}

/// Where a raid's documents come from: the site client, or a fake one in tests.
pub trait ReservesSource {
    fn fetch(
        &self,
        site: Site,
        key: &HelperKey,
        raid_id: &str,
        part: Part,
    ) -> Result<Value, RaidsFailure>;
}

impl ReservesSource for SiteClient {
    fn fetch(
        &self,
        site: Site,
        key: &HelperKey,
        raid_id: &str,
        part: Part,
    ) -> Result<Value, RaidsFailure> {
        let part = match part {
            // Asks for the roster and stand-by lists too; a site that predates them ignores it.
            Part::Snapshot => "snapshot?include=roster",
            Part::Catchup => "catchup",
        };
        self.raid_document(site, key, raid_id, part)
    }
}

/// How the reserves stand in the game.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum ReservesState {
    /// Nothing written since the app, the key or the site changed, or no raids to prepare.
    Waiting,
    /// These raids' reserves are in the inbox and nothing has changed since.
    InGame { raids: Vec<String> },
    /// The inbox changed and the game hasn't read it yet: `changed` are the raids that did.
    Reload {
        raids: Vec<String>,
        changed: Vec<String>,
    },
}

/// The reserves and what happened to them, as the commands and event carry it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReservesView {
    pub state: ReservesState,
    /// Goes up with every write the officer should hear about (the first, or a change), so
    /// the window raises one notice per count however often it is told.
    pub changes: u64,
    /// Whether the latest counted write was the first.
    pub first: bool,
    /// Why the latest write was refused, in plain words; the old file is as it was.
    pub problem: Option<String>,
}

impl ReservesView {
    fn waiting() -> Self {
        ReservesView {
            state: ReservesState::Waiting,
            changes: 0,
            first: false,
            problem: None,
        }
    }
}

/// How long to wait between requests and passes.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    /// Between passes: reserves are polled no more often than every 30 s.
    pub tick: Duration,
    /// The least gap between two requests.
    pub spacing: Duration,
    /// While the raids list isn't known yet.
    pub pending: Duration,
    /// After the site said the helper is off, or the secure store failed.
    pub slow: Duration,
    /// After a refused key: until the key or site changes.
    pub stopped: Duration,
    /// The longest wait taken on the site's `Retry-After`.
    pub max_retry_after: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            tick: Duration::from_secs(30),
            spacing: Duration::from_secs(3),
            pending: Duration::from_secs(2),
            slow: Duration::from_secs(300),
            stopped: Duration::from_secs(24 * 3600),
            max_retry_after: Duration::from_secs(3600),
        }
    }
}

impl Timing {
    /// The most requests a minute this timer can send, however many raids there are.
    pub fn most_per_minute(&self) -> u64 {
        60_000 / (self.spacing.as_millis().max(1) as u64)
    }

    /// How long to wait after a failed fetch: the site's `Retry-After` if it gave one, but
    /// never less than the tick or more than `max_retry_after`.
    fn after_failure(&self, failure: &RaidsFailure) -> Duration {
        match &failure.error {
            SiteError::KeyRefused(_) => self.stopped,
            SiteError::HelperOff | SiteError::StagingNotOpen => self.slow,
            SiteError::Unreachable { .. } => failure
                .retry_after
                .map_or(self.tick, |s| {
                    Duration::from_secs(s).min(self.max_retry_after)
                })
                .max(self.tick),
        }
    }
}

#[derive(Default)]
struct Control {
    /// Goes up on every restart, so a pass can tell its key and site are out of date.
    generation: u64,
    stopped: bool,
}

struct Inner {
    view: ReservesView,
    /// When the latest write was made, Unix seconds.
    written_at: i64,
    /// The raids and bosses of the last snapshots fetched, for the chat log follower.
    known: Option<Vec<NamedRaid>>,
}

struct Shared {
    control: Mutex<Control>,
    wake: Condvar,
    inner: Mutex<Inner>,
}

impl Shared {
    fn control(&self) -> MutexGuard<'_, Control> {
        self.control.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn outdated(&self, generation: u64) -> bool {
        let control = self.control();
        control.stopped || control.generation != generation
    }

    /// Waits for `wait`; false if a stop or restart came first.
    fn sleep(&self, generation: u64, wait: Duration) -> bool {
        let deadline = Instant::now() + wait;
        let mut control = self.control();
        while !control.stopped && control.generation == generation {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return true;
            }
            control = self
                .wake
                .wait_timeout(control, left)
                .unwrap_or_else(|e| e.into_inner())
                .0;
        }
        false
    }
}

/// The running reserves timer, held as app state.
#[derive(Clone)]
pub struct Reserves {
    shared: Arc<Shared>,
    on_change: Arc<dyn Fn(&ReservesView) + Send + Sync>,
    thread: Arc<Mutex<Option<JoinHandle<()>>>>,
}

/// What the timer reads from the app.
pub struct Inputs<R, V, T, N, G> {
    pub source: R,
    /// The upcoming raids list.
    pub raids: V,
    /// The inbox file, once a game folder is known.
    pub target: T,
    /// The time now, Unix seconds.
    pub now: N,
    /// Whether the game is running, and since when.
    pub game: G,
    pub timing: Timing,
}

impl Reserves {
    /// Starts the timer with the key and site from `engine`. `on_change` hears every change
    /// of the view.
    pub fn start<S, R, V, T, N, G>(
        engine: Engine<S>,
        inputs: Inputs<R, V, T, N, G>,
        on_change: impl Fn(&ReservesView) + Send + Sync + 'static,
    ) -> Reserves
    where
        S: SecretStore + Send + Sync + 'static,
        R: ReservesSource + Send + 'static,
        V: Fn() -> RaidsView + Send + 'static,
        T: Fn() -> Option<PathBuf> + Send + 'static,
        N: Fn() -> i64 + Send + 'static,
        G: Fn() -> GameStatus + Send + 'static,
    {
        let shared = Arc::new(Shared {
            control: Mutex::default(),
            wake: Condvar::new(),
            inner: Mutex::new(Inner {
                view: ReservesView::waiting(),
                written_at: 0,
                known: None,
            }),
        });
        let on_change: Arc<dyn Fn(&ReservesView) + Send + Sync> = Arc::new(on_change);
        let thread = {
            let (shared, on_change) = (Arc::clone(&shared), Arc::clone(&on_change));
            std::thread::spawn(move || run(&shared, &engine, inputs, &*on_change))
        };
        Reserves {
            shared,
            on_change,
            thread: Arc::new(Mutex::new(Some(thread))),
        }
    }

    /// How the reserves stand now.
    pub fn view(&self) -> ReservesView {
        self.shared.inner().view.clone()
    }

    /// The raids and bosses of the last snapshots fetched for the current site and key, or
    /// `None` before the first fetch since the app, the key or the site changed. A failed
    /// fetch keeps the last ones.
    pub fn known_raids(&self) -> Option<Vec<NamedRaid>> {
        self.shared.inner().known.clone()
    }

    /// The key or site changed: forget what was written and fetch again now.
    pub fn restart(&self) {
        let view = {
            // The inner state first, then the control, the order a pass publishes in.
            let mut inner = self.shared.inner();
            self.shared.control().generation += 1;
            // The count keeps rising, so a notice already raised isn't raised again.
            inner.view = ReservesView {
                changes: inner.view.changes,
                ..ReservesView::waiting()
            };
            inner.known = None;
            inner.view.clone()
        };
        self.shared.wake.notify_all();
        (self.on_change)(&view);
    }

    /// The game saved its variables at `saved_at` (Unix seconds), which it does at `/reload`
    /// and logout: a reload that was waiting for the latest write has happened.
    pub fn game_saved(&self, saved_at: i64) {
        let mut inner = self.shared.inner();
        if saved_at < inner.written_at {
            return;
        }
        if let ReservesState::Reload { raids, .. } = &inner.view.state {
            inner.view.state = ReservesState::InGame {
                raids: raids.clone(),
            };
            let view = inner.view.clone();
            drop(inner);
            (self.on_change)(&view);
        }
    }

    /// Stops the timer. It doesn't wait for a request in flight, whose answer is dropped.
    pub fn stop(&self) {
        self.shared.control().stopped = true;
        self.shared.wake.notify_all();
    }

    /// Waits for the timer to end after `stop`.
    pub fn join(&self) {
        let thread = self.thread.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(thread) = thread {
            let _ = thread.join();
        }
    }
}

/// One raid as last written: enough to tell whether it changed and to name it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    id: String,
    name: String,
    /// The raid's bytes in the file; empty if it can't be written.
    bytes: Vec<u8>,
}

enum Write {
    First,
    Changed(Vec<String>),
    /// Nothing changed but a snapshot built after its raid's reserves lock (ADDON-SPEC 7.3).
    AfterLock,
}

/// A raid's reserves lock as its snapshot states it, and when that snapshot was built.
struct Lock {
    raid: String,
    at: i64,
    generated: i64,
}

impl Lock {
    /// `None` when the snapshot gives no usable lock: `reservesLockAt`, `startsAt` or
    /// `generated` missing or not whole seconds, or the lock later than the start.
    fn of(snapshot: &Value) -> Option<Lock> {
        let at = snapshot["reservesLockAt"].as_i64()?;
        if at > snapshot["startsAt"].as_i64()? {
            return None;
        }
        Some(Lock {
            raid: snapshot["raid"].as_str()?.to_string(),
            at,
            generated: snapshot["generated"].as_i64()?,
        })
    }
}

/// The raids written with a snapshot built at or after their lock, by raid id and the lock
/// time it was judged against.
type AfterLock = HashMap<String, i64>;

fn run<S, R, V, T, N, G>(
    shared: &Shared,
    engine: &Engine<S>,
    inputs: Inputs<R, V, T, N, G>,
    on_change: &dyn Fn(&ReservesView),
) where
    S: SecretStore,
    R: ReservesSource,
    V: Fn() -> RaidsView,
    T: Fn() -> Option<PathBuf>,
    N: Fn() -> i64,
    G: Fn() -> GameStatus,
{
    let Inputs {
        source,
        raids,
        target,
        now,
        game,
        timing,
    } = inputs;
    // What was last written, and where: a new game folder starts from its own file.
    let mut last: Option<(PathBuf, Vec<Entry>)> = None;
    let mut after_lock = AfterLock::new();
    let mut seen = 0;
    loop {
        let generation = {
            let control = shared.control();
            if control.stopped {
                return;
            }
            control.generation
        };
        if generation != seen {
            // A new key or site: what was written belongs to the old one.
            (last, seen) = (None, generation);
            after_lock.clear();
        }
        // The change is only kept if no restart came meanwhile.
        let publish = |change: &dyn Fn(&mut Inner)| {
            let mut inner = shared.inner();
            if shared.outdated(generation) {
                return;
            }
            let before = inner.view.clone();
            change(&mut inner);
            let after = inner.view.clone();
            drop(inner);
            if after != before {
                on_change(&after);
            }
        };
        clear_if_game_restarted(shared, &game, &publish);
        let wait = match engine.upload_target() {
            (_, Err(_)) => timing.slow,
            (_, Ok(None)) => timing.tick,
            (site, Ok(Some(key))) => {
                let list = raids();
                match (&list.state, target()) {
                    (RaidsState::Loading, _) => timing.pending,
                    (RaidsState::Fresh | RaidsState::Empty, Some(path)) => {
                        let fetched =
                            fetch_all(shared, generation, &source, site, &key, &list.raids, timing);
                        match fetched {
                            Err(wait) => wait,
                            Ok(data) => {
                                let mut inner = shared.inner();
                                if !shared.outdated(generation) {
                                    inner.known = Some(named_raids(&data));
                                }
                                drop(inner);
                                let entries = entries_of(&list.raids, &data);
                                if last.as_ref().is_some_and(|(was, _)| *was != path) {
                                    last = None;
                                    after_lock.clear();
                                }
                                let wanted = || !shared.outdated(generation);
                                let mut before = last.take().map(|(_, entries)| entries);
                                settle(
                                    &path,
                                    &data,
                                    entries,
                                    &mut before,
                                    &mut after_lock,
                                    now(),
                                    &game,
                                    &publish,
                                    &wanted,
                                );
                                last = before.map(|entries| (path, entries));
                                timing.tick
                            }
                        }
                    }
                    _ => timing.tick,
                }
            }
        };
        shared.sleep(generation, wait);
    }
}

/// Fetches every raid's snapshot and catch-up, one request at a time at least `spacing`
/// apart. On a failure, or a restart, gives the time to wait before the next pass.
fn fetch_all(
    shared: &Shared,
    generation: u64,
    source: &impl ReservesSource,
    site: Site,
    key: &HelperKey,
    raids: &[Raid],
    timing: Timing,
) -> Result<Vec<RaidData>, Duration> {
    let mut requests = 0;
    let mut get = |raid: &Raid, part| {
        if requests > 0 && !shared.sleep(generation, timing.spacing) {
            return Err(Duration::ZERO);
        }
        requests += 1;
        source
            .fetch(site, key, &raid.id, part)
            .map_err(|failure| timing.after_failure(&failure))
    };
    let mut data = Vec::with_capacity(raids.len());
    for raid in raids {
        let snapshot = get(raid, Part::Snapshot)?;
        let catchup = get(raid, Part::Catchup)?;
        data.push(RaidData {
            snapshot,
            catchup: Some(catchup),
        });
    }
    Ok(data)
}

/// Each snapshot's raid, environment, name and bosses; a snapshot missing any of them is
/// left out, so a line naming its raid is not read.
fn named_raids(data: &[RaidData]) -> Vec<NamedRaid> {
    data.iter()
        .filter_map(|d| {
            let s = &d.snapshot;
            let env = match s["env"].as_str()? {
                "production" => Env::Production,
                "staging" => Env::Staging,
                _ => return None,
            };
            let bosses = s["bosses"]
                .as_array()?
                .iter()
                .map(|b| {
                    Some((
                        b["id"].as_str()?.to_string(),
                        b["name"].as_str()?.to_string(),
                    ))
                })
                .collect::<Option<Vec<_>>>()?;
            Some(NamedRaid {
                raid: KnownRaid {
                    id: s["raid"].as_str()?.to_string(),
                    env,
                    bosses: bosses.iter().map(|(id, _)| id.clone()).collect(),
                },
                name: s["name"].as_str()?.to_string(),
                boss_names: bosses.into_iter().collect(),
            })
        })
        .collect()
}

fn entries_of(raids: &[Raid], data: &[RaidData]) -> Vec<Entry> {
    raids
        .iter()
        .zip(data)
        .map(|(raid, data)| Entry {
            id: raid.id.clone(),
            name: raid.name.clone(),
            bytes: inbox::render_inbox(&[data.without_times()], 0).unwrap_or_default(),
        })
        .collect()
}

impl RaidData {
    /// The raid as the site sent it but for the `generated` times it stamps on every answer,
    /// which say nothing about the reserves.
    fn without_times(&self) -> RaidData {
        let strip = |document: &Value| {
            let mut document = document.clone();
            if let Some(fields) = document.as_object_mut() {
                fields.remove("generated");
            }
            document
        };
        RaidData {
            snapshot: strip(&self.snapshot),
            catchup: self.catchup.as_ref().map(strip),
        }
    }
}

fn names(entries: &[Entry]) -> Vec<String> {
    entries.iter().map(|e| e.name.clone()).collect()
}

fn in_game(entries: &[Entry]) -> ReservesState {
    match entries.is_empty() {
        true => ReservesState::Waiting,
        false => ReservesState::InGame {
            raids: names(entries),
        },
    }
}

/// Applies a change to the shared state, if no restart came meanwhile, and tells the window.
type Publish<'a> = dyn Fn(&dyn Fn(&mut Inner)) + 'a;

/// Compares the fetched `data` with what was last written (or, after a start, with the file
/// on disk) and writes it only if it really changed, publishing what the window should show.
#[allow(clippy::too_many_arguments)]
fn settle(
    path: &Path,
    data: &[RaidData],
    entries: Vec<Entry>,
    last: &mut Option<Vec<Entry>>,
    after_lock: &mut AfterLock,
    now: i64,
    game: &dyn Fn() -> GameStatus,
    publish: &Publish<'_>,
    wanted: &dyn Fn() -> bool,
) {
    let first_look = last.is_none();
    let locks: Vec<Lock> = data.iter().filter_map(|d| Lock::of(&d.snapshot)).collect();
    if first_look {
        // After a start the file on disk says which raids already hold their post-lock snapshot.
        let on_disk = inbox::generated_on_disk(path);
        for lock in &locks {
            if on_disk.get(&lock.raid).is_some_and(|g| *g >= lock.at) {
                after_lock.insert(lock.raid.clone(), lock.at);
            }
        }
    }
    let due = locks
        .iter()
        .any(|l| l.generated >= l.at && after_lock.get(&l.raid) != Some(&l.at));
    let action = match last.as_ref() {
        Some(old) if *old == entries => None,
        Some(old) => Some(Write::Changed(changed_names(old, &entries))),
        None => match inbox::compare_on_disk(path, data) {
            OnDisk::Same => None,
            OnDisk::Missing => Some(Write::First),
            OnDisk::Different => Some(Write::Changed(names(&entries))),
        },
    };
    let action = action.or(due.then_some(Write::AfterLock));
    let Some(action) = action else {
        // Nothing to write. After a start, the file on disk is already right.
        *last = Some(entries.clone());
        publish(&|inner| {
            inner.view.problem = None;
            if first_look {
                inner.view.state = in_game(&entries);
            }
        });
        return;
    };
    match inbox::write_inbox_while(path, data, now, wanted) {
        Err(InboxError::Cancelled) => {}
        Err(error) => publish(&|inner| inner.view.problem = Some(error.to_string())),
        Ok(()) => {
            *last = Some(entries.clone());
            for lock in locks.iter().filter(|l| l.generated >= l.at) {
                after_lock.insert(lock.raid.clone(), lock.at);
            }
            // Only a game known to be closed, or one that started after this write and so
            // loaded the file, spares the officer a `/reload`.
            let closed = matches!(action, Write::Changed(_))
                && match game() {
                    GameStatus::NotRunning => true,
                    GameStatus::Running { started } => started > now,
                    GameStatus::Unknown => false,
                };
            publish(&|inner| {
                inner.written_at = now;
                inner.view.problem = None;
                if entries.is_empty() {
                    // Nothing to load, so nothing to prompt for.
                    inner.view.state = ReservesState::Waiting;
                    return;
                }
                if matches!(action, Write::AfterLock) {
                    // Asks nothing, and leaves a reload already asked for as it is.
                    if first_look && !matches!(inner.view.state, ReservesState::Reload { .. }) {
                        inner.view.state = in_game(&entries);
                    }
                    return;
                }
                inner.view.changes += 1;
                match &action {
                    Write::First => {
                        inner.view.first = true;
                        inner.view.state = in_game(&entries);
                    }
                    Write::AfterLock => {}
                    Write::Changed(changed) => {
                        inner.view.first = false;
                        inner.view.state = match closed {
                            // The game reads the file when it starts.
                            true => in_game(&entries),
                            false => ReservesState::Reload {
                                raids: names(&entries),
                                changed: changed.clone(),
                            },
                        };
                    }
                }
            });
        }
    }
}

/// While a reload is asked for, looks for a game that started after the write: it loaded the
/// latest file, so the prompt is cleared. Anything else, an unknown answer included, keeps it.
fn clear_if_game_restarted(shared: &Shared, game: &dyn Fn() -> GameStatus, publish: &Publish<'_>) {
    let written_at = {
        let inner = shared.inner();
        match inner.view.state {
            ReservesState::Reload { .. } => inner.written_at,
            _ => return,
        }
    };
    // Strictly later: the same second can't be told from a game that was already running.
    if matches!(game(), GameStatus::Running { started } if started > written_at) {
        publish(&|inner| {
            if inner.written_at != written_at {
                return;
            }
            if let ReservesState::Reload { raids, .. } = &inner.view.state {
                inner.view.state = ReservesState::InGame {
                    raids: raids.clone(),
                };
            }
        });
    }
}

/// The raids that are new or different, then those that were dropped; every raid if only
/// the order changed.
fn changed_names(old: &[Entry], new: &[Entry]) -> Vec<String> {
    let differs = |e: &&Entry| !old.contains(e);
    let gone = old.iter().filter(|o| !new.iter().any(|e| e.id == o.id));
    let changed: Vec<String> = new
        .iter()
        .filter(differs)
        .chain(gone)
        .map(|e| e.name.clone())
        .collect();
    match changed.is_empty() {
        true => names(new),
        false => changed,
    }
}

#[cfg(test)]
mod tests;
