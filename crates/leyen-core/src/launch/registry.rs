use std::collections::HashMap;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread::sleep;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use leyen_model::paths::get_config_dir;
use log::{info, warn};

use crate::config::{add_game_playtime, record_game_launch_result};
use crate::tools::join_err;

use super::scope::{
    leyen_processes, read_cgroup_populated, session_game_pids, session_is_live, shares_prefix,
    signal_pids,
};
use super::{
    LaunchError, PrefixProgram, RunningGameSession, RunningGameSnapshot, RunningGamesRegistry,
    SYNC_SEQ, output_capture_tasks, publish_sessions_seq, session_start_instants,
};

/// Grace period after launch during which a session whose scope the user manager
/// does not know yet is still treated as running. Covers the brief window between
/// spawning `systemd-run` and the transient scope becoming visible. A scope found
/// empty has ended, however young.
const LAUNCH_GRACE_SECONDS: u64 = 8;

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

pub(super) fn current_epoch_seconds() -> u64 {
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
pub(super) struct FlockGuard {
    file: File,
}

impl FlockGuard {
    pub(super) fn lock(path: &Path, timeout: Duration) -> io::Result<Self> {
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

pub(super) fn with_running_registry<R>(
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

pub(super) fn running_sessions_to_snapshots(
    sessions: &[RunningGameSession],
) -> Vec<RunningGameSnapshot> {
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

pub(super) fn running_sessions_version(sessions: &[RunningGameSession]) -> u64 {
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

pub(super) async fn synchronize_running_sessions() -> Result<Vec<RunningGameSession>, LaunchError> {
    synchronize_running_sessions_seq()
        .await
        .map(|(sessions, _)| sessions)
}

/// [`synchronize_running_sessions`] plus the registry sequence the returned set
/// was read at, for [`publish_sessions_seq`].
pub(super) async fn synchronize_running_sessions_seq()
-> Result<(Vec<RunningGameSession>, u64), LaunchError> {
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
pub(super) fn claim_session_finalize(key: &(String, u64)) -> bool {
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
pub(super) fn mark_session_finalized(key: &(String, u64)) {
    let now = current_epoch_seconds();
    finalize_claims()
        .entry(key.clone())
        .and_modify(|(done, _)| *done = true)
        .or_insert((true, now));
}

/// Whether the claimed finalize for `key` has completed.
pub(super) fn session_finalize_done(key: &(String, u64)) -> bool {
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

pub(super) fn launch_exits() -> std::sync::MutexGuard<'static, LaunchExits> {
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
pub(super) async fn republish_running_sessions() {
    match synchronize_running_sessions_seq().await {
        Ok((sessions, seq)) => publish_sessions_seq(&sessions, seq),
        Err(e) => warn!("Immediate session republish failed: {e}"),
    }
}

pub(super) async fn try_register_running_session(
    session: RunningGameSession,
) -> Result<bool, LaunchError> {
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

pub(super) fn mark_running_session_termination_requested(
    game_id: &str,
) -> Result<bool, LaunchError> {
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
