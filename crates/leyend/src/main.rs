//! `leyend` — the Leyen daemon. Sole owner of systemd scopes, the single
//! running-session monitor, the running-state registry, game-output capture +
//! log ring buffer, the dependency engine, runtime installation, and library
//! writes. Exposes `io.github.sachesi.leyen` on the session bus; clients are
//! thin. D-Bus-activated, singleton via bus-name ownership, idle-exits when no
//! game is running and no request has arrived recently.

mod manager;
mod relays;

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use log::{info, warn};
use zbus::Connection;
use zbus::connection::Builder;

use leyen_ipc::{OBJECT_PATH, RuntimeReadiness};
use leyen_model::library::flatten_games;

use manager::{DepJobs, Manager};
#[cfg(test)]
use manager::{MAX_LIBRARY_PAYLOAD_BYTES, validate_library_payload_size};
use relays::{
    install_listeners, spawn_bus_watch, spawn_idle_exit, spawn_runtime_status_watcher,
    spawn_signal_handlers,
};

static IDLE_NOTIFY: OnceLock<tokio::sync::Notify> = OnceLock::new();

pub(crate) fn idle_notify() -> &'static tokio::sync::Notify {
    IDLE_NOTIFY.get_or_init(tokio::sync::Notify::new)
}

pub(crate) type LibraryIdCache = Arc<tokio::sync::RwLock<Option<HashMap<String, String>>>>;

pub(crate) fn library_id_map(
    items: &[leyen_model::models::LibraryItem],
) -> HashMap<String, String> {
    flatten_games(items)
        .into_iter()
        .map(|g| (g.id, g.leyen_id))
        .collect()
}

/// In-flight units of work: D-Bus method bodies, dependency jobs and detached
/// engine tasks (deferred shared-container launches). The idle-exit requires
/// zero — a 30s timer must never kill a winetricks install or a launch waiting
/// for its container.
pub(crate) static ACTIVE_WORK: AtomicU64 = AtomicU64::new(0);

/// RAII work token gating the idle-exit. Created at the start of any unit of
/// work, released on drop (panic-safe).
pub(crate) struct ActivityGuard;

impl ActivityGuard {
    pub(crate) fn new() -> Self {
        ACTIVE_WORK.fetch_add(1, Ordering::SeqCst);
        ActivityGuard
    }
}

impl Drop for ActivityGuard {
    fn drop(&mut self) {
        if ACTIVE_WORK.fetch_sub(1, Ordering::SeqCst) == 1 {
            idle_notify().notify_one();
        }
    }
}

/// Launches currently inside `launch_game`. The launch/dep-job mutual exclusion
/// needs it: until the game is registered as running, `is_any_game_running()`
/// can't see it, so a dep job checking only that could start mid-launch.
pub(crate) static LAUNCHES_IN_FLIGHT: AtomicU64 = AtomicU64::new(0);

/// RAII token for `LAUNCHES_IN_FLIGHT` (panic-safe, like `ActivityGuard`).
pub(crate) struct LaunchGuard;

impl LaunchGuard {
    pub(crate) fn new() -> Self {
        LAUNCHES_IN_FLIGHT.fetch_add(1, Ordering::SeqCst);
        LaunchGuard
    }
}

impl Drop for LaunchGuard {
    fn drop(&mut self) {
        LAUNCHES_IN_FLIGHT.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Maps the engine's running snapshots to the wire type, attaching each game's
/// `leyen_id` from the cached library map (the engine keys on the internal UUID).
pub(crate) async fn map_snapshots(
    core: Vec<leyen_core::launch::RunningGameSnapshot>,
    cache: &LibraryIdCache,
) -> Vec<leyen_ipc::RunningGameSnapshot> {
    if core.is_empty() {
        return Vec::new();
    }
    let leyen_ids = cached_library_ids(cache).await;
    core.into_iter()
        .map(|s| leyen_ipc::RunningGameSnapshot {
            leyen_id: leyen_ids.get(&s.game_id).cloned().unwrap_or_default(),
            game_id: s.game_id,
            pid: s.pid as u64,
            started_at_epoch_seconds: s.started_at_epoch_seconds,
            tracked_pid_count: s.tracked_pid_count as u64,
        })
        .collect()
}

async fn cached_library_ids(cache: &LibraryIdCache) -> HashMap<String, String> {
    if let Some(map) = cache.read().await.as_ref() {
        return map.clone();
    }
    let library = leyen_core::config::load_library()
        .await
        .unwrap_or_else(|e| {
            warn!("map_snapshots: failed to read the library: {e}");
            Vec::new()
        });
    let map = library_id_map(&library);
    *cache.write().await = Some(map.clone());
    map
}

pub(crate) fn map_programs(
    programs: Vec<leyen_core::launch::PrefixProgram>,
) -> Vec<leyen_ipc::PrefixProgram> {
    programs
        .into_iter()
        .map(|program| leyen_ipc::PrefixProgram {
            unit: program.unit,
            prefix: program.prefix,
            label: program.label,
        })
        .collect()
}

pub(crate) async fn current_runtime_readiness() -> RuntimeReadiness {
    let umu = tokio::task::spawn_blocking(leyen_core::runtime::umu::is_umu_run_available)
        .await
        .unwrap_or(false);
    let winetricks = tokio::task::spawn_blocking(leyen_core::runtime::umu::is_winetricks_available)
        .await
        .unwrap_or(false);
    RuntimeReadiness {
        umu_ready: umu,
        winetricks_ready: winetricks,
    }
}

fn main() -> anyhow::Result<()> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run())
}

async fn run() -> anyhow::Result<()> {
    if let Err(e) = leyen_core::logging::init() {
        eprintln!("Failed to initialize logging: {e}");
    }
    let settings = leyen_core::config::load_settings().await;
    leyen_core::logging::apply_log_settings(&settings);

    let (recovered_tx, recovered) = tokio::sync::watch::channel(false);
    let library_ids: LibraryIdCache = Arc::new(tokio::sync::RwLock::new(None));
    let manager = Manager {
        rt: tokio::runtime::Handle::current(),
        conn: Arc::new(OnceLock::new()),
        dep_jobs: Arc::new(Mutex::new(HashMap::new())),
        last_activity: Arc::new(Mutex::new(Instant::now())),
        library_version: Arc::new(AtomicU64::new(1)),
        save_lock: Arc::new(tokio::sync::Mutex::new(())),
        library_ids: library_ids.clone(),
        recovered,
    };
    let conn_holder = manager.conn.clone();
    let last_activity = manager.last_activity.clone();
    let dep_jobs = manager.dep_jobs.clone();

    // Bus-name ownership is the singleton guarantee: build() fails if another
    // daemon already holds the name. zbus asks to take a name over, and to let it
    // be taken, unless told otherwise; a second daemon would then serve the bus
    // while the first went on tracking the same games.
    let connection = Builder::session()
        .name(leyen_ipc::BUS_NAME)
        .allow_name_replacements(false)
        .replace_existing_names(false)
        .serve_at(OBJECT_PATH, manager)
        .build()
        .await?;
    let _ = conn_holder.set(connection.clone());
    info!("leyend: owning {} at {}", leyen_ipc::BUS_NAME, OBJECT_PATH);

    install_listeners(&connection, library_ids);

    // Crash recovery: re-adopt live scopes and programs in prefixes, stop the
    // dependency jobs nobody follows any more and take back what they installed,
    // then start the one monitor. The calls about games and prefixes wait for it.
    leyen_core::launch::reconcile_stale_sessions_on_startup().await;
    leyen_core::prefix_tool::adopt_running().await;
    let _ = tokio::task::spawn_blocking(|| {
        leyen_core::deps::stop_orphaned_jobs();
        leyen_core::deps::roll_back_interrupted_installs();
    })
    .await;
    recovered_tx.send_replace(true);
    leyen_core::launch::start_running_sessions_monitor();

    // Runtime install off the request path; emit readiness as it changes.
    leyen_core::runtime::umu::check_or_install_umu().await;
    leyen_core::runtime::umu::check_or_install_winetricks().await;
    spawn_runtime_status_watcher(connection.clone());

    let shutdown = Arc::new(tokio::sync::Notify::new());
    spawn_idle_exit(last_activity, shutdown.clone());
    spawn_signal_handlers(shutdown.clone());
    spawn_bus_watch(connection.clone(), shutdown.clone());

    // Serve until the idle-exit or a termination signal requests shutdown,
    // then tear down gracefully.
    shutdown.notified().await;
    graceful_shutdown(&connection, &dep_jobs).await;
    Ok(())
}

/// Graceful teardown: release the bus name first — a client call from here on
/// activates a fresh daemon instead of hitting a dying one — then cancel any
/// in-flight dependency jobs, drain in-flight work (bounded), record the games
/// that ended and flush the log thread.
async fn graceful_shutdown(connection: &Connection, dep_jobs: &DepJobs) {
    if let Err(e) = connection.release_name(leyen_ipc::BUS_NAME).await {
        warn!("leyend: failed to release bus name: {e}");
    }
    // Flip every in-flight dep job's cancel flag: `run_umu_command_inner`
    // notices within ~200ms and stops the command's scope (SIGTERM, then
    // SIGKILL after 5s), so this turns a SIGTERM mid-install into a clean
    // cancel instead of orphaned wine processes.
    let cancelled = dep_jobs
        .lock()
        .map(|jobs| {
            for job in jobs.values() {
                job.cancel.store(true, Ordering::Relaxed);
            }
            jobs.len()
        })
        .unwrap_or_default();
    if cancelled > 0 {
        info!("leyend: cancelling {cancelled} in-flight dependency job(s) for shutdown");
    }
    // Long enough for a cancelled command to reach its SIGKILL.
    let deadline = Instant::now() + Duration::from_secs(12);
    while ACTIVE_WORK.load(Ordering::SeqCst) > 0 && Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let remaining = ACTIVE_WORK.load(Ordering::SeqCst);
    if remaining > 0 {
        warn!("leyend: exiting with {remaining} unit(s) of work still in flight");
    }
    // A game that ended since the last monitor pass would otherwise lose its
    // playtime: the next daemon drops a session whose scope is gone unrecorded.
    if tokio::time::timeout(
        Duration::from_secs(5),
        leyen_core::launch::finish_ended_sessions(),
    )
    .await
    .is_err()
    {
        warn!("leyend: exiting before the games that ended were recorded");
    }
    // Last log line before the log thread is torn down — anything logged after
    // `shutdown()` is dropped.
    info!("leyend: shutdown complete");
    leyen_core::logging::shutdown();
}

#[cfg(test)]
mod tests;
