mod registry;
mod scope;
mod spawn;

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{OnceLock, RwLock};

use log::{info, warn};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::tools::join_err;

pub use registry::finish_ended_sessions;
pub(crate) use registry::{forget_prefix_program, prefix_programs, record_prefix_program};
use registry::{
    mark_running_session_termination_requested, republish_running_sessions,
    running_sessions_to_snapshots, running_sessions_version, synchronize_running_sessions,
    synchronize_running_sessions_seq, with_running_registry,
};
use scope::{
    ProcessKind, kill_scope_forcibly, leyen_processes, resolve_cgroup_dir, scope_alive,
    session_game_pids, session_is_live, shares_prefix, signal_pids, wait_until,
};
pub(crate) use scope::{
    active_units, in_scope, pidfd_open, pidfd_signal, read_cgroup_populated, stop_scope_verified,
    systemctl, systemctl_show_property, systemd_user_available, unit_is_active,
};
pub(crate) use spawn::for_each_output_line;
pub use spawn::launch_game_headless;

#[cfg(test)]
use registry::{
    claim_session_finalize, current_epoch_seconds, mark_session_finalized, session_finalize_done,
};
#[cfg(test)]
use scope::{
    PidUniverse, ProcInfo, Process, active_from_exit_code, cgroup_within, process_kind,
    read_bounded_utf8, signal_pid_in_cgroups,
};
#[cfg(test)]
use spawn::MAX_OUTPUT_LINE;

#[derive(Debug, Clone)]
pub struct LaunchReport {
    pub notices: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
struct RunningGamesRegistry {
    sessions: Vec<RunningGameSession>,
    /// Programs run in a prefix outside the library, which keep it in use.
    #[serde(default)]
    programs: Vec<PrefixProgram>,
}

/// A program run in a prefix, by the scope it runs in.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PrefixProgram {
    pub unit: String,
    pub prefix: String,
    /// What it was started as; empty in a record from before it was kept.
    #[serde(default)]
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq, Eq)]
struct RunningGameSession {
    game_id: String,
    /// PID of the `systemd-run --scope` leader. Informational (display only); the
    /// authoritative process set is the scope's cgroup, never this single PID.
    pid: u32,
    /// Transient systemd user scope that holds the entire game process tree
    /// (e.g. `leyen-ly-1234-1700000000.scope`). This is the identity and the kill
    /// handle: cgroup membership is inherited across `setsid`, PID namespaces and
    /// pressure-vessel reparenting, so it cannot be escaped like a process group.
    unit: String,
    /// Absolute path to the scope's cgroup directory, resolved once from the
    /// unit's `ControlGroup` property and cached. `cgroup.events`/`cgroup.procs`/
    /// `cgroup.kill` are read from here. Stable for the unit's lifetime (unit
    /// names are unique per launch), so persisting it avoids re-querying systemd
    /// on every monitor tick.
    #[serde(default)]
    cgroup_dir: Option<String>,
    /// Live PID count from the last cgroup read. Display only; excluded from the
    /// state version hash so per-tick flutter does not rebuild the library view.
    #[serde(default)]
    tracked_pid_count: usize,
    started_at_epoch_seconds: u64,
    match_prefix_path: Option<String>,
    /// The `GAMEID` this launch was started with. Every Windows program the game
    /// starts inherits it, which is how its programs are told apart from those of
    /// another game on the same prefix.
    #[serde(default)]
    match_game_id: Option<String>,
    /// Whether a Windows program of the game's has been seen. Until then the
    /// session is its launcher, which may take minutes to set the prefix up.
    #[serde(default)]
    game_seen: bool,
    /// The Proton the launch was started with, as selected.
    #[serde(default)]
    proton: String,
    termination_requested: bool,
}

#[derive(Debug, Clone)]
pub struct RunningGameSnapshot {
    pub game_id: String,
    pub pid: u32,
    pub tracked_pid_count: usize,
    pub elapsed_seconds: u64,
    pub started_at_epoch_seconds: u64,
}

#[derive(Error, Debug)]
pub enum LaunchError {
    #[error("Failed to prepare runtime lock directory: {0}")]
    LockDirectoryError(#[from] std::io::Error),
    #[error("Failed to lock runtime state '{path}': {source}")]
    LockAcquireError {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Failed to serialize running games state: {0}")]
    SerializationError(String),
    #[error("Failed to write running games state '{path}': {source}")]
    WriteError {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("Failed to read running games state '{path}': {source}")]
    ReadError {
        path: PathBuf,
        source: std::io::Error,
    },
    /// Shown to the user as it is: the daemon sends it over the bus and the
    /// window puts it in a toast, so nothing prefixes it further.
    #[error("{0}")]
    Other(String),
}

static RUNNING_SESSIONS_CACHE: OnceLock<RwLock<Vec<RunningGameSnapshot>>> = OnceLock::new();
static RUNNING_SESSIONS_VERSION_CACHE: AtomicU64 = AtomicU64::new(0);
/// Sequence of registry states, taken under the registry lock by each
/// synchronize pass; `publish_sessions_seq` drops a publish older than the
/// last applied so two overlapping passes cannot publish out of order.
static SYNC_SEQ: AtomicU64 = AtomicU64::new(0);
static PUBLISHED_SEQ: AtomicU64 = AtomicU64::new(0);
/// Lock-free mirror of "is any game running", kept in sync with the snapshot
/// cache by the monitor.
static ANY_GAME_RUNNING: AtomicBool = AtomicBool::new(false);

static MONITOR_WAKE: OnceLock<tokio::sync::Notify> = OnceLock::new();

fn monitor_wake() -> &'static tokio::sync::Notify {
    MONITOR_WAKE.get_or_init(tokio::sync::Notify::new)
}

/// Notified (on the tokio runtime) whenever running-session state is
/// republished. The daemon installs an emitter here to drive `SessionsChanged`;
/// the listener receives the fresh snapshot set so it can be sent over D-Bus
/// without re-reading.
static SESSIONS_LISTENER: OnceLock<Box<dyn Fn(Vec<RunningGameSnapshot>) + Send + Sync>> =
    OnceLock::new();

/// Installs the publish listener. No-op if called more than once.
pub fn set_sessions_listener(listener: impl Fn(Vec<RunningGameSnapshot>) + Send + Sync + 'static) {
    let _ = SESSIONS_LISTENER.set(Box::new(listener));
}

/// Monotonic start instants for sessions launched by this process, keyed by
/// `(game_id, started_at_epoch_seconds)`. Playtime finalization prefers these
/// over wall-clock arithmetic, which an NTP step or manual clock change would
/// corrupt. Sessions adopted from a previous daemon life are absent here and
/// fall back to the epoch difference.
static SESSION_START_INSTANTS: OnceLock<
    std::sync::Mutex<HashMap<(String, u64), std::time::Instant>>,
> = OnceLock::new();

fn session_start_instants() -> &'static std::sync::Mutex<HashMap<(String, u64), std::time::Instant>>
{
    SESSION_START_INSTANTS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// Game ids with a launch accepted but not yet registered in the running
/// registry. `try_register_running_session` only dedupes already-registered
/// sessions, and setting up the sandbox takes long enough that without a claim a
/// second launch of the same game in that window would pass every guard and
/// spawn a second process tree against the same prefix. In-process only by design:
/// every launch funnels through the daemon, and a claim must die with the
/// process rather than persist past a crash and block the game forever.
static PENDING_LAUNCHES: OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    OnceLock::new();

fn pending_launches() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    PENDING_LAUNCHES.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

/// Exclusive claim on launching a game id, released on drop — any exit path,
/// including a panic unwinding the deferred launch task.
struct LaunchClaim {
    game_id: String,
}

impl LaunchClaim {
    fn try_claim(game_id: &str) -> Option<Self> {
        let mut pending = pending_launches().lock().unwrap_or_else(|e| e.into_inner());
        pending.insert(game_id.to_string()).then(|| LaunchClaim {
            game_id: game_id.to_string(),
        })
    }
}

impl Drop for LaunchClaim {
    fn drop(&mut self) {
        pending_launches()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.game_id);
    }
}

/// Detached output-capture task handles per session, keyed like
/// [`SESSION_START_INSTANTS`]: a relaunch can start while the last session of the
/// same game is still being finalized, and must keep its own readers. A game's
/// descendants can inherit the stdout/stderr pipe fds and keep them open
/// indefinitely (the prefix's wineserver, or a launcher waiting for the other
/// games on its prefix), so the reader tasks
/// would never see EOF; they are aborted shortly after the session finalizes.
type OutputCaptureTasks = HashMap<(String, u64), Vec<tokio::task::JoinHandle<()>>>;

static OUTPUT_CAPTURE_TASKS: OnceLock<std::sync::Mutex<OutputCaptureTasks>> = OnceLock::new();

fn output_capture_tasks() -> &'static std::sync::Mutex<OutputCaptureTasks> {
    OUTPUT_CAPTURE_TASKS.get_or_init(|| std::sync::Mutex::new(HashMap::new()))
}

/// [`publish_sessions`] for a set read at registry sequence `seq`: skipped if a
/// newer set was already published (a slow monitor pass finishing after the
/// launch fast-path would otherwise briefly publish "nothing running").
fn publish_sessions_seq(sessions: &[RunningGameSession], seq: u64) {
    if PUBLISHED_SEQ.fetch_max(seq, Ordering::SeqCst) >= seq {
        return;
    }
    publish_sessions(sessions);
}

/// Single path that makes a new session set visible: refreshes the snapshot
/// cache, the `any running` mirror and the version atomic, then notifies the
/// listener. Called by the monitor and by the launch/stop/exit fast paths.
fn publish_sessions(sessions: &[RunningGameSession]) {
    let snapshots = running_sessions_to_snapshots(sessions);
    let version = running_sessions_version(sessions);
    let any_running = !snapshots.is_empty();

    if let Ok(mut cache) = get_running_sessions_cache().write() {
        *cache = snapshots.clone();
    }
    ANY_GAME_RUNNING.store(any_running, Ordering::Relaxed);
    // Release pairs with the Acquire load in running_games_version so a reader
    // seeing the new version also sees the new snapshot.
    RUNNING_SESSIONS_VERSION_CACHE.store(version, Ordering::Release);
    if any_running {
        monitor_wake().notify_one();
    }

    if let Some(listener) = SESSIONS_LISTENER.get() {
        listener(snapshots);
    }
}

fn get_running_sessions_cache() -> &'static RwLock<Vec<RunningGameSnapshot>> {
    RUNNING_SESSIONS_CACHE.get_or_init(|| RwLock::new(Vec::new()))
}

async fn run_sessions_monitor_loop<SyncFut, SyncFn, ReleaseFut, ReleaseFn>(
    wake: &tokio::sync::Notify,
    mut sync: SyncFn,
    mut release_idle: ReleaseFn,
) where
    SyncFn: FnMut() -> SyncFut,
    SyncFut: std::future::Future<Output = Result<(Vec<RunningGameSession>, u64), LaunchError>>,
    ReleaseFn: FnMut() -> ReleaseFut,
    ReleaseFut: std::future::Future<Output = ()>,
{
    let mut consecutive_errors: u32 = 0;
    let mut ticks: u32 = 0;
    let mut had_sessions = true;
    loop {
        let notified = wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if ticks.is_multiple_of(15) {
            release_idle().await;
        }
        ticks = ticks.wrapping_add(1);
        let active = match sync().await {
            Ok((sessions, seq)) => {
                let is_empty = sessions.is_empty();
                publish_sessions_seq(&sessions, seq);
                consecutive_errors = 0;
                !is_empty
            }
            Err(e) => {
                consecutive_errors = consecutive_errors.saturating_add(1);
                warn!("Session monitor sync failed (attempt {consecutive_errors}): {e}");
                if consecutive_errors == 3 {
                    publish_sessions(&[]);
                }
                true
            }
        };
        if !active && consecutive_errors == 0 {
            if had_sessions {
                release_idle().await;
                had_sessions = false;
            }
            ticks = 0;
            notified.await;
            continue;
        }
        had_sessions = true;
        let base_delay = 2;
        let max_backoff = 30;
        let delay = (base_delay * (1u64 << consecutive_errors.min(4))).min(max_backoff);
        tokio::select! {
            _ = tokio::time::sleep(std::time::Duration::from_secs(delay)) => {}
            _ = notified => {}
        }
    }
}

pub fn start_running_sessions_monitor() {
    tokio::spawn(async move {
        run_sessions_monitor_loop(
            monitor_wake(),
            synchronize_running_sessions_seq,
            crate::sandbox::release_idle_namespaces,
        )
        .await;
    });
}

/// Reconciles the persisted registry against live systemd scopes at startup.
///
/// A scope outlives the Leyen process that created it, so a game can still be
/// running after a crash — those sessions are kept and re-adopted by the monitor.
/// Sessions whose scope is gone are leftovers from a crashed run; their true
/// playtime is unknowable (the scope and its timestamps are collected), so they
/// are dropped WITHOUT recording playtime rather than finalized with an inflated
/// `now - started_at` elapsed. Run once before the monitor starts.
pub async fn reconcile_stale_sessions_on_startup() {
    let outcome = tokio::task::spawn_blocking(|| {
        with_running_registry(|registry| {
            let before = registry.sessions.len();
            let mut kept = Vec::new();
            let mut dropped: Vec<String> = Vec::new();
            let mut sessions = std::mem::take(&mut registry.sessions);
            let universe = leyen_processes(&mut sessions);
            let shared: Vec<bool> = sessions
                .iter()
                .map(|session| shares_prefix(session, &sessions))
                .collect();
            for (mut session, shared) in sessions.into_iter().zip(shared) {
                if session_is_live(&mut session, &universe, shared).unwrap_or(true) {
                    kept.push(session);
                } else {
                    dropped.push(session.game_id.clone());
                }
            }
            let dirty = kept.len() != before;
            registry.sessions = kept.clone();
            ((dropped, kept), dirty)
        })
    })
    .await;

    match outcome {
        Ok(Ok((dropped, kept))) => {
            for game_id in dropped {
                warn!(
                    target: &format!("game:{game_id}"),
                    "Dropping stale running session with no live scope (playtime not recorded)"
                );
            }
            // Publish the crash-recovered state right away so clients see the
            // re-adopted sessions before the monitor's first tick.
            publish_sessions(&kept);
        }
        Ok(Err(e)) => warn!("Startup session reconciliation failed: {e}"),
        Err(e) => warn!("Startup session reconciliation task failed: {e}"),
    }
}

async fn find_running_session(game_id: &str) -> Result<Option<RunningGameSession>, LaunchError> {
    Ok(synchronize_running_sessions()
        .await?
        .into_iter()
        .find(|session| session.game_id == game_id))
}

pub fn is_game_running(game_id: &str) -> bool {
    get_running_sessions_cache()
        .read()
        .map(|c| c.iter().any(|s| s.game_id == game_id))
        .unwrap_or(false)
}

pub fn is_any_game_running() -> bool {
    ANY_GAME_RUNNING.load(Ordering::Relaxed)
}

pub async fn running_games_version() -> u64 {
    RUNNING_SESSIONS_VERSION_CACHE.load(Ordering::Acquire)
}

pub async fn read_running_games_snapshot() -> Result<Vec<RunningGameSnapshot>, LaunchError> {
    let sessions = tokio::task::spawn_blocking(|| {
        with_running_registry(|registry| (registry.sessions.clone(), false))
    })
    .await
    .map_err(|e| LaunchError::Other(join_err(e)))
    .and_then(|r| r)?;

    Ok(running_sessions_to_snapshots(&sessions))
}

pub async fn running_games_snapshot() -> Vec<RunningGameSnapshot> {
    get_running_sessions_cache()
        .read()
        .map(|guard| guard.clone())
        .unwrap_or_default()
}

pub async fn stop_game(game_id: &str) -> Result<bool, LaunchError> {
    let Some(session) = find_running_session(game_id).await? else {
        return Ok(false);
    };

    let game_id_clone = game_id.to_string();

    let result = tokio::task::spawn_blocking(move || {
        let target = session;
        let unit = target.unit.clone();

        let log_target = format!("game:{game_id_clone}");
        let mut all = with_running_registry(|registry| (registry.sessions.clone(), false))?;
        let _ = mark_running_session_termination_requested(&game_id_clone);
        let universe = leyen_processes(&mut all);
        let own_cgroup = resolve_cgroup_dir(&mut target.clone());

        // The prefix's wineserver, and Wine's own programs with it, live in the
        // scope of the launch that started them, and every game on the prefix
        // talks to them. While another game runs there, only this game's own
        // programs go; its launcher ends by itself once the others have.
        let serves_prefix = universe.values().any(|process| {
            process.info.kind == ProcessKind::Server && own_cgroup.as_ref() == Some(&process.cgroup)
        });
        if serves_prefix && shares_prefix(&target, &all) {
            let game = session_game_pids(&target, &universe);
            signal_pids(&game, &all, libc::SIGTERM);
            info!(
                target: &log_target,
                "Sent SIGTERM to {} program(s) of {}, whose scope serves the prefix",
                game.len(), unit
            );
            let mut remaining = || session_game_pids(&target, &leyen_processes(&mut all));
            if !wait_until(15, || remaining().is_empty()) {
                signal_pids(&remaining(), &all, libc::SIGKILL);
                info!(target: &log_target, "Escalated to SIGKILL for the programs of {}", unit);
            }
            // A game still starting shows up later; the monitor stops it then.
            return Ok(true);
        }

        // Wine ends a program on SIGTERM without letting it save; what the
        // signal buys is the wineserver writing the registry out.
        let signaled = systemctl(&["kill", "--signal=SIGTERM", &unit]);
        info!(target: &log_target, "Sent SIGTERM to {}", unit);
        let mut probe = target.clone();
        if !wait_until(15, || scope_alive(&mut probe) == Some(false)) {
            let forced = kill_scope_forcibly(&target);
            info!(target: &log_target, "Escalated to SIGKILL for {}", unit);
            if !signaled && !forced {
                return Err(LaunchError::Other(format!(
                    "Failed to signal any process of {unit}"
                )));
            }
            if !wait_until(25, || scope_alive(&mut probe) == Some(false)) {
                warn!(
                    target: &log_target,
                    "Processes of {} still alive after stop (likely uninterruptible); \
                     will clear once the kernel reaps them",
                    unit
                );
            }
        }

        // Returns "we acted on a live session"; the actual post-stop liveness is
        // reflected truthfully by the republish below, not this flag.
        Ok(true)
    })
    .await
    .map_err(|e| LaunchError::Other(join_err(e)))
    .and_then(|r| r);

    // Reflect the stopped state immediately instead of waiting for the monitor.
    republish_running_sessions().await;

    result
}

/// What already runs on the prefix a game is about to start on.
#[derive(Debug, PartialEq, Eq)]
enum PrefixOccupant {
    Nobody,
    /// A game with the same Proton, whose wineserver the new one joins.
    SameProton,
    /// A game with another Proton, whose wineserver the new one cannot talk to.
    OtherProton,
}

async fn prefix_occupant(prefix: &str, proton: &str) -> PrefixOccupant {
    let prefix = prefix.to_string();
    let proton = proton.to_string();
    tokio::task::spawn_blocking(move || {
        with_running_registry(|registry| (occupant(&registry.sessions, &prefix, &proton), false))
    })
    .await
    .map_err(|e| LaunchError::Other(join_err(e)))
    .and_then(|r| r)
    .unwrap_or_else(|e| {
        warn!("Could not read the running games registry: {e}");
        PrefixOccupant::Nobody
    })
}

/// Waits for, and holds, the claim on the prefix at `path`. A launch holds it
/// from looking at what runs on the prefix until it is registered running, and a
/// program run in the prefix until it is recorded: neither is visible to the
/// other before that, so two of them started together would each find the
/// prefix free.
pub(crate) async fn claim_prefix(path: &str) -> tokio::sync::OwnedMutexGuard<()> {
    type Claims = HashMap<PathBuf, std::sync::Arc<tokio::sync::Mutex<()>>>;
    static CLAIMS: OnceLock<std::sync::Mutex<Claims>> = OnceLock::new();
    let path = path.to_string();
    let folder = tokio::task::spawn_blocking(move || prefix_folder(&path))
        .await
        .unwrap_or_default();
    let claim = CLAIMS
        .get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(folder)
        .or_default()
        .clone();
    claim.lock_owned().await
}

/// The folder a prefix names, as its holder is found: however it is spelled.
pub(crate) fn prefix_folder(path: &str) -> PathBuf {
    let path = Path::new(path.trim());
    fs::canonicalize(path).unwrap_or_else(|_| path.components().collect())
}

fn occupant(sessions: &[RunningGameSession], prefix: &str, proton: &str) -> PrefixOccupant {
    let prefix = prefix_folder(prefix);
    let mut found = PrefixOccupant::Nobody;
    for session in sessions.iter().filter(|session| {
        session
            .match_prefix_path
            .as_deref()
            .is_some_and(|other| prefix_folder(other) == prefix)
    }) {
        if session.proton != proton {
            return PrefixOccupant::OtherProton;
        }
        found = PrefixOccupant::SameProton;
    }
    found
}

#[cfg(test)]
mod tests;
