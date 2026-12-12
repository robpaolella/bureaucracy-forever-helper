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
//! The first file written (none there) is "in the game". A later write asks for `/reload`
//! only for what the game can't learn otherwise (ADDON-SPEC 7.3), judged against the inbox
//! last written or, after a start, the file on disk: a hand award, a void this helper didn't
//! send, a raid newly on the list, or a change outside the award-derived fields after the
//! raid's reserves lock (or to a raid whose lock isn't known). It asks only if the game was
//! running at the write or can't be told: a game that is closed reads the file when it
//! starts. Each reason stays, whatever later writes bring, until the game saves its
//! variables after the write that carried it, which it does at `/reload`, or a game process
//! is seen that started after that write.
//!
//! Once a raid's `reservesLockAt` has passed, the first snapshot built at or after it is
//! written even if nothing else changed, once per raid and lock time. For that raid, that
//! write's changes outside the award-derived fields ask nothing.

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
    /// The inbox changed and the game hasn't read it yet: `changed` are the raids that did,
    /// and `reasons` what changed, in the order the changes arrived.
    Reload {
        raids: Vec<String>,
        changed: Vec<String>,
        reasons: Vec<Reason>,
    },
}

/// A kind of change the game can't learn without a `/reload` (ADDON-SPEC 7.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ChangeKind {
    /// Awards made by hand on the site.
    HandAward,
    /// Awards voided by anyone but this helper.
    Void,
    /// Reserves, the roster or the raid's details, after the raid's reserves lock.
    AfterLock,
    /// The same, for a raid whose lock isn't known.
    Reserves,
    /// The raid is newly on the list.
    NewRaid,
}

/// One raid's change waiting for a `/reload`. `count` is how many awards, for hand awards
/// and voids; 1 otherwise.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Reason {
    pub raid: String,
    pub kind: ChangeKind,
    pub count: u32,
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

/// A reason to ask, the raid it is for, and when the write that carried it was made.
struct Pending {
    id: String,
    reason: Reason,
    written_at: i64,
}

struct Inner {
    view: ReservesView,
    /// The reasons the game hasn't loaded yet, oldest first.
    pending: Vec<Pending>,
    /// The raids and bosses of the last snapshots fetched, for the chat log follower.
    known: Option<Vec<NamedRaid>>,
}

impl Inner {
    /// Drops the reasons whose write the game has loaded, as `loaded` tells by its time.
    fn game_loaded(&mut self, loaded: impl Fn(i64) -> bool) {
        if let ReservesState::Reload { raids, .. } = &self.view.state {
            let raids = raids.clone();
            self.pending.retain(|p| !loaded(p.written_at));
            self.view.state = pending_state(raids, &self.pending);
        }
    }
}

/// A reload prompt for what is pending, or in the game if nothing is.
fn pending_state(raids: Vec<String>, pending: &[Pending]) -> ReservesState {
    if pending.is_empty() {
        return ReservesState::InGame { raids };
    }
    let mut changed: Vec<String> = Vec::new();
    for p in pending {
        if !changed.contains(&p.reason.raid) {
            changed.push(p.reason.raid.clone());
        }
    }
    ReservesState::Reload {
        raids,
        changed,
        reasons: pending.iter().map(|p| p.reason.clone()).collect(),
    }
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
pub struct Inputs<R, V, T, N, G, H> {
    pub source: R,
    /// The upcoming raids list.
    pub raids: V,
    /// The inbox file, once a game folder is known.
    pub target: T,
    /// The time now, Unix seconds.
    pub now: N,
    /// Whether the game is running, and since when.
    pub game: G,
    /// Whether this helper voided the award with this key since it started.
    pub voided_here: H,
    pub timing: Timing,
}

impl Reserves {
    /// Starts the timer with the key and site from `engine`. `on_change` hears every change
    /// of the view.
    pub fn start<S, R, V, T, N, G, H>(
        engine: Engine<S>,
        inputs: Inputs<R, V, T, N, G, H>,
        on_change: impl Fn(&ReservesView) + Send + Sync + 'static,
    ) -> Reserves
    where
        S: SecretStore + Send + Sync + 'static,
        R: ReservesSource + Send + 'static,
        V: Fn() -> RaidsView + Send + 'static,
        T: Fn() -> Option<PathBuf> + Send + 'static,
        N: Fn() -> i64 + Send + 'static,
        G: Fn() -> GameStatus + Send + 'static,
        H: Fn(&str) -> bool + Send + 'static,
    {
        let shared = Arc::new(Shared {
            control: Mutex::default(),
            wake: Condvar::new(),
            inner: Mutex::new(Inner {
                view: ReservesView::waiting(),
                pending: Vec::new(),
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
            inner.pending.clear();
            inner.known = None;
            inner.view.clone()
        };
        self.shared.wake.notify_all();
        (self.on_change)(&view);
    }

    /// The game saved its variables at `saved_at` (Unix seconds), which it does at `/reload`
    /// and logout: the reasons written up to then are in the game.
    pub fn game_saved(&self, saved_at: i64) {
        let mut inner = self.shared.inner();
        let before = inner.view.clone();
        inner.game_loaded(|written_at| written_at <= saved_at);
        if inner.view != before {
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

/// One raid as last written: enough to tell whether it changed, how, and to name it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Entry {
    id: String,
    name: String,
    /// The raid's bytes in the file; empty if it can't be written.
    bytes: Vec<u8>,
    facts: Facts,
}

/// What the reload rule (ADDON-SPEC 7.3) reads of one raid.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Facts {
    /// The raid without its award-derived fields, `addon` and `generated` times, as bytes.
    rest: Vec<u8>,
    /// The catch-up's awards by key.
    awards: HashMap<String, Award>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Award {
    manual: bool,
    voided: bool,
}

impl Facts {
    fn of(data: &RaidData) -> Facts {
        let without = |document: &Value, fields: &[&str]| {
            let mut document = document.clone();
            if let Some(object) = document.as_object_mut() {
                for field in fields {
                    object.remove(*field);
                }
            }
            document
        };
        let rest = RaidData {
            snapshot: without(&data.snapshot, &["awards", "addon", "generated"]),
            catchup: (data.catchup.as_ref()).map(|c| without(c, &["awards", "voids", "generated"])),
        };
        let awards = (data.catchup.as_ref())
            .and_then(|c| c["awards"].as_array())
            .into_iter()
            .flatten()
            .filter_map(|a| {
                let award = Award {
                    manual: a["state"] == "manual",
                    voided: a["voided"] == true,
                };
                Some((a["key"].as_str()?.to_string(), award))
            })
            .collect();
        Facts {
            // Rendered, so an empty list and an empty map, which the file doesn't tell
            // apart, compare the same.
            rest: inbox::render_inbox(&[rest], 0).unwrap_or_default(),
            awards,
        }
    }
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

fn run<S, R, V, T, N, G, H>(
    shared: &Shared,
    engine: &Engine<S>,
    inputs: Inputs<R, V, T, N, G, H>,
    on_change: &dyn Fn(&ReservesView),
) where
    S: SecretStore,
    R: ReservesSource,
    V: Fn() -> RaidsView,
    T: Fn() -> Option<PathBuf>,
    N: Fn() -> i64,
    G: Fn() -> GameStatus,
    H: Fn(&str) -> bool,
{
    let Inputs {
        source,
        raids,
        target,
        now,
        game,
        voided_here,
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
                                    &voided_here,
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
            facts: Facts::of(data),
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
    voided_here: &dyn Fn(&str) -> bool,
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
    // The raids this write is the write after the lock for.
    let due: Vec<&str> = locks
        .iter()
        .filter(|l| l.generated >= l.at && after_lock.get(&l.raid) != Some(&l.at))
        .map(|l| l.raid.as_str())
        .collect();
    let (changed, first) = match last.as_ref() {
        Some(old) => (*old != entries, false),
        None => match inbox::compare_on_disk(path, data) {
            OnDisk::Same => (false, false),
            OnDisk::Missing => (true, true),
            OnDisk::Different => (true, false),
        },
    };
    if !changed && due.is_empty() {
        // Nothing to write. After a start, the file on disk is already right.
        *last = Some(entries.clone());
        publish(&|inner| {
            inner.view.problem = None;
            if first_look {
                inner.pending.clear();
                inner.view.state = in_game(&entries);
            }
        });
        return;
    }
    // Judged before the write, which replaces the file on disk an earlier run left.
    let reasons = match last.as_ref() {
        _ if first => Vec::new(),
        Some(old) => {
            let old = old
                .iter()
                .map(|e| (e.id.clone(), e.facts.clone()))
                .collect();
            reasons_to_ask(&entries, data, &old, &due, voided_here)
        }
        None => {
            let old = (inbox::raids_on_disk(path).unwrap_or_default().iter())
                .filter_map(|d| Some((d.snapshot["raid"].as_str()?.to_string(), Facts::of(d))))
                .collect();
            reasons_to_ask(&entries, data, &old, &due, voided_here)
        }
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
            let closed = match game() {
                GameStatus::NotRunning => true,
                GameStatus::Running { started } => started > now,
                GameStatus::Unknown => false,
            };
            publish(&|inner| {
                inner.view.problem = None;
                if first_look || closed || entries.is_empty() {
                    inner.pending.clear();
                }
                if entries.is_empty() {
                    // Nothing to load, so nothing to prompt for.
                    inner.view.state = ReservesState::Waiting;
                    return;
                }
                if first {
                    inner.view.changes += 1;
                    inner.view.first = true;
                    inner.view.state = in_game(&entries);
                    return;
                }
                // A raid that left the list asks nothing, and one that stays keeps its name.
                inner
                    .pending
                    .retain(|p| entries.iter().any(|e| e.id == p.id));
                for p in &mut inner.pending {
                    if let Some(entry) = entries.iter().find(|e| e.id == p.id) {
                        p.reason.raid = entry.name.clone();
                    }
                }
                if !closed && !reasons.is_empty() {
                    add_reasons(&mut inner.pending, &reasons, now);
                    inner.view.changes += 1;
                    inner.view.first = false;
                }
                inner.view.state = pending_state(names(&entries), &inner.pending);
            });
        }
    }
}

/// What in `entries` (fetched as `data`) the game can't learn without a `/reload`, compared
/// with `old` (by raid id), each with its raid id, in list order (ADDON-SPEC 7.3). `due` are
/// the raids this write is the write after the lock for.
fn reasons_to_ask(
    entries: &[Entry],
    data: &[RaidData],
    old: &HashMap<String, Facts>,
    due: &[&str],
    voided_here: &dyn Fn(&str) -> bool,
) -> Vec<(String, Reason)> {
    let mut found = Vec::new();
    for (entry, data) in entries.iter().zip(data) {
        let mut add = |kind, count: usize| {
            if count > 0 {
                let reason = Reason {
                    raid: entry.name.clone(),
                    kind,
                    count: u32::try_from(count).unwrap_or(u32::MAX),
                };
                found.push((entry.id.clone(), reason));
            }
        };
        let Some(was) = old.get(&entry.id) else {
            add(ChangeKind::NewRaid, 1);
            continue;
        };
        let new = &entry.facts;
        let hand = (new.awards.iter())
            .filter(|(key, a)| a.manual && !a.voided && !was.awards.contains_key(*key))
            .count();
        let voids = (new.awards.iter())
            .filter(|(key, a)| {
                a.voided && !was.awards.get(*key).is_some_and(|w| w.voided) && !voided_here(key)
            })
            .count();
        add(ChangeKind::HandAward, hand);
        add(ChangeKind::Void, voids);
        if new.rest != was.rest && !due.contains(&entry.id.as_str()) {
            match Lock::of(&data.snapshot) {
                // The helper can't tell whether the lock has passed, so it asks.
                None => add(ChangeKind::Reserves, 1),
                Some(lock) if lock.generated >= lock.at => add(ChangeKind::AfterLock, 1),
                Some(_) => {}
            }
        }
    }
    found
}

/// Adds `reasons`, written at `now`, to those pending. One already pending for the same raid
/// and kind keeps its place, adds the count and waits for this write.
fn add_reasons(pending: &mut Vec<Pending>, reasons: &[(String, Reason)], now: i64) {
    for (id, reason) in reasons {
        let same = |p: &&mut Pending| p.id == *id && p.reason.kind == reason.kind;
        match pending.iter_mut().find(same) {
            Some(p) => {
                if matches!(reason.kind, ChangeKind::HandAward | ChangeKind::Void) {
                    p.reason.count = p.reason.count.saturating_add(reason.count);
                }
                p.written_at = now;
            }
            None => pending.push(Pending {
                id: id.clone(),
                reason: reason.clone(),
                written_at: now,
            }),
        }
    }
}

/// While a reload is asked for, looks for a game that started after the writes: it loaded
/// the latest file, so their reasons are cleared. Anything else, an unknown answer included,
/// keeps them.
fn clear_if_game_restarted(shared: &Shared, game: &dyn Fn() -> GameStatus, publish: &Publish<'_>) {
    if !matches!(shared.inner().view.state, ReservesState::Reload { .. }) {
        return;
    }
    // Strictly later: the same second can't be told from a game that was already running.
    if let GameStatus::Running { started } = game() {
        publish(&|inner| inner.game_loaded(|written_at| written_at < started));
    }
}

#[cfg(test)]
mod tests;
