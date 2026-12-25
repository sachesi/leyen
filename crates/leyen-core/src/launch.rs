use leyen_model::tr;
use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use tokio::io::{AsyncBufReadExt, BufReader as AsyncBufReader};

use log::{error, info, warn};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::config::{
    add_game_playtime, load_library, record_game_launch_result, record_game_launch_start,
};
use crate::runtime::umu::{
    UMU_DOWNLOADING, UmuReservation, get_umu_run_path, is_umu_run_available,
};
use crate::sandbox::SandboxRequest;
use crate::tools::{join_err, mangohud_available};
use leyen_model::library::{effective_game_id, find_game_and_group};
use leyen_model::models::{
    Game, GameGroup, SandboxFolder, resolve_network_access, resolve_sandbox_folders,
};
use leyen_model::paths::get_config_dir;
use leyen_model::runtime::resolve_proton_path;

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

/// Records `program` as running, so a daemon started after this one dies still
/// knows its prefix is in use.
pub(crate) fn record_prefix_program(program: PrefixProgram) -> Result<(), LaunchError> {
    with_running_registry(|registry| {
        registry.programs.push(program);
        ((), true)
    })
}

/// Forgets the program running in the scope `unit`.
pub(crate) fn forget_prefix_program(unit: &str) -> Result<(), LaunchError> {
    with_running_registry(|registry| {
        let before = registry.programs.len();
        registry.programs.retain(|program| program.unit != unit);
        ((), registry.programs.len() != before)
    })
}

/// The programs recorded as running in a prefix.
pub(crate) fn prefix_programs() -> Result<Vec<PrefixProgram>, LaunchError> {
    with_running_registry(|registry| (registry.programs.clone(), false))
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

/// Grace period after launch during which a session whose scope the user manager
/// does not know yet is still treated as running. Covers the brief window between
/// spawning `systemd-run` and the transient scope becoming visible. A scope found
/// empty has ended, however young.
const LAUNCH_GRACE_SECONDS: u64 = 8;

fn current_epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or_else(|e| {
            log::warn!("system clock before UNIX_EPOCH: {e}");
            0
        })
}

fn running_registry_path() -> PathBuf {
    get_config_dir().join("running.toml")
}

fn running_registry_lock_path() -> PathBuf {
    get_config_dir().join(".running.lock")
}

/// RAII guard that acquires `LOCK_EX | LOCK_NB` with retry + timeout.
/// Releases the lock on Drop — panic-safe.
struct FlockGuard {
    file: File,
}

impl FlockGuard {
    fn lock(path: &Path, timeout: Duration) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| {
                io::Error::new(
                    e.kind(),
                    format!("create_dir_all '{}': {}", path.display(), e),
                )
            })?;
        }
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(path)?;

        let start = std::time::Instant::now();
        let mut backoff = Duration::from_millis(5);
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(Self { file }),
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(err)) => return Err(err),
            }
            if start.elapsed() >= timeout {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!(
                        "Timed out waiting for lock on '{}' after {:?}",
                        path.display(),
                        timeout
                    ),
                ));
            }
            sleep(backoff);
            backoff = (backoff * 2).min(Duration::from_millis(50));
        }
    }
}

impl Drop for FlockGuard {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn with_running_registry<R>(
    f: impl FnOnce(&mut RunningGamesRegistry) -> (R, bool),
) -> Result<R, LaunchError> {
    let _guard =
        FlockGuard::lock(&running_registry_lock_path(), Duration::from_secs(5)).map_err(|e| {
            LaunchError::LockAcquireError {
                path: running_registry_lock_path(),
                source: e,
            }
        })?;

    let registry_path = running_registry_path();
    let mut registry = match fs::read_to_string(&registry_path) {
        Ok(data) => match toml::from_str::<RunningGamesRegistry>(&data) {
            Ok(registry) => registry,
            Err(e) => {
                // An unparseable registry would otherwise fail every launch and
                // every monitor tick forever. Set it aside and start empty; any
                // scope it described keeps running and is simply untracked.
                let corrupt = registry_path.with_extension("toml.corrupt");
                warn!(
                    "Running games registry '{}' is unparseable ({e}); moving it to '{}'",
                    registry_path.display(),
                    corrupt.display()
                );
                let _ = fs::rename(&registry_path, &corrupt);
                RunningGamesRegistry::default()
            }
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => RunningGamesRegistry::default(),
        Err(e) => {
            return Err(LaunchError::ReadError {
                path: registry_path,
                source: e,
            });
        }
    };

    let (result, dirty) = f(&mut registry);

    if dirty {
        let data = toml::to_string_pretty(&registry)
            .map_err(|e| LaunchError::SerializationError(e.to_string()))?;
        // Durable temp+rename: a crash mid-write must never leave a truncated
        // registry, or the next startup parses garbage, defaults to empty and
        // orphans every live scope.
        leyen_model::paths::atomic_write(&registry_path, &data).map_err(|e| {
            LaunchError::WriteError {
                path: registry_path,
                source: e,
            }
        })?;
    }

    Ok(result)
}

fn split_shell_words(input: &str) -> Vec<String> {
    shlex::split(input).unwrap_or_else(|| input.split_whitespace().map(str::to_string).collect())
}

fn is_valid_env_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

fn running_sessions_to_snapshots(sessions: &[RunningGameSession]) -> Vec<RunningGameSnapshot> {
    let now = current_epoch_seconds();
    let mut snapshots: Vec<RunningGameSnapshot> = sessions
        .iter()
        .map(|session| RunningGameSnapshot {
            game_id: session.game_id.clone(),
            pid: session.pid,
            tracked_pid_count: session.tracked_pid_count,
            elapsed_seconds: now.saturating_sub(session.started_at_epoch_seconds),
            started_at_epoch_seconds: session.started_at_epoch_seconds,
        })
        .collect();

    snapshots.sort_by_key(|snapshot| std::cmp::Reverse(snapshot.elapsed_seconds));
    snapshots
}

fn running_sessions_version(sessions: &[RunningGameSession]) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    if sessions.is_empty() {
        return 0;
    }

    let mut ordered = sessions.to_vec();
    ordered.sort_by(|left, right| left.game_id.cmp(&right.game_id));

    // Hash only fields that identify the running *set* and its discrete state
    // transitions. Deliberately exclude `tracked_pid_count`: Wine/Proton spawn and
    // reap helper processes constantly, so the scope's pid count flutters on every
    // monitor tick. Hashing it bumped the version each second while a game ran,
    // forcing a full library refresh on the window thread every tick.
    let mut hasher = DefaultHasher::new();
    for session in &ordered {
        session.game_id.hash(&mut hasher);
        session.pid.hash(&mut hasher);
        session.started_at_epoch_seconds.hash(&mut hasher);
        session.termination_requested.hash(&mut hasher);
    }

    hasher.finish().max(1)
}

async fn finalize_finished_session(session: &RunningGameSession) {
    // Prefer the monotonic start instant recorded at launch; the epoch
    // difference is only for sessions adopted from a previous daemon life and
    // is vulnerable to wall-clock steps.
    let instant_key = (session.game_id.clone(), session.started_at_epoch_seconds);
    let monotonic_elapsed = session_start_instants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&instant_key)
        .map(|started| started.elapsed().as_secs());
    let elapsed_seconds = monotonic_elapsed.unwrap_or_else(|| {
        current_epoch_seconds().saturating_sub(session.started_at_epoch_seconds)
    });
    let status = if session.termination_requested {
        "Last run: stopped".to_string()
    } else {
        match launch_exit(session, monotonic_elapsed.is_some()).await {
            Some(Some(code)) if code != 0 => format!("Last run: exited with code {code}"),
            Some(None) => "Last run: killed".to_string(),
            _ => "Last run: completed".to_string(),
        }
    };

    if let Some(prefix) = &session.match_prefix_path {
        crate::sandbox::release_namespace(prefix).await;
    }

    // The game tree is gone; its output-capture readers will never see EOF if a
    // descendant inherited the pipe fds. Give the tail a moment to drain, then
    // abort them.
    let handles = output_capture_tasks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&instant_key)
        .unwrap_or_default();
    if !handles.is_empty() {
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(5)).await;
            for handle in handles {
                handle.abort();
            }
        });
    }

    let total_playtime = add_game_playtime(&session.game_id, elapsed_seconds).await;
    if !record_game_launch_result(&session.game_id, elapsed_seconds, &status).await {
        warn!(target: &format!("game:{}", session.game_id), "Failed to record launch result");
    }

    info!(
        target: &format!("game:{}", session.game_id),
        "Managed session finished after {}s ({})",
        elapsed_seconds, status
    );

    if let Some(total) = total_playtime {
        info!(
            target: &format!("game:{}", session.game_id),
            "Total recorded playtime is now {}s", total
        );
    }
}

async fn synchronize_running_sessions() -> Result<Vec<RunningGameSession>, LaunchError> {
    synchronize_running_sessions_seq()
        .await
        .map(|(sessions, _)| sessions)
}

/// [`synchronize_running_sessions`] plus the registry sequence the returned set
/// was read at, for [`publish_sessions_seq`].
async fn synchronize_running_sessions_seq() -> Result<(Vec<RunningGameSession>, u64), LaunchError> {
    let (active_sessions, finished_sessions, seq) = tokio::task::spawn_blocking(|| {
        let now = current_epoch_seconds();

        // Phase 1: snapshot the sessions under the lock (fast), then release it.
        let mut sessions = with_running_registry(|registry| (registry.sessions.clone(), false))?;

        // Phase 2: scan WITHOUT holding the lock. The cgroup/cmdline/systemctl reads
        // can be slow (a fresh pressure-vessel container has ~100 starting PIDs);
        // doing them while holding the registry flock serialized every launch/stop
        // behind one slow sync and cascaded into UI stalls.
        let universe = leyen_processes(&mut sessions);
        let shared: Vec<bool> = sessions
            .iter()
            .map(|session| shares_prefix(session, &sessions))
            .collect();
        let all = sessions.clone();
        let mut finished_sessions = Vec::new();
        let mut finished_keys: std::collections::HashSet<(String, u64)> =
            std::collections::HashSet::new();
        let mut updates: HashMap<(String, u64), (Option<String>, usize, bool)> = HashMap::new();
        for (mut session, shared) in sessions.into_iter().zip(shared) {
            // Unknown liveness (systemd query timed out) keeps the session:
            // finalizing a live game on a stalled user manager would orphan
            // it; the next tick retries.
            let alive = session_is_live(&mut session, &universe, shared).unwrap_or(true);
            if alive && session.termination_requested {
                // Stopped while still starting on a shared prefix, where its
                // scope could not be torn down: the game goes as it shows up.
                signal_pids(&session_game_pids(&session, &universe), &all, libc::SIGKILL);
            }
            let key = (session.game_id.clone(), session.started_at_epoch_seconds);
            let starting = session.cgroup_dir.is_none()
                && now.saturating_sub(session.started_at_epoch_seconds) < LAUNCH_GRACE_SECONDS;
            if alive || starting {
                updates.insert(
                    key,
                    (
                        session.cgroup_dir.clone(),
                        session.tracked_pid_count,
                        session.game_seen,
                    ),
                );
            } else {
                finished_keys.insert(key);
                finished_sessions.push(session);
            }
        }

        // Phase 3: apply the updates under the lock (fast). Finished sessions
        // are NOT removed here — they stay registered until their playtime is
        // finalized below, so a daemon death in between can never drop the
        // session record before the playtime is written. Match by (game_id,
        // started_at) so a session relaunched during the unlocked scan — a new
        // instance with a fresh start time — is never wrongly removed or updated.
        let (active_sessions, seq) = with_running_registry(|registry| {
            // Persist only when a cgroup dir was resolved or the game first
            // seen. `tracked_pid_count` flutters every tick (Wine spawns and
            // reaps helpers constantly); rewriting the registry for it meant a
            // temp file, a rename and two fsyncs every 2s per running game. The
            // in-memory count still reaches the published snapshot below.
            let mut dirty = false;
            for s in registry.sessions.iter_mut() {
                if let Some((dir, count, game_seen)) =
                    updates.get(&(s.game_id.clone(), s.started_at_epoch_seconds))
                {
                    if s.cgroup_dir.is_none() && dir.is_some() {
                        s.cgroup_dir = dir.clone();
                        dirty = true;
                    }
                    if *game_seen && !s.game_seen {
                        s.game_seen = true;
                        dirty = true;
                    }
                    s.tracked_pid_count = *count;
                }
            }
            let active: Vec<RunningGameSession> = registry
                .sessions
                .iter()
                .filter(|s| {
                    !finished_keys.contains(&(s.game_id.clone(), s.started_at_epoch_seconds))
                })
                .cloned()
                .collect();
            let seq = SYNC_SEQ.fetch_add(1, Ordering::SeqCst) + 1;
            ((active, seq), dirty)
        })?;

        Ok::<_, LaunchError>((active_sessions, finished_sessions, seq))
    })
    .await
    .map_err(|e| LaunchError::Other(join_err(e)))
    .and_then(|r| r)?;

    for session in &finished_sessions {
        let key = (session.game_id.clone(), session.started_at_epoch_seconds);
        // The in-process claim makes concurrent synchronize passes (a monitor
        // tick racing a launch/stop fast-path republish) finalize a session
        // exactly once — both passes can have snapshotted it as finished.
        // Removal is gated on the finalize having completed: a losing pass
        // removing the entry while the winner's finalize is still in flight
        // would open a crash window where the playtime is lost with no
        // registry entry left for startup reconciliation to notice. Passes
        // that see an already-finalized session still fall through to the
        // removal below, so a transiently failed removal is retried.
        if claim_session_finalize(&key) {
            FINALIZING.fetch_add(1, Ordering::SeqCst);
            finalize_finished_session(session).await;
            mark_session_finalized(&key);
            FINALIZING.fetch_sub(1, Ordering::SeqCst);
        } else if !session_finalize_done(&key) {
            continue;
        }
        // Drop from the registry only after the playtime is recorded — never
        // the other way around. If the daemon dies in between, startup
        // reconciliation drops the leftover entry without recording again, so
        // playtime is never double-counted.
        if let Err(e) = tokio::task::spawn_blocking(move || {
            with_running_registry(|registry| {
                let before = registry.sessions.len();
                registry
                    .sessions
                    .retain(|s| !(s.game_id == key.0 && s.started_at_epoch_seconds == key.1));
                ((), registry.sessions.len() != before)
            })
        })
        .await
        .map_err(|e| LaunchError::Other(join_err(e)))
        .and_then(|r| r)
        {
            warn!("Failed to drop a finished session from the registry: {e}");
        }
    }

    Ok((active_sessions, seq))
}

/// Sessions whose playtime is being recorded right now.
static FINALIZING: AtomicUsize = AtomicUsize::new(0);

/// Records the playtime of the sessions that have ended, and waits for those
/// another pass is recording, for a daemon about to exit: a session it leaves
/// registered is dropped unrecorded by the next one.
pub async fn finish_ended_sessions() {
    if let Err(e) = synchronize_running_sessions().await {
        warn!("Could not record the games that ended: {e}");
    }
    while FINALIZING.load(Ordering::SeqCst) > 0 {
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// Claims `(game_id, started_at)` for finalization; `false` if already claimed.
/// Claims are not released when the session is removed — a claim freed too
/// early would let a concurrent pass that snapshotted the session before its
/// removal finalize it again. Instead, claims made over a day ago are pruned:
/// no concurrent synchronize pass can still be processing a snapshot that old,
/// and the map stays bounded on a long-lived daemon. The prune is keyed on the
/// claim time, not the session start — a session that ran longer than the
/// horizon would otherwise have its fresh claim pruned and be finalized twice.
fn claim_session_finalize(key: &(String, u64)) -> bool {
    let mut claimed = finalize_claims();
    let now = current_epoch_seconds();
    let horizon = now.saturating_sub(24 * 60 * 60);
    claimed.retain(|_, (_, claimed_at)| *claimed_at >= horizon);
    match claimed.entry(key.clone()) {
        // A losing claim must not clobber the winner's "finalized" flag.
        std::collections::hash_map::Entry::Occupied(_) => false,
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert((false, now));
            true
        }
    }
}

/// Records that the claimed finalize (playtime write) has completed, unblocking
/// registry removal by any later synchronize pass.
fn mark_session_finalized(key: &(String, u64)) {
    let now = current_epoch_seconds();
    finalize_claims()
        .entry(key.clone())
        .and_modify(|(done, _)| *done = true)
        .or_insert((true, now));
}

/// Whether the claimed finalize for `key` has completed.
fn session_finalize_done(key: &(String, u64)) -> bool {
    finalize_claims()
        .get(key)
        .map(|(done, _)| *done)
        .unwrap_or(false)
}

/// Claim map: key → (finalize completed, claim epoch seconds). See
/// `claim_session_finalize`.
type FinalizeClaims = HashMap<(String, u64), (bool, u64)>;

fn finalize_claims() -> std::sync::MutexGuard<'static, FinalizeClaims> {
    static CLAIMED: OnceLock<std::sync::Mutex<FinalizeClaims>> = OnceLock::new();
    CLAIMED
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// How the process each launch started ended, keyed like
/// [`SESSION_START_INSTANTS`]: its exit code, or `None` when a signal ended it.
type LaunchExits = HashMap<(String, u64), Option<i32>>;

fn launch_exits() -> std::sync::MutexGuard<'static, LaunchExits> {
    static EXITS: OnceLock<std::sync::Mutex<LaunchExits>> = OnceLock::new();
    EXITS
        .get_or_init(|| std::sync::Mutex::new(HashMap::new()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

/// How `session`'s launch ended, when that tells how the game did: the
/// launcher passes the game's exit code on. Only once the scope is empty, which
/// it is not on a shared prefix, where the launcher outlives the game. The
/// process is reaped as the scope empties, so a launch of this daemon's
/// (`launched_here`) is given a moment for its status to arrive.
async fn launch_exit(session: &RunningGameSession, launched_here: bool) -> Option<Option<i32>> {
    let key = (session.game_id.clone(), session.started_at_epoch_seconds);
    let empty = session
        .cgroup_dir
        .as_deref()
        .is_none_or(|dir| read_cgroup_populated(Path::new(dir)) != Some(true));
    let attempts = if launched_here && empty { 20 } else { 1 };
    for attempt in 0..attempts {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        if let Some(exit) = launch_exits().remove(&key) {
            return empty.then_some(exit);
        }
    }
    None
}

/// Re-scans running sessions and republishes them so the UI reflects the change
/// at once. Used on the launch/stop/own-exit fast paths to avoid waiting for the
/// next background monitor tick. Errors are swallowed — the periodic monitor is
/// the safety net.
async fn republish_running_sessions() {
    match synchronize_running_sessions_seq().await {
        Ok((sessions, seq)) => publish_sessions_seq(&sessions, seq),
        Err(e) => warn!("Immediate session republish failed: {e}"),
    }
}

async fn try_register_running_session(session: RunningGameSession) -> Result<bool, LaunchError> {
    let _ = synchronize_running_sessions().await;
    tokio::task::spawn_blocking(move || {
        with_running_registry(|registry| {
            // A finished session stays registered until its playtime write
            // completes; one that is claimed for finalize is dead, not a
            // duplicate, so a relaunch during that window must not be refused.
            let pending_finalize = finalize_claims();
            if registry.sessions.iter().any(|existing| {
                existing.game_id == session.game_id
                    && !pending_finalize.contains_key(&(
                        existing.game_id.clone(),
                        existing.started_at_epoch_seconds,
                    ))
            }) {
                return (false, false);
            }
            drop(pending_finalize);

            registry.sessions.push(session);
            (true, true)
        })
    })
    .await
    .map_err(|e| LaunchError::Other(join_err(e)))
    .and_then(|r| r)
}

fn mark_running_session_termination_requested(game_id: &str) -> Result<bool, LaunchError> {
    with_running_registry(|registry| {
        let mut changed = false;
        if let Some(session) = registry
            .sessions
            .iter_mut()
            .find(|session| session.game_id == game_id)
            && !session.termination_requested
        {
            session.termination_requested = true;
            changed = true;
        }

        (changed, changed)
    })
}

use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, AtomicUsize, Ordering};
use std::sync::{OnceLock, RwLock};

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

pub fn start_running_sessions_monitor() {
    tokio::spawn(async move {
        let mut consecutive_errors: u32 = 0;
        let mut ticks: u32 = 0;
        let mut had_sessions = true;
        loop {
            let wake = monitor_wake().notified();
            if ticks.is_multiple_of(15) {
                crate::sandbox::release_idle_namespaces().await;
            }
            ticks = ticks.wrapping_add(1);
            let active = match synchronize_running_sessions_seq().await {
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
                    crate::sandbox::release_idle_namespaces().await;
                    had_sessions = false;
                }
                ticks = 0;
                wake.await;
                continue;
            }
            had_sessions = true;
            let base_delay = 2;
            let max_backoff = 30;
            let delay = (base_delay * (1u64 << consecutive_errors.min(4))).min(max_backoff);
            tokio::select! {
                _ = tokio::time::sleep(std::time::Duration::from_secs(delay)) => {}
                _ = wake => {}
            }
        }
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

fn resolve_launch_prefix(game: &Game, group: Option<&GameGroup>, default_prefix: &str) -> String {
    if !game.prefix_path.trim().is_empty() {
        return game.prefix_path.clone();
    }

    if let Some(group) = group
        && !group.defaults.prefix_path.trim().is_empty()
    {
        return group.defaults.prefix_path.clone();
    }

    default_prefix.to_string()
}

fn resolve_launch_proton(
    game: &Game,
    group: Option<&GameGroup>,
    default_proton: &str,
) -> Option<String> {
    let group_proton = group
        .map(|group| group.defaults.proton.trim())
        .filter(|value| !value.is_empty() && *value != "Default");

    let selected = if game.proton.trim().is_empty() || game.proton == "Default" {
        group_proton.unwrap_or(default_proton)
    } else {
        &game.proton
    };

    resolve_proton_path(selected)
}

fn working_directory_for(exe_path: &str) -> Option<PathBuf> {
    let exe = Path::new(exe_path);
    exe.parent()
        .filter(|parent| parent.exists() && parent.is_dir())
        .map(Path::to_path_buf)
}

/// Hard cap on every `systemctl --user` invocation. The user manager can stall
/// for seconds while pressure-vessel containers churn; without a cap a stalled
/// query blocks its `spawn_blocking` thread indefinitely and, repeated, exhausts
/// the blocking pool so every game action hangs. A timed-out call is killed and
/// reported as failure — the periodic monitor retries.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(3);

/// Waits for `child` up to `timeout`, killing it (and reaping) on expiry.
/// Returns the exit status, or `None` if it had to be killed or wait failed.
fn wait_with_timeout(
    child: &mut std::process::Child,
    timeout: Duration,
) -> Option<std::process::ExitStatus> {
    let start = std::time::Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

/// Runs `systemctl --user <args>` with a timeout and reports success. Output is
/// discarded; callers only need the status.
pub(crate) fn systemctl(args: &[&str]) -> bool {
    let Ok(mut child) = StdCommand::new("systemctl")
        .arg("--user")
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    wait_with_timeout(&mut child, SYSTEMCTL_TIMEOUT).is_some_and(|s| s.success())
}

/// `cmd` wrapped in `systemd-run --scope` as the unit `unit`, with its
/// environment and working directory.
pub(crate) fn in_scope(cmd: &tokio::process::Command, unit: &str) -> tokio::process::Command {
    let cmd = cmd.as_std();
    let mut scoped = tokio::process::Command::new("systemd-run");
    scoped.args(["--user", "--scope", "--quiet", "--collect"]);
    scoped.arg(format!("--unit={unit}")).arg("--");
    scoped.arg(cmd.get_program()).args(cmd.get_args());
    for (key, value) in cmd.get_envs() {
        match value {
            Some(value) => scoped.env(key, value),
            None => scoped.env_remove(key),
        };
    }
    if let Some(dir) = cmd.get_current_dir() {
        scoped.current_dir(dir);
    }
    scoped
}

/// Stops a scope and waits until its cgroup is empty: SIGTERM to every process
/// in it, and SIGKILL to what is left after three seconds. Not `systemctl stop`:
/// that leaves the scope `deactivating` until its stop timeout, a minute and a
/// half, for a program that ignores SIGTERM, while `is-active` already says it
/// is not active.
pub(crate) fn stop_scope_verified(unit: &str) {
    let cgroup = systemctl_show_property(unit, "ControlGroup")
        .map(|group| PathBuf::from(format!("/sys/fs/cgroup{group}")));
    let gone = || match &cgroup {
        Some(dir) => read_cgroup_populated(dir) != Some(true),
        None => unit_is_active(unit) == Some(false),
    };
    systemctl(&["kill", "--signal=SIGTERM", unit]);
    if wait_until(15, gone) {
        return;
    }
    let killed = cgroup
        .as_ref()
        .is_some_and(|dir| fs::write(dir.join("cgroup.kill"), "1").is_ok());
    if !killed {
        systemctl(&["kill", "--signal=SIGKILL", unit]);
    }
    if !wait_until(25, gone) {
        warn!(
            "Processes of {unit} still alive after SIGKILL; they clear once the kernel reaps them"
        );
    }
}

/// Returns the value of a single systemd property for `unit`, or `None` if the
/// unit is gone / the query fails / it timed out. Used to resolve a scope's
/// `ControlGroup`. Output is tiny so the pipe never deadlocks the poll loop.
pub(crate) fn systemctl_show_property(unit: &str, property: &str) -> Option<String> {
    let mut child = StdCommand::new("systemctl")
        .arg("--user")
        .arg("show")
        .arg(unit)
        .arg(format!("--property={property}"))
        .arg("--value")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    let status = wait_with_timeout(&mut child, SYSTEMCTL_TIMEOUT)?;
    if !status.success() {
        return None;
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    let value = out.trim().to_string();
    (!value.is_empty()).then_some(value)
}

/// The active units of the user manager whose names match `pattern`, or `None`
/// when it gave no answer.
pub(crate) fn active_units(pattern: &str) -> Option<Vec<String>> {
    let mut child = StdCommand::new("systemctl")
        .args([
            "--user",
            "list-units",
            "--plain",
            "--no-legend",
            "--state=active",
        ])
        .arg(pattern)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    if !wait_with_timeout(&mut child, SYSTEMCTL_TIMEOUT)?.success() {
        return None;
    }
    let mut out = String::new();
    child.stdout.take()?.read_to_string(&mut out).ok()?;
    Some(
        out.lines()
            .filter_map(|line| line.split_whitespace().next())
            .map(str::to_string)
            .collect(),
    )
}

/// Cached result of the systemd user-manager probe: 0 = unknown, 1 = available.
/// Probing on every launch is itself a `systemctl` call that can stall, so a
/// success is resolved once. A failure is NOT cached: the probe can fail
/// transiently (e.g. a busy user manager at cold start hitting the 3s timeout),
/// and caching it would refuse every launch until the daemon restarts.
static SYSTEMD_AVAILABLE: AtomicU8 = AtomicU8::new(0);

/// True when a usable systemd user manager is reachable — required for the
/// transient-scope launch backend. Cached after the first successful probe.
pub(crate) fn systemd_user_available() -> bool {
    if SYSTEMD_AVAILABLE.load(Ordering::Relaxed) == 1 {
        return true;
    }
    let available = systemctl(&["show", "--property=Version", "--value"]);
    if available {
        SYSTEMD_AVAILABLE.store(1, Ordering::Relaxed);
    } else {
        warn!("systemd user manager probe failed; will retry on the next launch");
    }
    available
}

/// Sanitizes a string into a valid systemd unit-name component: systemd only
/// accepts `[A-Za-z0-9:_.-]`, so every other byte becomes `-`.
fn sanitize_unit_component(input: &str) -> String {
    let mapped: String = input
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, ':' | '_' | '.' | '-') {
                c
            } else {
                '-'
            }
        })
        .collect();
    if mapped.is_empty() {
        "x".to_string()
    } else {
        mapped
    }
}

/// Builds the transient scope unit name for a launch. The epoch + a monotonic
/// counter make it unique even if the same game is relaunched the same second.
fn scope_unit_name(game_id: &str, epoch: u64) -> String {
    static SCOPE_NONCE: AtomicU64 = AtomicU64::new(0);
    let nonce = SCOPE_NONCE.fetch_add(1, Ordering::Relaxed);
    format!(
        "leyen-{}-{}-{}.scope",
        sanitize_unit_component(game_id),
        epoch,
        nonce
    )
}

/// Resolves the absolute path to a scope's cgroup directory, caching it on the
/// session. The `ControlGroup` property is the cgroup path relative to the v2
/// mount; it is stable for the unit's lifetime.
fn resolve_cgroup_dir(session: &mut RunningGameSession) -> Option<String> {
    if let Some(dir) = &session.cgroup_dir {
        return Some(dir.clone());
    }
    let control_group = systemctl_show_property(&session.unit, "ControlGroup")?;
    let dir = format!("/sys/fs/cgroup{control_group}");
    session.cgroup_dir = Some(dir.clone());
    Some(dir)
}

/// Parses a cgroup `cgroup.procs` file (one PID per line) into a PID list.
fn read_cgroup_pids(path: &Path) -> Vec<u32> {
    match fs::read_to_string(path) {
        Ok(data) => data
            .lines()
            .filter_map(|line| line.trim().parse().ok())
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Reads the `populated` flag from a cgroup's `cgroup.events`. Unlike
/// `cgroup.procs` (direct members only), this reflects the **whole subtree**, so
/// it stays correct even if the game tree creates nested cgroups under the scope.
/// `None` means the file is gone (scope collected) or unreadable.
pub(crate) fn read_cgroup_populated(dir: &Path) -> Option<bool> {
    let data = fs::read_to_string(dir.join("cgroup.events")).ok()?;
    data.lines()
        .find_map(|line| line.strip_prefix("populated "))
        .map(|value| value.trim() == "1")
}

/// Authoritative liveness for a session: whether its scope's cgroup subtree still
/// holds any process. Immune to reparenting, `setsid` and PID namespaces —
/// membership is a kernel property the tree cannot escape. Falls back to an
/// `is-active` probe only when the cgroup is unresolvable / already collected.
/// `None` when neither the cgroup nor systemd could answer (query timed out).
fn scope_alive(session: &mut RunningGameSession) -> Option<bool> {
    match resolve_cgroup_dir(session) {
        Some(dir) => match read_cgroup_populated(Path::new(&dir)) {
            Some(populated) => Some(populated),
            None => unit_is_active(&session.unit),
        },
        None => unit_is_active(&session.unit),
    }
}

/// `systemctl --user is-active` for `unit`: `Some(false)` only when the user
/// manager says the unit is inactive or unknown, `None` when it gave no answer
/// (timeout, spawn failure, no bus), so a stalled manager never ends a live game.
pub(crate) fn unit_is_active(unit: &str) -> Option<bool> {
    let mut child = StdCommand::new("systemctl")
        .args(["--user", "is-active", "--quiet", unit])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;
    active_from_exit_code(wait_with_timeout(&mut child, SYSTEMCTL_TIMEOUT)?.code())
}

/// Reads `systemctl is-active`'s exit status: 0 is active, 3 inactive and 4 an
/// unknown unit (one that was collected); anything else is no answer.
fn active_from_exit_code(code: Option<i32>) -> Option<bool> {
    match code? {
        0 => Some(true),
        3 | 4 => Some(false),
        _ => None,
    }
}

/// Live PID set from the scope's `cgroup.procs` (direct members). Used only for
/// the cosmetic `tracked_pid_count`; liveness decisions use [`scope_alive`].
fn scope_pids(session: &mut RunningGameSession) -> Vec<u32> {
    match resolve_cgroup_dir(session) {
        Some(dir) => read_cgroup_pids(&Path::new(&dir).join("cgroup.procs")),
        None => Vec::new(),
    }
}

/// Polls until `gone` holds or `attempts * 200ms` elapse; returns whether it held.
fn wait_until(attempts: u32, mut gone: impl FnMut() -> bool) -> bool {
    for _ in 0..attempts {
        if gone() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    gone()
}

/// Force-kills every process in the scope atomically. Prefers writing `1` to the
/// cgroup's `cgroup.kill` (kernel ≥5.14, immune to re-forking children); falls
/// back to `systemctl kill --signal=SIGKILL`. Returns true if either succeeded.
fn kill_scope_forcibly(session: &RunningGameSession) -> bool {
    if let Some(dir) = &session.cgroup_dir
        && fs::write(Path::new(dir).join("cgroup.kill"), "1").is_ok()
    {
        return true;
    }
    systemctl(&["kill", "--signal=SIGKILL", &session.unit])
}

/// Reads `/proc/PID/cmdline` on a throwaway thread, bounded to 200ms. A process
/// stuck in uninterruptible sleep inside a crashed pressure-vessel container makes
/// a plain read block forever; doing that inline on the `synchronize` task would
/// leak its tokio blocking-pool thread, and enough leaks exhaust the pool so every
/// launch/stop hangs. Here only a detached thread leaks (bounded by distinct stuck
/// PIDs, since the caller reads each PID at most once via its cache).
fn read_proc_info_timeout(pid: u32) -> Option<ProcInfo> {
    let (tx, rx) = std::sync::mpsc::channel();
    // `thread::spawn` panics when the OS refuses a thread (EAGAIN under a
    // process limit); that would take the whole synchronize pass down.
    if std::thread::Builder::new()
        .spawn(move || {
            let info = read_process_cmdline_blocking(pid).map(|cmdline| ProcInfo {
                kind: process_kind(&cmdline),
                game_id: read_process_game_id_blocking(pid),
            });
            let _ = tx.send(info);
        })
        .is_err()
    {
        return None;
    }
    rx.recv_timeout(Duration::from_millis(200)).ok().flatten()
}

/// What the PID universe knows about one process.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcInfo {
    kind: ProcessKind,
    /// `GAMEID` from `/proc/PID/environ`, if the process carries one.
    game_id: Option<String>,
}

/// A process in one of Leyen's scopes, with the cgroup of the scope it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Process {
    info: ProcInfo,
    cgroup: String,
}

type PidUniverse = HashMap<u32, Process>;

/// Blocking read of `/proc/PID/cmdline` → space-joined, lowercased, collapsed.
fn read_process_cmdline_blocking(pid: u32) -> Option<String> {
    let raw = fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    if raw.is_empty() {
        return None;
    }
    let joined: Vec<u8> = raw
        .into_iter()
        .map(|b| if b == 0 { b' ' } else { b })
        .collect();
    let text = String::from_utf8_lossy(&joined).to_lowercase();
    Some(text.split_whitespace().collect::<Vec<_>>().join(" "))
}

/// Blocking read of the `GAMEID` variable from `/proc/PID/environ`.
fn read_process_game_id_blocking(pid: u32) -> Option<String> {
    let raw = fs::read(format!("/proc/{pid}/environ")).ok()?;
    raw.split(|b| *b == 0)
        .find_map(|entry| entry.strip_prefix(b"GAMEID="))
        .map(|value| String::from_utf8_lossy(value).into_owned())
        .filter(|value| !value.is_empty())
}

/// What a process in a game's scope is. Wine shows a Windows program's own
/// command line as the process's, `C:\…` or `\\?\X:\…`, so that is how they are
/// told from the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProcessKind {
    /// What is not Wine's: the launcher, pressure-vessel, Proton's script.
    Other,
    /// The prefix's wineserver, which every program on the prefix talks to.
    Server,
    /// Wine's and Proton's own programs: services, the desktop, the launcher
    /// shim that starts the game.
    Wine,
    /// A Windows program of the game's.
    Game,
    /// A process whose command line could not be read: gone already, or stuck.
    Unknown,
}

/// Classifies a lowercased, space-joined command line.
fn process_kind(cmdline: &str) -> ProcessKind {
    let unquoted = cmdline.trim_start_matches('"');
    let path = unquoted.strip_prefix(r"\\?\").unwrap_or(unquoted);
    let windows =
        matches!(path.as_bytes(), [drive, b':', b'\\', ..] if drive.is_ascii_alphabetic());
    if !windows {
        // The server runs with no arguments; `wineserver -w` is a client waiting.
        let server = !cmdline.contains(' ') && cmdline.rsplit('/').next() == Some("wineserver");
        return if server {
            ProcessKind::Server
        } else {
            ProcessKind::Other
        };
    }
    let image = path.find(".exe").map_or(path, |end| &path[..end + 4]);
    let name = image.rsplit(['\\', '/']).next().unwrap_or(image);
    if path.starts_with(r"c:\windows\") || name == "xalia.exe" {
        ProcessKind::Wine
    } else {
        ProcessKind::Game
    }
}

/// The leyen-managed PID universe: every PID found in any registered session's
/// scope cgroup, with what it is and where. Bounded to leyen cgroups — never a
/// whole-`/proc` scan, never a false positive outside.
fn leyen_processes(sessions: &mut [RunningGameSession]) -> PidUniverse {
    // Per-PID cmdline cache. A process's cmdline is fixed for its lifetime, so
    // each PID is read at most twice instead of on every sync. Critically, a PID
    // is recorded as `None` BEFORE its read and only upgraded to its value on
    // success — so a process stuck in uninterruptible sleep inside a broken
    // pressure-vessel container costs at most ONE blocked thread, once, and is
    // never read again. The reads run one at a time, each on a short-lived
    // thread waited on for 200ms: starting ~100 watchdog threads at once for a
    // fresh container hammered the OS thread limit until tokio's blocking pool
    // could no longer spawn workers and every game action stalled.
    // Each entry is `(info, confirmed)`: a PID first seen between `fork()`
    // and `exec()` still reports its parent's cmdline, so the first read is
    // re-checked once on the next pass before it is trusted for good.
    type ProcCache = HashMap<u32, (Option<ProcInfo>, bool)>;
    static CACHE: OnceLock<std::sync::Mutex<ProcCache>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| std::sync::Mutex::new(HashMap::new()));

    let mut pids: HashMap<u32, String> = HashMap::new();
    for session in sessions.iter_mut() {
        if let Some(dir) = resolve_cgroup_dir(session) {
            for pid in read_cgroup_pids(&Path::new(&dir).join("cgroup.procs")) {
                pids.insert(pid, dir.clone());
            }
        }
    }

    // PIDs not yet cached: pessimistically mark them `None` first, so if the read
    // below hangs the PID is never retried.
    let to_read: Vec<u32> = {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let fresh: Vec<u32> = pids
            .keys()
            .copied()
            .filter(|pid| !guard.get(pid).is_some_and(|(_, confirmed)| *confirmed))
            .collect();
        for pid in &fresh {
            // First sight: pessimistic `None`, marked confirmed only after a
            // failed read so a hung PID is never retried. A successful first
            // read stays unconfirmed for exactly one more pass.
            guard.entry(*pid).or_insert((None, false));
        }
        fresh
    };
    for pid in to_read {
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = guard.get_mut(&pid) else {
            continue;
        };
        let second_read = entry.0.is_some();
        drop(guard);
        let read = read_proc_info_timeout(pid);
        let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get_mut(&pid) {
            match read {
                Some(info) => *entry = (Some(info), second_read),
                None => entry.1 = true,
            }
        }
    }

    let mut guard = cache.lock().unwrap_or_else(|e| e.into_inner());
    // Drop entries for PIDs that have left every leyen cgroup, bounding the cache
    // and preventing stale attribution after PID reuse.
    guard.retain(|pid, _| pids.contains_key(pid));
    pids.into_iter()
        .filter_map(|(pid, cgroup)| {
            let info = match guard.get(&pid)? {
                (Some(info), _) => info.clone(),
                (None, _) => ProcInfo {
                    kind: ProcessKind::Unknown,
                    game_id: None,
                },
            };
            Some((pid, Process { info, cgroup }))
        })
        .collect()
}

/// The game's own Windows programs: those carrying its `GAMEID`, wherever they
/// run, and those in its scope that carry none.
fn session_game_pids(session: &RunningGameSession, universe: &PidUniverse) -> Vec<u32> {
    universe
        .iter()
        .filter(|(_, process)| {
            process.info.kind == ProcessKind::Game
                && match &process.info.game_id {
                    Some(id) => session.match_game_id.as_ref() == Some(id),
                    None => session.cgroup_dir.as_ref() == Some(&process.cgroup),
                }
        })
        .map(|(pid, _)| *pid)
        .collect()
}

/// Liveness for a session, updating its cosmetic `tracked_pid_count`. A game runs
/// while one of its Windows programs does. Before the first one shows up the
/// session is its scope: the launcher, which may be setting the prefix up. After
/// the last one has gone the scope is waited for only while no other game is on
/// the prefix (`shared`): Proton's launcher shim stays until every other program
/// on the prefix has ended, and the prefix's wineserver may live in the scope.
/// `None` = could not tell this pass (systemd did not answer), so callers
/// should keep the session.
fn session_is_live(
    session: &mut RunningGameSession,
    universe: &PidUniverse,
    shared: bool,
) -> Option<bool> {
    session.tracked_pid_count = scope_pids(session).len();
    if !session_game_pids(session, universe).is_empty() {
        session.game_seen = true;
        return Some(true);
    }
    if session.game_seen && shared {
        // A program whose command line could not be read may be the game's.
        let unread = universe.values().any(|process| {
            process.info.kind == ProcessKind::Unknown
                && session.cgroup_dir.as_ref() == Some(&process.cgroup)
        });
        return Some(unread);
    }
    scope_alive(session)
}

/// Whether another session in `sessions` runs on `session`'s prefix.
fn shares_prefix(session: &RunningGameSession, sessions: &[RunningGameSession]) -> bool {
    let Some(prefix) = session.match_prefix_path.as_deref() else {
        return false;
    };
    let prefix = prefix_folder(prefix);
    sessions.iter().any(|other| {
        other.game_id != session.game_id
            && other
                .match_prefix_path
                .as_deref()
                .is_some_and(|other| prefix_folder(other) == prefix)
    })
}

/// Sends `signal` to each PID that is still in one of `sessions`' cgroups.
/// Returns true if at least one signal was accepted.
fn signal_pids(pids: &[u32], sessions: &[RunningGameSession], signal: libc::c_int) -> bool {
    let cgroups: Vec<&str> = sessions
        .iter()
        .filter_map(|s| s.cgroup_dir.as_deref())
        .filter_map(|dir| dir.strip_prefix("/sys/fs/cgroup"))
        .collect();
    let mut signaled = false;
    for &pid in pids {
        signaled |= signal_pid_in_cgroups(pid, &cgroups, signal);
    }
    signaled
}

/// Signals `pid` through a pidfd, and only while it is in one of `cgroups`. The PID
/// was read from `cgroup.procs` a moment ago and may since belong to another
/// process: membership is checked after the pidfd is open, so if the PID was
/// reused the pidfd still names the old, exited process and the signal fails.
fn signal_pid_in_cgroups(pid: u32, cgroups: &[&str], signal: libc::c_int) -> bool {
    match pidfd_open(pid) {
        Ok(pidfd) => process_in_cgroups(pid, cgroups) && pidfd_signal(&pidfd, signal),
        // Kernels before 5.3 have no pidfd; the plain PID is all there is.
        Err(e) => {
            e.raw_os_error() == Some(libc::ENOSYS)
                && unsafe { libc::kill(pid as libc::pid_t, signal) } == 0
        }
    }
}

/// A pidfd for the process `pid` is now: it keeps naming that process after it
/// exits, so a signal through it can never reach a later owner of the PID.
pub(crate) fn pidfd_open(pid: u32) -> io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid as libc::pid_t, 0) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as libc::c_int) })
}

/// Sends `signal` through `pidfd`; false once its process is gone.
pub(crate) fn pidfd_signal(pidfd: &std::os::fd::OwnedFd, signal: libc::c_int) -> bool {
    unsafe {
        libc::syscall(
            libc::SYS_pidfd_send_signal,
            pidfd.as_raw_fd(),
            signal,
            std::ptr::null::<libc::siginfo_t>(),
            0,
        ) == 0
    }
}

/// Whether `pid`'s cgroup (from `/proc/PID/cgroup`) is one of `cgroups` or below one.
fn process_in_cgroups(pid: u32, cgroups: &[&str]) -> bool {
    let Ok(data) = fs::read_to_string(format!("/proc/{pid}/cgroup")) else {
        return false;
    };
    data.lines()
        .find_map(|line| line.strip_prefix("0::"))
        .is_some_and(|path| cgroup_within(path, cgroups))
}

fn cgroup_within(path: &str, cgroups: &[&str]) -> bool {
    cgroups.iter().any(|cgroup| {
        path.strip_prefix(cgroup)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Longest line of a process's output that is kept; the rest of a longer line is
/// dropped, so output without newlines cannot grow the daemon without bound.
const MAX_OUTPUT_LINE: usize = 16 * 1024;

/// Calls `on_line` for every line of `reader` until it ends. Bytes that are not
/// UTF-8 are replaced rather than ending the read: a reader that stops closes the
/// pipe, and the process writing to it then gets EPIPE or is killed by SIGPIPE.
pub(crate) async fn for_each_output_line<R>(reader: R, mut on_line: impl FnMut(String))
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut reader = AsyncBufReader::new(reader);
    let mut line: Vec<u8> = Vec::new();
    let mut truncated = false;
    loop {
        let chunk = match reader.fill_buf().await {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if chunk.is_empty() {
            break;
        }
        let (take, end_of_line) = match chunk.iter().position(|b| *b == b'\n') {
            Some(newline) => (newline, true),
            None => (chunk.len(), false),
        };
        let room = MAX_OUTPUT_LINE.saturating_sub(line.len());
        line.extend_from_slice(&chunk[..take.min(room)]);
        truncated |= take > room;
        reader.consume(take + usize::from(end_of_line));
        if end_of_line {
            on_line(output_line_text(&line, truncated));
            line.clear();
            truncated = false;
        }
    }
    if !line.is_empty() {
        on_line(output_line_text(&line, truncated));
    }
}

fn output_line_text(bytes: &[u8], truncated: bool) -> String {
    let bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    if truncated {
        text.push('…');
    }
    text
}

fn pipe_process_output<R>(
    reader: R,
    game_id: String,
    started_at_epoch_seconds: u64,
    game_title: String,
    stream_name: &'static str,
) where
    R: tokio::io::AsyncRead + Unpin + Send + 'static,
{
    let key = (game_id.clone(), started_at_epoch_seconds);
    let handle = tokio::spawn(async move {
        for_each_output_line(reader, |line| {
            if !line.trim().is_empty() {
                info!(
                    target: &format!("game:{}", game_id),
                    "[{}:{}] {}", game_title, stream_name, line
                );
            }
        })
        .await;
    });
    // Registered so session finalization can abort the reader: a descendant
    // that inherited the pipe fds would otherwise keep it alive forever.
    output_capture_tasks()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .entry(key)
        .or_default()
        .push(handle);
}

pub async fn launch_game_headless(game: &Game) -> Result<LaunchReport, LaunchError> {
    launch_game_managed(game, true, true).await
}

async fn launch_game_managed(
    game: &Game,
    capture_output: bool,
    reap_child_locally: bool,
) -> Result<LaunchReport, LaunchError> {
    let mut notices = Vec::new();

    let _umu = UmuReservation::reserve();
    // Block launch while umu-launcher is being downloaded.
    if UMU_DOWNLOADING.load(Ordering::Relaxed) {
        return Err(LaunchError::Other(tr!("umu-still-downloading")));
    }

    // Block launch if umu-run is simply not available.
    if !tokio::task::spawn_blocking(is_umu_run_available)
        .await
        .unwrap_or_else(|e| {
            warn!("is_umu_run_available task failed: {e}");
            false
        })
    {
        return Err(LaunchError::Other(tr!("umu-not-installed")));
    }

    // The launch runs inside a transient systemd user scope; without a reachable
    // user manager there is no way to track or stop the game tree reliably.
    if !tokio::task::spawn_blocking(systemd_user_available)
        .await
        .unwrap_or(false)
    {
        return Err(LaunchError::Other(tr!("systemd-required-launch")));
    }

    // No sandbox, no launch.
    if let Err(reason) = tokio::task::spawn_blocking(crate::sandbox::is_available)
        .await
        .unwrap_or_else(|e| Err(join_err(e)))
    {
        error!(target: &format!("game:{}", game.id), "{}", reason);
        return Err(LaunchError::Other(reason));
    }

    // Settings load re-scans the Proton install dir — keep it off the async
    // worker (crate::config::load_settings wraps it in spawn_blocking).
    let settings = crate::config::load_settings().await;
    let library = load_library().await.map_err(LaunchError::Other)?;
    let parent_group = find_game_and_group(&library, &game.id).and_then(|(_, group)| group);
    let prefix_path = resolve_launch_prefix(game, parent_group, &settings.default_prefix_path);
    let launch_game_id = effective_game_id(game);

    // Never guessed; a game from before the setting has none.
    if game.game_dir.trim().is_empty() {
        return Err(LaunchError::Other(tr!("game-folder-not-set")));
    }

    if is_game_running(&game.id) {
        return Err(LaunchError::Other(tr!("game-already-running")));
    }

    // Held until the session is registered (or the launch fails); covers the
    // whole pre-registration window the running check above can't see.
    let Some(_launch_claim) = LaunchClaim::try_claim(&game.id) else {
        return Err(LaunchError::Other(tr!("game-already-running")));
    };
    let _prefix_claim = if prefix_path.is_empty() {
        None
    } else {
        Some(claim_prefix(&prefix_path).await)
    };
    if crate::prefix_tool::is_running_in(&prefix_path) {
        return Err(LaunchError::Other(tr!("prefix-program-running")));
    }

    // Fail fast on a missing executable: without this, umu/wine only surface it
    // minutes of log noise later as a cryptic exit status.
    if game.exe_path.starts_with('/') {
        let exe = game.exe_path.clone();
        let exists = tokio::task::spawn_blocking(move || Path::new(&exe).exists())
            .await
            .unwrap_or(true);
        if !exists {
            error!(
                target: &format!("game:{}", game.id),
                "Executable for '{}' does not exist: {}", game.title, game.exe_path
            );
            return Err(LaunchError::Other(tr!("game-exe-not-found")));
        }
    }

    let mut env_vars: Vec<(String, String)> = Vec::new();
    if !prefix_path.is_empty() {
        env_vars.push(("WINEPREFIX".to_string(), prefix_path.clone()));
    }

    if !launch_game_id.is_empty() {
        env_vars.push(("GAMEID".to_string(), launch_game_id.clone()));
    }

    let proton_path = match resolve_launch_proton(game, parent_group, &settings.default_proton) {
        Some(path) => {
            if path.starts_with('/') {
                let p = path.clone();
                if !tokio::task::spawn_blocking(move || std::path::Path::new(&p).exists())
                    .await
                    .unwrap_or(true)
                {
                    error!(
                        target: &format!("game:{}", game.id),
                        "Proton path for '{}' does not exist: {}", game.title, path
                    );
                    return Err(LaunchError::Other(tr!("proton-version-not-found")));
                }
            }
            env_vars.push(("PROTONPATH".to_string(), path.clone()));
            path
        }
        None => settings.default_proton.clone(),
    };

    // umu's default verb waits for the prefix's wineserver to exit before it
    // starts anything, so a second game on a prefix would sit, shown as running,
    // until the first one closed. On the same Proton it joins that wineserver
    // at once; another Proton cannot talk to it. Set before the launch options,
    // which may name a verb of their own.
    let occupant = if prefix_path.is_empty() {
        PrefixOccupant::Nobody
    } else {
        prefix_occupant(&prefix_path, &proton_path).await
    };
    match occupant {
        PrefixOccupant::Nobody => {}
        PrefixOccupant::OtherProton => {
            return Err(LaunchError::Other(tr!("prefix-different-proton-running")));
        }
        PrefixOccupant::SameProton => {
            // The wineserver looks the executable up in the sandbox of the game
            // that started it.
            let prefix = prefix_path.clone();
            let exe = PathBuf::from(&game.exe_path);
            let reachable = tokio::task::spawn_blocking(move || {
                crate::sandbox::reachable_in_prefix(&prefix, &exe)
            })
            .await
            .unwrap_or(true);
            if !reachable {
                return Err(LaunchError::Other(tr!("prefix-game-cannot-reach-folder")));
            }
            env_vars.push(("PROTON_VERB".to_string(), "run".to_string()));
        }
    }

    if game.mangohud
        && tokio::task::spawn_blocking(mangohud_available)
            .await
            .unwrap_or(false)
    {
        env_vars.push(("MANGOHUD".to_string(), "1".to_string()));
    }

    env_vars.push((
        "PROTON_ENABLE_WAYLAND".to_string(),
        if game.wayland {
            "1".to_string()
        } else {
            "0".to_string()
        },
    ));

    env_vars.push((
        "PROTON_USE_WOW64".to_string(),
        if game.wow64 {
            "1".to_string()
        } else {
            "0".to_string()
        },
    ));

    let ntsync_val = if game.ntsync { "1" } else { "0" };
    env_vars.push(("PROTON_USE_NTSYNC".to_string(), ntsync_val.to_string()));
    env_vars.push(("WINENTSYNC".to_string(), ntsync_val.to_string()));

    if game.hdr {
        env_vars.push(("PROTON_ENABLE_HDR".to_string(), "1".to_string()));
        env_vars.push(("DXVK_HDR".to_string(), "1".to_string()));
    }

    if game.proton_log {
        env_vars.push(("PROTON_LOG".to_string(), "1".to_string()));
        // Proton writes the log into $HOME, which the sandbox replaces with a
        // tmpfs that goes with the run; the prefix is bound read-write and stays.
        if !prefix_path.is_empty() {
            env_vars.push(("PROTON_LOG_DIR".to_string(), prefix_path.clone()));
        }
    }

    let umu = get_umu_run_path();
    let mut cmd_args: Vec<String> = Vec::new();

    if game.launch_args.contains("%command%") {
        let parts: Vec<&str> = game.launch_args.splitn(2, "%command%").collect();
        let postfix = split_shell_words(parts.get(1).unwrap_or(&""));

        let mut cmd_wrappers: Vec<String> = Vec::new();
        for token in split_shell_words(parts[0]) {
            if let Some((key, value)) = token.split_once('=')
                && is_valid_env_key(key)
            {
                env_vars.push((key.to_string(), value.to_string()));
                continue;
            }
            cmd_wrappers.push(token.to_string());
        }

        cmd_args.extend(cmd_wrappers);
        cmd_args.push(umu.clone());
        cmd_args.push(game.exe_path.clone());
        cmd_args.extend(postfix);
    } else {
        cmd_args.push(umu.clone());
        cmd_args.push(game.exe_path.clone());
        if !game.launch_args.is_empty() {
            cmd_args.extend(split_shell_words(&game.launch_args));
        }
    }

    let exe_path_clone = game.exe_path.clone();
    let working_dir = tokio::task::spawn_blocking(move || working_directory_for(&exe_path_clone))
        .await
        .unwrap_or_default();
    // Compared as both are written, not resolved: the folder is bound at the path
    // it was given, so an executable named through another spelling of it — the
    // other side of a symlink — is not there once the sandbox is up.
    let exe = Path::new(&game.exe_path);
    if !exe.starts_with(game.game_dir.trim()) && !exe.starts_with(&prefix_path) {
        return Err(LaunchError::Other(tr!("exe-outside-game-folder")));
    }

    // The game's own folder first; without it there is nothing to run. A
    // refused extra folder is named in the notices and the launch goes on.
    let game_folder = SandboxFolder {
        path: game.game_dir.trim().to_string(),
        writable: true,
    };
    let folders: Vec<SandboxFolder> = resolve_sandbox_folders(
        &game.sandbox_folders,
        parent_group.map(|group| group.defaults.sandbox_folders.as_slice()),
        &settings.global_sandbox_folders,
    )
    .into_iter()
    .filter(|folder| folder.path != game_folder.path)
    .collect();
    let (shares, refused) = tokio::task::spawn_blocking(move || {
        let own = crate::sandbox::check_folder(&game_folder)?;
        let (mut shares, refused) = crate::sandbox::shares_from(&folders);
        shares.insert(0, own);
        Ok::<_, String>((shares, refused))
    })
    .await
    .unwrap_or_else(|e| Err(join_err(e)))
    .map_err(LaunchError::Other)?;
    for reason in refused {
        warn!(target: &format!("game:{}", game.id), "{}", reason);
        notices.push(reason);
    }

    let sandbox = SandboxRequest {
        prefix_path: prefix_path.clone(),
        proton_path: proton_path.clone(),
        work_dir: working_dir.clone(),
        shares,
        network: resolve_network_access(
            game.sandbox_network,
            parent_group.map(|group| group.defaults.sandbox_network),
            settings.global_sandbox_network,
        ),
    };

    finish_launch(
        game.clone(),
        env_vars,
        cmd_args,
        sandbox,
        capture_output,
        reap_child_locally,
        notices,
    )
    .await
}

/// The spawn tail of a launch: the sandbox and its systemd scope, session
/// registration, output piping and child reaping.
async fn finish_launch(
    game: Game,
    env_vars: Vec<(String, String)>,
    cmd_args: Vec<String>,
    sandbox: SandboxRequest,
    capture_output: bool,
    reap_child_locally: bool,
    mut notices: Vec<String>,
) -> Result<LaunchReport, LaunchError> {
    let prefix_path = sandbox.prefix_path.clone();
    let proton_path = sandbox.proton_path.clone();
    let working_dir = sandbox.work_dir.clone();
    let launch_summary = format!(
        "Launching '{}' | exe: {} | cwd: {} | prefix: {} | proton: {}",
        game.title,
        game.exe_path,
        working_dir
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "<none>".to_string()),
        if prefix_path.is_empty() {
            "<none>".to_string()
        } else {
            prefix_path.clone()
        },
        if proton_path.is_empty() {
            "<default>".to_string()
        } else {
            proton_path.clone()
        },
    );
    info!(target: &format!("game:{}", game.id), "{}", launch_summary);
    // What it can reach, to read the command above against.
    info!(
        target: &format!("game:{}", game.id),
        "Sandbox: network {} | folders {}",
        if sandbox.network { "allowed" } else { "blocked" },
        sandbox
            .shares
            .iter()
            .map(|share| format!(
                "{} ({})",
                share.path.display(),
                if share.writable { "writable" } else { "read-only" }
            ))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let full_cmd = format!(
        "{} {}",
        env_vars
            .iter()
            .map(|(k, v)| format!(
                "{}={}",
                k,
                shlex::try_quote(v).unwrap_or(std::borrow::Cow::Borrowed(v))
            ))
            .collect::<Vec<_>>()
            .join(" "),
        cmd_args
            .iter()
            .map(|a| {
                shlex::try_quote(a)
                    .unwrap_or(std::borrow::Cow::Borrowed(a))
                    .to_string()
            })
            .collect::<Vec<_>>()
            .join(" ")
    );
    info!(target: &format!("game:{}", game.id), "Command: {}", full_cmd);

    let started_at_epoch_seconds = current_epoch_seconds();
    let scope_unit = scope_unit_name(&game.id, started_at_epoch_seconds);

    // A sandbox inside a transient systemd user scope. Every process the game
    // forks is inherited into the scope's cgroup — across setsid, PID namespaces
    // and pressure-vessel reparenting — which is the handle for tracking and
    // tearing it down. The sandbox sits inside the scope, so the command is
    // still a foreground child and stdio piping and reaping behave as before.
    let mut unconfined = tokio::process::Command::new(&cmd_args[0]);
    unconfined.args(&cmd_args[1..]);
    unconfined.envs(env_vars.iter().map(|(k, v)| (k, v)));
    if let Some(ref cwd) = working_dir {
        unconfined.current_dir(cwd);
    }
    let confined = crate::sandbox::confine_in_scope(&unconfined, &scope_unit, &sandbox)
        .await
        .map_err(LaunchError::Other)?;
    let crate::sandbox::Confined {
        command: scoped,
        lease,
    } = confined;

    let env_vars_game_id = env_vars
        .iter()
        .find(|(key, _)| key == "GAMEID")
        .map(|(_, value)| value.clone());
    // Spawn process in a blocking thread so fork() does not stall the async runtime.
    let spawned = tokio::task::spawn_blocking(move || {
        let mut cmd = scoped;
        cmd.stdin(Stdio::null());
        cmd.stdout(if capture_output {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        cmd.stderr(if capture_output {
            Stdio::piped()
        } else {
            Stdio::null()
        });
        let mut child = cmd
            .spawn()
            .map_err(|e| LaunchError::Other(format!("Failed to launch: {}", e)))?;
        let pid = child
            .id()
            .ok_or_else(|| LaunchError::Other(tr!("failed-get-child-pid")))?;
        let child_stdout = child.stdout.take();
        let child_stderr = child.stderr.take();
        Ok::<_, LaunchError>((child, pid, child_stdout, child_stderr))
    })
    .await
    .map_err(|e| LaunchError::Other(join_err(e)))
    .and_then(|r| r);
    // Nothing enters the prefix's holder now; one started for this launch would
    // otherwise idle until the next game on the prefix ends.
    let (mut child, child_pid, child_stdout, child_stderr) = match spawned {
        Ok(spawned) => spawned,
        Err(e) => {
            drop(lease);
            crate::sandbox::release_namespace(&prefix_path).await;
            return Err(e);
        }
    };
    lease.spawned(Some(child_pid));
    let session = RunningGameSession {
        game_id: game.id.clone(),
        pid: child_pid,
        unit: scope_unit.clone(),
        cgroup_dir: None,
        tracked_pid_count: 1,
        started_at_epoch_seconds,
        match_prefix_path: (!prefix_path.is_empty()).then_some(prefix_path.clone()),
        match_game_id: env_vars_game_id,
        game_seen: false,
        proton: proton_path.clone(),
        termination_requested: false,
    };

    // The scope is already running: a registry failure here must tear it
    // down like a duplicate, or it lives on untracked (idle-exit, dependency
    // jobs and relaunch all believe nothing is running).
    let registered = match try_register_running_session(session).await {
        Ok(registered) => registered,
        Err(e) => {
            let unit = scope_unit.clone();
            let _ = tokio::task::spawn_blocking(move || stop_scope_verified(&unit)).await;
            let _ = child.wait().await;
            crate::sandbox::release_namespace(&prefix_path).await;
            return Err(e);
        }
    };
    if !registered {
        let unit = scope_unit.clone();
        let _ = tokio::task::spawn_blocking(move || stop_scope_verified(&unit)).await;
        let _ = child.wait().await;
        crate::sandbox::release_namespace(&prefix_path).await;
        return Err(LaunchError::Other(tr!("game-already-running")));
    }

    // Monotonic start instant for playtime: immune to wall-clock steps that
    // would corrupt the epoch arithmetic.
    session_start_instants()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            (game.id.clone(), started_at_epoch_seconds),
            std::time::Instant::now(),
        );

    // Reflect the new "running" state immediately instead of waiting for the
    // next background monitor tick.
    republish_running_sessions().await;

    if !record_game_launch_start(&game.id, started_at_epoch_seconds).await {
        warn!(target: &format!("game:{}", game.id), "Failed to record game launch start");
    }

    if let Some(stdout) = child_stdout {
        pipe_process_output(
            stdout,
            game.id.clone(),
            started_at_epoch_seconds,
            game.title.clone(),
            "stdout",
        );
    }
    if let Some(stderr) = child_stderr {
        pipe_process_output(
            stderr,
            game.id.clone(),
            started_at_epoch_seconds,
            game.title.clone(),
            "stderr",
        );
    }

    if reap_child_locally {
        let game_id_log = game.id.clone();
        let game_title_log = game.title.clone();
        let key = (game.id.clone(), started_at_epoch_seconds);
        tokio::spawn(async move {
            match child.wait().await {
                Ok(status) => {
                    let code = status
                        .code()
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "signal".to_string());
                    info!(target: &format!("game:{}", game_id_log), "'{}' exited with status {}", game_title_log, code);
                    if !session_finalize_done(&key) {
                        launch_exits().insert(key, status.code());
                    }
                }
                Err(e) => {
                    warn!(target: &format!("game:{}", game_id_log), "'{}' wait error: {}", game_title_log, e);
                }
            }
            // Game quit on its own — refresh state now so the card clears promptly
            // rather than on the next background monitor tick.
            republish_running_sessions().await;
        });
    }

    info!(
        target: &format!("game:{}", game.id),
        "Spawned '{}' with pid {}", game.title, child_pid
    );
    notices.push(tr!("launching-game-notice", title = &game.title));
    Ok(LaunchReport { notices })
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::time::Duration;

    use super::{
        FlockGuard, LaunchClaim, MAX_OUTPUT_LINE, PidUniverse, PrefixOccupant, ProcInfo, Process,
        ProcessKind, RunningGameSession, active_from_exit_code, cgroup_within,
        claim_session_finalize, current_epoch_seconds, for_each_output_line, in_scope,
        mark_session_finalized, occupant, process_kind, session_finalize_done, session_game_pids,
        session_is_live, signal_pid_in_cgroups,
    };

    #[test]
    fn a_command_keeps_its_arguments_environment_and_folder_in_its_scope() {
        let mut cmd = tokio::process::Command::new("umu-run");
        cmd.args(["regedit.exe", "/S", "my file.reg"])
            .env("WINEPREFIX", "/p")
            .env_remove("DISPLAY")
            .current_dir("/tmp");
        let scoped = in_scope(&cmd, "leyen-dep-x.scope");
        let scoped = scoped.as_std();

        assert_eq!(scoped.get_program(), "systemd-run");
        let args: Vec<&std::ffi::OsStr> = scoped.get_args().collect();
        assert_eq!(
            args,
            [
                "--user",
                "--scope",
                "--quiet",
                "--collect",
                "--unit=leyen-dep-x.scope",
                "--",
                "umu-run",
                "regedit.exe",
                "/S",
                "my file.reg"
            ]
        );
        let envs: Vec<_> = scoped.get_envs().collect();
        assert!(envs.contains(&(
            std::ffi::OsStr::new("WINEPREFIX"),
            Some(std::ffi::OsStr::new("/p"))
        )));
        assert!(envs.contains(&(std::ffi::OsStr::new("DISPLAY"), None)));
        assert_eq!(scoped.get_current_dir(), Some(std::path::Path::new("/tmp")));
    }

    #[test]
    fn a_unit_systemd_no_longer_knows_is_not_active() {
        assert_eq!(active_from_exit_code(Some(0)), Some(true));
        assert_eq!(active_from_exit_code(Some(3)), Some(false));
        assert_eq!(active_from_exit_code(Some(4)), Some(false));
        // No bus, a timeout or a signal is no answer, not a dead game.
        assert_eq!(active_from_exit_code(Some(1)), None);
        assert_eq!(active_from_exit_code(None), None);
    }

    #[test]
    fn a_process_is_told_by_its_command_line() {
        // As read from Proton 10 processes, lowercased.
        for (cmdline, kind) in [
            (r"s:\games\pw\client.exe role:q1 25", ProcessKind::Game),
            (r#""c:\program files\game\game.exe" -w"#, ProcessKind::Game),
            (
                r"c:\windows\system32\umu.exe /games/pw/client.exe",
                ProcessKind::Wine,
            ),
            (r"c:\windows\system32\services.exe", ProcessKind::Wine),
            (
                r"\\?\x:\.local\share\steam\compatibilitytools.d\ge-proton10-34\files\share\wine/../xalia/xalia.exe",
                ProcessKind::Wine,
            ),
            ("/proton/files/bin/wineserver", ProcessKind::Server),
            ("/proton/files/bin/wineserver -w", ProcessKind::Other),
            (
                "python3 /umu/umu-run /games/pw/client.exe role:q1",
                ProcessKind::Other,
            ),
        ] {
            assert_eq!(process_kind(cmdline), kind, "{cmdline}");
        }
    }

    fn process(kind: ProcessKind, game_id: Option<&str>, cgroup: &str) -> Process {
        Process {
            info: ProcInfo {
                kind,
                game_id: game_id.map(str::to_string),
            },
            cgroup: cgroup.to_string(),
        }
    }

    fn session(game_id: &str, cgroup: &std::path::Path) -> RunningGameSession {
        RunningGameSession {
            game_id: game_id.to_string(),
            match_game_id: Some(format!("umu-{game_id}")),
            cgroup_dir: Some(cgroup.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }

    #[test]
    fn a_game_is_its_own_windows_programs_wherever_they_run() {
        let a = session("a", std::path::Path::new("/a.scope"));
        let b = session("b", std::path::Path::new("/b.scope"));
        let universe: PidUniverse = [
            (1, process(ProcessKind::Game, Some("umu-a"), "/a.scope")),
            (2, process(ProcessKind::Game, Some("umu-b"), "/a.scope")),
            (3, process(ProcessKind::Wine, Some("umu-a"), "/a.scope")),
            (4, process(ProcessKind::Server, Some("umu-a"), "/a.scope")),
            (5, process(ProcessKind::Game, None, "/b.scope")),
        ]
        .into_iter()
        .collect();

        assert_eq!(session_game_pids(&a, &universe), [1]);
        let mut of_b = session_game_pids(&b, &universe);
        of_b.sort();
        assert_eq!(of_b, [2, 5]);
    }

    #[test]
    fn a_game_that_ended_is_not_kept_running_by_the_others_on_its_prefix() {
        let scope = tempfile::tempdir().unwrap();
        std::fs::write(scope.path().join("cgroup.events"), "populated 1\n").unwrap();
        let cgroup = scope.path().to_string_lossy().into_owned();
        let mut game = session("a", scope.path());
        // Proton's launcher shim and the wineserver stay in the scope.
        let mut universe: PidUniverse = [
            (1, process(ProcessKind::Wine, Some("umu-a"), &cgroup)),
            (2, process(ProcessKind::Server, None, &cgroup)),
        ]
        .into_iter()
        .collect();

        assert_eq!(
            session_is_live(&mut game, &universe, true),
            Some(true),
            "still starting"
        );
        universe.insert(3, process(ProcessKind::Game, Some("umu-a"), &cgroup));
        assert_eq!(session_is_live(&mut game, &universe, true), Some(true));
        assert!(game.game_seen);

        universe.remove(&3);
        assert_eq!(
            session_is_live(&mut game, &universe, false),
            Some(true),
            "winding down alone"
        );
        assert_eq!(session_is_live(&mut game, &universe, true), Some(false));
        universe.insert(4, process(ProcessKind::Unknown, None, &cgroup));
        assert_eq!(
            session_is_live(&mut game, &universe, true),
            Some(true),
            "unread program"
        );
    }

    #[test]
    fn a_process_is_signalled_only_inside_the_given_cgroups() {
        assert!(cgroup_within(
            "/user.slice/a.scope",
            &["/user.slice/a.scope"]
        ));
        assert!(cgroup_within(
            "/user.slice/a.scope/sub",
            &["/user.slice/a.scope"]
        ));
        assert!(!cgroup_within(
            "/user.slice/a.scope2",
            &["/user.slice/a.scope"]
        ));

        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let pid = child.id();
        let own = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
        let own = own.lines().find_map(|l| l.strip_prefix("0::")).unwrap();

        assert!(!signal_pid_in_cgroups(
            pid,
            &["/elsewhere.scope"],
            libc::SIGKILL
        ));
        assert!(
            child.try_wait().unwrap().is_none(),
            "outside the cgroups: left alone"
        );
        assert!(signal_pid_in_cgroups(pid, &[own], libc::SIGKILL));
        assert!(
            child.wait().unwrap().code().is_none(),
            "killed by the signal"
        );
    }

    #[test]
    fn a_game_joins_a_running_prefix_only_on_the_same_proton() {
        let temp = tempfile::tempdir().unwrap();
        let prefix = temp.path().join("prefix");
        std::fs::create_dir(&prefix).unwrap();
        let link = temp.path().join("link");
        std::os::unix::fs::symlink(&prefix, &link).unwrap();
        let running = [RunningGameSession {
            game_id: "a".to_string(),
            match_prefix_path: Some(prefix.to_string_lossy().into_owned()),
            proton: "/proton/GE-Proton10".to_string(),
            ..Default::default()
        }];
        let ge10 = "/proton/GE-Proton10";

        let link = link.to_string_lossy();
        assert_eq!(occupant(&running, &link, ge10), PrefixOccupant::SameProton);
        assert_eq!(
            occupant(&running, &format!("{link}/"), ge10),
            PrefixOccupant::SameProton
        );
        assert_eq!(
            occupant(&running, &link, "/proton/GE-Proton9"),
            PrefixOccupant::OtherProton
        );
        let other = temp.path().join("other");
        assert_eq!(
            occupant(&running, &other.to_string_lossy(), ge10),
            PrefixOccupant::Nobody
        );
    }

    #[tokio::test]
    async fn output_survives_bytes_that_are_not_utf8_and_long_lines() {
        let mut input = b"first\n\xcf\xf0\xe8\xe2\xe5\xf2\r\n".to_vec();
        input.extend(std::iter::repeat_n(b'x', MAX_OUTPUT_LINE + 100));
        input.extend_from_slice(b"\nlast");
        let mut lines = Vec::new();
        for_each_output_line(input.as_slice(), |line| lines.push(line)).await;

        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0], "first");
        assert_eq!(lines[1], "\u{fffd}".repeat(6));
        assert_eq!(
            lines[2].chars().filter(|c| *c == 'x').count(),
            MAX_OUTPUT_LINE
        );
        assert!(lines[2].ends_with('…'));
        assert_eq!(lines[3], "last");
    }

    #[test]
    fn launch_claim_is_exclusive_until_dropped() {
        let claim = LaunchClaim::try_claim("test-launch-claim");
        assert!(claim.is_some(), "first claim must win");
        assert!(
            LaunchClaim::try_claim("test-launch-claim").is_none(),
            "second claim must lose while the first is held"
        );
        assert!(
            LaunchClaim::try_claim("test-launch-claim-other").is_some(),
            "claims on other game ids must be independent"
        );
        drop(claim);
        assert!(
            LaunchClaim::try_claim("test-launch-claim").is_some(),
            "the claim must be released on drop"
        );
    }

    #[test]
    fn session_finalize_claim_is_exclusive_and_gates_removal() {
        let key = ("test-finalize-claim".to_string(), current_epoch_seconds());
        assert!(claim_session_finalize(&key), "first claim must win");
        assert!(!claim_session_finalize(&key), "second claim must lose");
        assert!(
            !session_finalize_done(&key),
            "removal must stay blocked until the finalize is marked done"
        );
        mark_session_finalized(&key);
        assert!(session_finalize_done(&key));
        assert!(
            !claim_session_finalize(&key),
            "late claim must lose after finalize"
        );
        assert!(
            session_finalize_done(&key),
            "a losing late claim must not clobber the finalized flag"
        );
    }

    #[test]
    fn flock_guard_blocks_second_holder_until_dropped() {
        let dir = tempfile::tempdir().expect("temp dir");
        let lock_path = dir.path().join(".running.lock");
        let first = FlockGuard::lock(&lock_path, Duration::from_millis(100)).expect("first lock");
        let err = FlockGuard::lock(&lock_path, Duration::from_millis(30))
            .err()
            .expect("second lock must time out while first is held");
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
        drop(first);
        FlockGuard::lock(&lock_path, Duration::from_millis(100))
            .expect("lock must succeed after drop");
    }
}
