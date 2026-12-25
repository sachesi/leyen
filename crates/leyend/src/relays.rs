use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use log::{error, info, warn};
use zbus::Connection;

use leyen_ipc::{INTERFACE, OBJECT_PATH, RuntimeReadiness};

use crate::{
    ACTIVE_WORK, LibraryIdCache, current_runtime_readiness, idle_notify, map_programs,
    map_snapshots,
};

/// Seconds of "no running game AND no client request" after which the daemon
/// exits. Activation restarts it on the next call.
const IDLE_EXIT_SECONDS: u64 = 30;

/// Spawns a long-lived background task under a supervisor: a panic inside
/// `fut` is caught and logged instead of silently killing the loop forever
/// (the task itself never returns, so nothing else would ever notice).
fn spawn_supervised(
    name: &'static str,
    fut: impl std::future::Future<Output = ()> + Send + 'static,
) {
    tokio::spawn(async move {
        if let Err(e) = tokio::spawn(fut).await
            && e.is_panic()
        {
            error!("leyend: background task '{name}' panicked and stopped");
        }
    });
}

/// Requests shutdown on SIGTERM/SIGINT (systemd stop, session logout, Ctrl-C)
/// so scopes keep running but logs are flushed and the bus name is released
/// cleanly. Scopes survive the daemon; the next start re-adopts them.
pub(crate) fn spawn_signal_handlers(shutdown: Arc<tokio::sync::Notify>) {
    spawn_supervised("signal-handlers", async move {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = match signal(SignalKind::terminate()) {
            Ok(s) => s,
            Err(e) => {
                warn!("leyend: failed to install SIGTERM handler: {e}");
                return;
            }
        };
        let mut int = match signal(SignalKind::interrupt()) {
            Ok(s) => s,
            Err(e) => {
                warn!("leyend: failed to install SIGINT handler: {e}");
                return;
            }
        };
        tokio::select! {
            _ = term.recv() => info!("leyend: received SIGTERM, shutting down"),
            _ = int.recv() => info!("leyend: received SIGINT, shutting down"),
        }
        shutdown.notify_one();
    });
}

/// Requests shutdown once the bus connection is gone. Off the bus the daemon
/// serves nobody, and the next client call activates another one: two daemons
/// would both track the running games and both record their playtime.
pub(crate) fn spawn_bus_watch(connection: Connection, shutdown: Arc<tokio::sync::Notify>) {
    spawn_supervised("bus-watch", async move {
        connection.closed().await;
        warn!("leyend: lost the session bus connection, shutting down");
        shutdown.notify_one();
    });
}

/// Forwards coalesced running-game snapshots from `rx` through `emit`, skipping
/// unchanged snapshots and notifying `idle` whenever no game is running.
pub(crate) async fn run_sessions_relay<F, Fut>(
    mut rx: tokio::sync::watch::Receiver<Vec<leyen_core::launch::RunningGameSnapshot>>,
    library_ids: LibraryIdCache,
    idle: &tokio::sync::Notify,
    mut emit: F,
) where
    F: FnMut(Vec<leyen_ipc::RunningGameSnapshot>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    // The engine publishes every monitor tick; only forward a snapshot
    // that differs from the last one sent so idle ticks stay off the bus.
    let mut last: Option<Vec<leyen_ipc::RunningGameSnapshot>> = None;
    while rx.changed().await.is_ok() {
        let core = rx.borrow_and_update().clone();
        let mapped = map_snapshots(core, &library_ids).await;
        if mapped.is_empty() {
            idle.notify_one();
        }
        if last.as_ref() == Some(&mapped) {
            continue;
        }
        last = Some(mapped.clone());
        emit(mapped).await;
    }
}

/// Coalesced progress payload emitted over D-Bus as `DepProgress`.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct DepProgressUpdate {
    pub(crate) fraction: f64,
    pub(crate) msg: String,
}

/// Builds the synchronous progress callback passed into `leyen_core::deps`
/// that publishes the latest update into a `watch` channel without spawning.
pub(crate) fn dep_progress_callback(
    tx: tokio::sync::watch::Sender<Option<DepProgressUpdate>>,
) -> impl Fn(usize, usize, String) + Send + Sync + 'static {
    move |step: usize, total: usize, msg: String| {
        let fraction = if total > 0 {
            step as f64 / total as f64
        } else {
            0.0
        };
        let _ = tx.send(Some(DepProgressUpdate { fraction, msg }));
    }
}

/// Forwards coalesced dependency progress updates in strict order until the
/// sender closes and the last pending update has been emitted.
pub(crate) async fn run_dep_progress_relay<F, Fut>(
    mut rx: tokio::sync::watch::Receiver<Option<DepProgressUpdate>>,
    mut emit: F,
) where
    F: FnMut(DepProgressUpdate) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    while rx.changed().await.is_ok() {
        let update = rx.borrow_and_update().clone();
        if let Some(update) = update {
            emit(update).await;
        }
    }
}

/// Runs a dependency job alongside a single serialized progress relay and waits
/// for all progress signals to drain before emitting the terminal completion.
pub(crate) async fn run_dep_job_lifecycle<JobFut, T, EmitProgress, PFut, EmitFinished, FFut>(
    progress_rx: tokio::sync::watch::Receiver<Option<DepProgressUpdate>>,
    job: JobFut,
    emit_progress: EmitProgress,
    emit_finished: EmitFinished,
) where
    JobFut: std::future::Future<Output = T>,
    EmitProgress: FnMut(DepProgressUpdate) -> PFut + Send + 'static,
    PFut: std::future::Future<Output = ()> + Send + 'static,
    EmitFinished: FnOnce(T) -> FFut,
    FFut: std::future::Future<Output = ()>,
{
    let relay = tokio::spawn(run_dep_progress_relay(progress_rx, emit_progress));
    let result = job.await;
    let _ = relay.await;
    emit_finished(result).await;
}

/// Forwards coalesced prefix-program snapshots from `rx` through `emit`,
/// notifying `idle` whenever no prefix program is running.
pub(crate) async fn run_programs_relay<F, Fut>(
    mut rx: tokio::sync::watch::Receiver<Vec<leyen_core::launch::PrefixProgram>>,
    idle: &tokio::sync::Notify,
    mut emit: F,
) where
    F: FnMut(Vec<leyen_ipc::PrefixProgram>) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    while rx.changed().await.is_ok() {
        let programs = rx.borrow_and_update().clone();
        if programs.is_empty() {
            idle.notify_one();
        }
        emit(map_programs(programs)).await;
    }
}

/// Wires the engine's publish/log hooks to D-Bus signals.
pub(crate) fn install_listeners(connection: &Connection, library_ids: LibraryIdCache) {
    // SessionsChanged: watch keeps only the latest snapshot in O(1) memory;
    // map + emit changed snapshots on the bus.
    let (sessions_tx, sessions_rx) =
        tokio::sync::watch::channel(Vec::<leyen_core::launch::RunningGameSnapshot>::new());
    leyen_core::launch::set_sessions_listener(move |snaps| {
        let _ = sessions_tx.send(snaps);
    });
    let conn = connection.clone();
    spawn_supervised("sessions-relay", async move {
        run_sessions_relay(sessions_rx, library_ids, idle_notify(), |mapped| {
            let conn = conn.clone();
            async move {
                if let Err(e) = conn
                    .emit_signal(
                        Option::<&str>::None,
                        OBJECT_PATH,
                        INTERFACE,
                        "SessionsChanged",
                        &(mapped,),
                    )
                    .await
                {
                    warn!("leyend: failed to emit SessionsChanged: {e}");
                }
            }
        })
        .await;
    });

    // PrefixProgramsChanged: watch keeps only the latest snapshot in O(1) memory.
    let (programs_tx, programs_rx) =
        tokio::sync::watch::channel(Vec::<leyen_core::launch::PrefixProgram>::new());
    leyen_core::prefix_tool::set_programs_listener(move |programs| {
        let _ = programs_tx.send(programs);
    });
    let conn = connection.clone();
    spawn_supervised("programs-relay", async move {
        run_programs_relay(programs_rx, idle_notify(), |mapped| {
            let conn = conn.clone();
            async move {
                if let Err(e) = conn
                    .emit_signal(
                        Option::<&str>::None,
                        OBJECT_PATH,
                        INTERFACE,
                        "PrefixProgramsChanged",
                        &(mapped,),
                    )
                    .await
                {
                    warn!("leyend: failed to emit PrefixProgramsChanged: {e}");
                }
            }
        })
        .await;
    });

    // LogsAppended: coalesce the per-line notifications (watch keeps only the
    // latest total) and throttle emissions.
    let (logs_tx, mut logs_rx) = tokio::sync::watch::channel(0u64);
    leyen_core::logging::set_logs_appended_listener(move |total| {
        let _ = logs_tx.send(total);
    });
    let conn = connection.clone();
    spawn_supervised("logs-relay", async move {
        while logs_rx.changed().await.is_ok() {
            tokio::time::sleep(Duration::from_millis(150)).await;
            let total = *logs_rx.borrow_and_update();
            if let Err(e) = conn
                .emit_signal(
                    Option::<&str>::None,
                    OBJECT_PATH,
                    INTERFACE,
                    "LogsAppended",
                    &(total,),
                )
                .await
            {
                warn!("leyend: failed to emit LogsAppended: {e}");
            }
        }
    });
}

/// Emits `RuntimeStatus` whenever umu/winetricks readiness changes, waiting on
/// download completion notifications instead of polling PATH in a loop.
pub(crate) fn spawn_runtime_status_watcher(connection: Connection) {
    spawn_supervised("runtime-status-watcher", async move {
        let mut last: Option<RuntimeReadiness> = None;
        loop {
            let notified = leyen_core::runtime::umu::runtime_status_notify().notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            let now = current_runtime_readiness().await;
            let changed = match last {
                Some(prev) => {
                    prev.umu_ready != now.umu_ready || prev.winetricks_ready != now.winetricks_ready
                }
                None => true,
            };
            if changed {
                if let Err(e) = connection
                    .emit_signal(
                        Option::<&str>::None,
                        OBJECT_PATH,
                        INTERFACE,
                        "RuntimeStatus",
                        &(now.umu_ready, now.winetricks_ready),
                    )
                    .await
                {
                    warn!("leyend: failed to emit RuntimeStatus: {e}");
                }
                last = Some(now);
            }
            if (now.umu_ready && now.winetricks_ready)
                || !leyen_core::runtime::umu::downloads_in_progress()
            {
                return;
            }
            notified.await;
        }
    });
}

pub(crate) async fn run_idle_exit_loop(
    timeout: Duration,
    notify: &tokio::sync::Notify,
    shutdown: &tokio::sync::Notify,
    mut is_busy: impl FnMut() -> bool,
    mut idle_elapsed: impl FnMut() -> Duration,
) {
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if is_busy() {
            notified.await;
            continue;
        }
        let idle = idle_elapsed();
        let Some(remaining) = timeout.checked_sub(idle) else {
            info!("leyend: idle for {}s, exiting", idle.as_secs());
            shutdown.notify_one();
            return;
        };
        if remaining.is_zero() {
            info!("leyend: idle for {}s, exiting", idle.as_secs());
            shutdown.notify_one();
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(remaining) => {}
            _ = notified => {}
        }
    }
}

/// Requests shutdown when no game runs, no work is in flight and no request
/// has arrived for `IDLE_EXIT_SECONDS`. Parks on `idle_notify()` while busy and
/// sleeps directly to the deadline when idle so there are zero periodic wakeups.
pub(crate) fn spawn_idle_exit(
    last_activity: Arc<Mutex<Instant>>,
    shutdown: Arc<tokio::sync::Notify>,
) {
    spawn_supervised("idle-exit", async move {
        run_idle_exit_loop(
            Duration::from_secs(IDLE_EXIT_SECONDS),
            idle_notify(),
            &shutdown,
            || {
                leyen_core::launch::is_any_game_running()
                    || leyen_core::prefix_tool::any_running()
                    || ACTIVE_WORK.load(Ordering::SeqCst) > 0
            },
            || {
                last_activity
                    .lock()
                    .map(|t| t.elapsed())
                    .unwrap_or_default()
            },
        )
        .await;
    });
}
