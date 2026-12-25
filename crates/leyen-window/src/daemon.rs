//! The bridge to the daemon. The window's loop runs no tokio: a dedicated thread
//! runs a current-thread tokio runtime that owns the `zbus::Connection` and
//! `LeyenProxy`. Commands flow from the loop to that thread over a channel with a
//! per-call response channel; daemon signals come back as [`DaemonEvent`]s, which
//! the app follows as a subscription. Local-only work (file reads, icon
//! extraction, desktop entries) runs on the loop's pool for blocking work, never
//! on tokio.

mod signals;

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use futures_util::StreamExt;
use zbus::Connection;

use signals::spawn_signal_forwarders;

use leyen_ipc::{
    DepJob, LeyenProxy, LogEntry, PrefixProgram, RunningGameSnapshot, RuntimeReadiness,
};
use leyen_model::library::read_library_from_disk;
use leyen_model::models::{GlobalSettings, LibraryItem};
use leyen_model::tr;

use crate::error::DaemonError;

type Reply<T> = async_channel::Sender<T>;

/// Commands sent from the window's loop to the zbus thread. Replies carry the
/// daemon's failure reason — a D-Bus error must reach the user as an error,
/// never silently become a defaulted value.
enum DaemonCommand {
    Launch(String, Reply<Result<(), DaemonError>>),
    Stop(String, Reply<Result<bool, DaemonError>>),
    GetRunning(Reply<Result<Vec<RunningGameSnapshot>, DaemonError>>),
    GetRuntime(Reply<Result<RuntimeReadiness, DaemonError>>),
    GetLogs(u64, Reply<Result<(u64, Vec<LogEntry>), DaemonError>>),
    ClearLogs(Reply<Result<(), DaemonError>>),
    SaveLibrary(Vec<u8>, Reply<Result<(), DaemonError>>),
    ReloadSettings(Reply<Result<(), DaemonError>>),
    InstallDep {
        prefix: String,
        dep_id: String,
        proton: String,
        reply: Reply<Result<String, DaemonError>>,
    },
    UninstallDep {
        prefix: String,
        dep_id: String,
        proton: String,
        reply: Reply<Result<String, DaemonError>>,
    },
    CancelDep(String, Reply<Result<bool, DaemonError>>),
    RunInPrefix {
        prefix: String,
        proton: String,
        program: String,
        reply: Reply<Result<(), DaemonError>>,
    },
    GetPrograms(Reply<Result<Vec<PrefixProgram>, DaemonError>>),
    GetDepJobs(Reply<Result<Vec<DepJob>, DaemonError>>),
    StopProgram(String, Reply<Result<bool, DaemonError>>),
}

/// Daemon signals forwarded to the window's loop.
#[derive(Debug, Clone)]
pub enum DaemonEvent {
    SessionsChanged(Vec<RunningGameSnapshot>),
    LogsAppended,
    DepProgress {
        job_id: String,
        msg: String,
    },
    DepFinished {
        job_id: String,
        success: bool,
        message: String,
    },
    RuntimeStatus {
        umu_ready: bool,
        winetricks_ready: bool,
    },
    LibraryChanged,
    /// The programs running in prefixes.
    PrefixProgramsChanged(Vec<PrefixProgram>),
    /// A fresh daemon instance took over the bus name (idle-exit restart or
    /// crash recovery): client-side state (library version, running set,
    /// runtime status, log offsets) must resync.
    DaemonRestarted,
    /// A daemon operation failed; the string is the user-facing reason.
    Error(String),
}

static CMD_TX: OnceLock<async_channel::Sender<DaemonCommand>> = OnceLock::new();
static EVENTS: OnceLock<async_channel::Receiver<DaemonEvent>> = OnceLock::new();
/// The daemon's current library version (the `SaveLibrary` optimistic-
/// concurrency base). Updated by `LibraryChanged`, on connect and on daemon
/// restart; owned by the zbus thread.
static LIBRARY_VERSION: AtomicU64 = AtomicU64::new(1);

/// Timeout for read-only daemon queries.
const QUERY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// Timeout for state-changing daemon calls (launch can do real work inline).
const ACTION_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
/// Bounds queued UI-to-daemon commands so a stalled or reconnecting bridge
/// cannot grow memory unboundedly while leaving headroom for interactive bursts.
const CMD_CHANNEL_CAP: usize = 64;
/// Bounds daemon-to-UI signal events; high-rate signal streams already coalesce
/// in `leyend`, so 256 events leave headroom without unbounded allocation.
const EVT_CHANNEL_CAP: usize = 256;
/// Caps concurrent D-Bus command handler tasks spawned by the bridge thread so
/// command bursts cannot spawn unbounded tokio tasks while slow actions still
/// run alongside read-only queries.
const MAX_CONCURRENT_COMMANDS: usize = 16;

/// The daemon's error from a failed method call, without the D-Bus error-name
/// noise. The bus's own errors all mean the daemon is out of reach.
fn dbus_error(err: &zbus::Error) -> DaemonError {
    match err {
        zbus::Error::MethodError(name, _, _)
            if name.as_str().starts_with("org.freedesktop.DBus.Error.") =>
        {
            DaemonError::Unreachable
        }
        zbus::Error::MethodError(_, Some(msg), _) => DaemonError::Daemon(msg.clone()),
        // Connection and protocol failures: the details go to the log, which the
        // callers write before this.
        _ => DaemonError::Unreachable,
    }
}

/// Awaits a proxy call with a timeout; failures are logged as warnings, being about
/// the session rather than the program, and returned as the user-facing error. A
/// wedged daemon must never hang a UI reply forever.
async fn bounded<T>(
    what: &str,
    timeout: std::time::Duration,
    fut: impl Future<Output = zbus::Result<T>>,
) -> Result<T, DaemonError> {
    match tokio::time::timeout(timeout, fut).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(e)) => {
            log::warn!("{what} failed: {e}");
            Err(dbus_error(&e))
        }
        Err(_) => {
            log::warn!("{what} timed out after {timeout:?}");
            Err(DaemonError::TimedOut)
        }
    }
}

/// The daemon's signals, as [`start`] receives them. There is one stream: a
/// second receiver would take events from the first.
pub fn events() -> async_channel::Receiver<DaemonEvent> {
    EVENTS
        .get()
        .cloned()
        .unwrap_or_else(|| async_channel::bounded(1).1)
}

struct BridgeChannels {
    cmd_tx: async_channel::Sender<DaemonCommand>,
    cmd_rx: async_channel::Receiver<DaemonCommand>,
    evt_tx: async_channel::Sender<DaemonEvent>,
    evt_rx: async_channel::Receiver<DaemonEvent>,
}

fn bridge_channels() -> BridgeChannels {
    let (cmd_tx, cmd_rx) = async_channel::bounded(CMD_CHANNEL_CAP);
    let (evt_tx, evt_rx) = async_channel::bounded(EVT_CHANNEL_CAP);
    BridgeChannels {
        cmd_tx,
        cmd_rx,
        evt_tx,
        evt_rx,
    }
}

/// Starts the bridge thread, whose events [`events`] gives. Call once at
/// startup, before the window is built.
pub fn start() {
    let BridgeChannels {
        cmd_tx,
        cmd_rx,
        evt_tx,
        evt_rx,
    } = bridge_channels();
    if CMD_TX.set(cmd_tx).is_err() || EVENTS.set(evt_rx).is_err() {
        return;
    }

    std::thread::Builder::new()
        .name("leyen-zbus".to_string())
        .spawn(move || {
            let rt = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(rt) => rt,
                Err(e) => {
                    log::error!("zbus thread: failed to build runtime: {e}");
                    return;
                }
            };
            rt.block_on(bridge_main(cmd_rx, evt_tx));
        })
        .expect("failed to spawn zbus bridge thread");
}

async fn bridge_main(
    cmd_rx: async_channel::Receiver<DaemonCommand>,
    evt_tx: async_channel::Sender<DaemonEvent>,
) {
    // Retry with backoff instead of dying: an early return here used to drop
    // `cmd_rx`, silently turning every later daemon call into a no-op default.
    // Commands queue while we reconnect.
    let mut backoff = std::time::Duration::from_secs(1);
    let mut reported = false;
    let (connection, proxy) = loop {
        match Connection::session().await {
            Ok(connection) => match LeyenProxy::new(&connection).await {
                Ok(proxy) => break (connection, proxy),
                Err(e) => log::warn!("zbus thread: failed to build proxy: {e}"),
            },
            Err(e) => log::warn!("zbus thread: failed to connect to session bus: {e}"),
        }
        if !reported {
            reported = true;
            let _ = evt_tx
                .send(DaemonEvent::Error(tr!("session-bus-unavailable")))
                .await;
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(std::time::Duration::from_secs(30));
    };

    // Subscribe first, then adopt the version: a LibraryChanged emitted between
    // the two would otherwise be missed and the next save rejected as stale.
    spawn_signal_forwarders(&proxy, evt_tx.clone());
    spawn_restart_watch(&connection, &proxy, evt_tx.clone());

    // Adopt the daemon's current library version (best-effort; a failure means
    // the daemon isn't up yet — the restart watch resyncs on activation).
    if let Ok(Ok(version)) = tokio::time::timeout(QUERY_TIMEOUT, proxy.get_library_version()).await
    {
        LIBRARY_VERSION.store(version, Ordering::SeqCst);
    }

    dispatch_commands(cmd_rx, MAX_CONCURRENT_COMMANDS, move |cmd| {
        let proxy = proxy.clone();
        let evt_tx = evt_tx.clone();
        async move { handle_command(&proxy, &evt_tx, cmd).await }
    })
    .await;
}

async fn dispatch_commands<C, F, Fut>(
    cmd_rx: async_channel::Receiver<C>,
    max_concurrent: usize,
    handler: F,
) where
    C: Send + 'static,
    F: Fn(C) -> Fut + Send + Sync + 'static,
    Fut: Future<Output = ()> + Send + 'static,
{
    let permits = Arc::new(tokio::sync::Semaphore::new(max_concurrent));
    let handler = Arc::new(handler);
    loop {
        let Ok(permit) = Arc::clone(&permits).acquire_owned().await else {
            break;
        };
        let Ok(cmd) = cmd_rx.recv().await else {
            break;
        };
        let handler = Arc::clone(&handler);
        // Handle concurrently up to `max_concurrent` so slow calls do not stall
        // others without allowing unbounded task spawns.
        tokio::spawn(async move {
            let _permit = permit;
            handler(cmd).await;
        });
    }
}

/// Watches `NameOwnerChanged` for the daemon's well-known name. The zbus signal
/// streams themselves survive a daemon restart (the bus matches on the
/// well-known name and zbus tracks the owner), but client-side *state* — the
/// library version, the running set, log offsets — must resync against the
/// fresh instance.
fn spawn_restart_watch(
    connection: &Connection,
    proxy: &LeyenProxy<'static>,
    evt_tx: async_channel::Sender<DaemonEvent>,
) {
    let connection = connection.clone();
    let proxy = proxy.clone();
    tokio::spawn(async move {
        let dbus = match zbus::fdo::DBusProxy::new(&connection).await {
            Ok(p) => p,
            Err(e) => {
                log::warn!("zbus thread: failed to build DBus proxy for restart watch: {e}");
                return;
            }
        };
        let mut stream = match dbus
            .receive_name_owner_changed_with_args(&[(0, leyen_ipc::BUS_NAME)])
            .await
        {
            Ok(s) => s,
            Err(e) => {
                log::warn!("zbus thread: failed to watch daemon name owner: {e}");
                return;
            }
        };
        while let Some(signal) = stream.next().await {
            let Ok(args) = signal.args() else { continue };
            if args.new_owner().is_none() {
                // The daemon is gone (idle-exit or crash). It only emits
                // SessionsChanged while alive, so publish the empty set
                // ourselves: a hidden main window waiting for "last game
                // ended" would otherwise never close, and the close-to-tray
                // gate would keep hiding the window. A crashed daemon's
                // scopes are re-adopted on activation, which republishes.
                let _ = evt_tx.send(DaemonEvent::SessionsChanged(Vec::new())).await;
                continue;
            }
            // The fresh instance may still be starting; retry the version
            // fetch briefly. A silently-missed resync would make every
            // subsequent SaveLibrary fail stale until manual recovery.
            let mut synced = false;
            for _ in 0..3 {
                if let Ok(Ok(version)) =
                    tokio::time::timeout(QUERY_TIMEOUT, proxy.get_library_version()).await
                {
                    LIBRARY_VERSION.store(version, Ordering::SeqCst);
                    synced = true;
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            }
            if !synced {
                log::warn!(
                    "daemon restarted but the library version resync failed; \
                     the next save may be rejected as stale"
                );
            }
            let _ = evt_tx.send(DaemonEvent::DaemonRestarted).await;
        }
    });
}

async fn handle_command(
    proxy: &LeyenProxy<'_>,
    evt_tx: &async_channel::Sender<DaemonEvent>,
    cmd: DaemonCommand,
) {
    match cmd {
        DaemonCommand::Launch(id, reply) => {
            let result = bounded("LaunchGame", ACTION_TIMEOUT, proxy.launch_game(&id)).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::Stop(id, reply) => {
            let result = bounded("StopGame", ACTION_TIMEOUT, proxy.stop_game(&id)).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::GetRunning(reply) => {
            let result = bounded("GetRunningGames", QUERY_TIMEOUT, proxy.get_running_games()).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::GetRuntime(reply) => {
            let result = bounded(
                "GetRuntimeStatus",
                QUERY_TIMEOUT,
                proxy.get_runtime_status(),
            )
            .await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::GetLogs(offset, reply) => {
            let result = bounded("GetLogs", QUERY_TIMEOUT, proxy.get_logs(offset)).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::ClearLogs(reply) => {
            let result = bounded("ClearLogs", QUERY_TIMEOUT, proxy.clear_logs()).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::SaveLibrary(bytes, reply) => {
            let result = save_library_versioned(proxy, evt_tx, bytes).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::ReloadSettings(reply) => {
            let result = bounded("ReloadSettings", QUERY_TIMEOUT, proxy.reload_settings()).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::InstallDep {
            prefix,
            dep_id,
            proton,
            reply,
        } => {
            let result = bounded(
                "InstallDep",
                ACTION_TIMEOUT,
                proxy.install_dep(&prefix, &dep_id, &proton),
            )
            .await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::UninstallDep {
            prefix,
            dep_id,
            proton,
            reply,
        } => {
            let result = bounded(
                "UninstallDep",
                ACTION_TIMEOUT,
                proxy.uninstall_dep(&prefix, &dep_id, &proton),
            )
            .await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::CancelDep(job, reply) => {
            let result = bounded("CancelDep", QUERY_TIMEOUT, proxy.cancel_dep(&job)).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::RunInPrefix {
            prefix,
            proton,
            program,
            reply,
        } => {
            let result = bounded(
                "RunInPrefix",
                ACTION_TIMEOUT,
                proxy.run_in_prefix(&prefix, &proton, &program),
            )
            .await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::GetPrograms(reply) => {
            let result = bounded(
                "GetPrefixPrograms",
                QUERY_TIMEOUT,
                proxy.get_prefix_programs(),
            )
            .await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::GetDepJobs(reply) => {
            let result = bounded("GetDepJobs", QUERY_TIMEOUT, proxy.get_dep_jobs()).await;
            let _ = reply.send(result).await;
        }
        DaemonCommand::StopProgram(unit, reply) => {
            let result = bounded(
                "StopPrefixProgram",
                ACTION_TIMEOUT,
                proxy.stop_prefix_program(&unit),
            )
            .await;
            let _ = reply.send(result).await;
        }
    }
}

/// `SaveLibrary` with the optimistic-concurrency version. On a stale-version
/// rejection the library changed under us (another client saved): adopt the
/// daemon's current version, nudge the UI to reload, and surface the error so
/// the user can redo the edit against fresh state.
async fn save_library_versioned(
    proxy: &LeyenProxy<'_>,
    evt_tx: &async_channel::Sender<DaemonEvent>,
    bytes: Vec<u8>,
) -> Result<(), DaemonError> {
    // Ask the daemon for its version first. This call is what activates a
    // daemon that idle-exited, and a fresh instance restarts its counter: a
    // save built against the old counter would always be rejected as stale.
    // A version *lower* than ours can only mean a restart, so adopt it; a
    // higher one means a missed LibraryChanged and the stale path below is
    // the right answer.
    let mut base_version = LIBRARY_VERSION.load(Ordering::SeqCst);
    if let Ok(Ok(current)) = tokio::time::timeout(QUERY_TIMEOUT, proxy.get_library_version()).await
        && current < base_version
    {
        LIBRARY_VERSION.store(current, Ordering::SeqCst);
        base_version = current;
    }
    match tokio::time::timeout(ACTION_TIMEOUT, proxy.save_library(bytes, base_version)).await {
        Ok(Ok(new_version)) => {
            LIBRARY_VERSION.store(new_version, Ordering::SeqCst);
            Ok(())
        }
        Ok(Err(e)) => {
            log::warn!("SaveLibrary failed: {e}");
            if let zbus::Error::MethodError(name, _, _) = &e
                && name.as_str() == "io.github.sachesi.leyen.Error.StaleLibraryVersion"
            {
                match tokio::time::timeout(QUERY_TIMEOUT, proxy.get_library_version()).await {
                    Ok(Ok(version)) => LIBRARY_VERSION.store(version, Ordering::SeqCst),
                    _ => log::warn!(
                        "library version refetch after a stale save failed; \
                         the next save may be rejected as stale again"
                    ),
                }
                // Reload the UI from disk regardless — its model is stale
                // either way.
                let _ = evt_tx.send(DaemonEvent::LibraryChanged).await;
            }
            Err(dbus_error(&e))
        }
        Err(_) => {
            log::warn!("SaveLibrary timed out after {ACTION_TIMEOUT:?}");
            Err(DaemonError::TimedOut)
        }
    }
}

/// Upper bound on any bridge round-trip as seen from the UI. The bridge's
/// own per-call timeouts are shorter; this covers the bridge being mid-
/// reconnect (commands queue) so a spinner can never wait forever.
const CALL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(90);

async fn call_with_tx<T: Send + 'static>(
    cmd_tx: &async_channel::Sender<DaemonCommand>,
    make: impl FnOnce(Reply<T>) -> DaemonCommand,
) -> Option<T> {
    let (tx, rx) = async_channel::bounded(1);
    cmd_tx.send(make(tx)).await.ok()?;
    rx.recv().await.ok()
}

async fn call<T: Send + 'static>(make: impl FnOnce(Reply<T>) -> DaemonCommand) -> Option<T> {
    let cmd_tx = CMD_TX.get()?;
    meridian_loop::within(CALL_TIMEOUT, call_with_tx(cmd_tx, make))
        .await
        .flatten()
}

// ── Loop-side API ───────────────────────────────────────────────────────────

/// Reads `games.toml` directly (read-only) off the loop.
pub async fn load_library() -> Result<Vec<LibraryItem>, DaemonError> {
    off_loop(|| read_library_from_disk().map_err(|e| DaemonError::Library(e.to_string())))
        .await
        .unwrap_or(Err(DaemonError::BackgroundTaskFailed))
}

/// Reads settings directly (read-only). Settings are client-written.
pub async fn load_settings() -> GlobalSettings {
    off_loop(leyen_model::settings::load_settings)
        .await
        .unwrap_or_default()
}

/// Persists settings directly (client owns settings.toml), then tells the
/// daemon to re-read them so daemon-side settings (log gating) apply at once
/// instead of on its next restart.
pub async fn save_settings(settings: GlobalSettings) {
    let _ = off_loop(move || leyen_model::settings::save_settings(&settings)).await;
    // A failure is logged by the call itself.
    let _ = call(DaemonCommand::ReloadSettings).await;
}

/// Persists the library via the daemon (the only library writer). An `Err`
/// carries the user-facing reason; a stale-version rejection has already
/// triggered a UI reload by the time it surfaces here.
pub async fn save_library(items: Vec<LibraryItem>) -> Result<(), DaemonError> {
    let bytes = match leyen_model::library::serialize_library(&items) {
        Ok(text) => text.into_bytes(),
        Err(e) => {
            log::error!("save_library: serialize failed: {e}");
            return Err(DaemonError::Library(e.to_string()));
        }
    };
    call(|tx| DaemonCommand::SaveLibrary(bytes, tx))
        .await
        .unwrap_or_else(|| Err(bridge_down_error()))
}

pub async fn launch_game(leyen_id: &str) -> Result<(), DaemonError> {
    call(|tx| DaemonCommand::Launch(leyen_id.to_string(), tx))
        .await
        .unwrap_or_else(|| Err(bridge_down_error()))
}

/// The programs running in prefixes; empty when the daemon does not answer.
pub async fn prefix_programs() -> Vec<PrefixProgram> {
    call(DaemonCommand::GetPrograms)
        .await
        .and_then(Result::ok)
        .unwrap_or_default()
}

pub async fn stop_prefix_program(unit: &str) -> Result<bool, DaemonError> {
    call(|tx| DaemonCommand::StopProgram(unit.to_string(), tx))
        .await
        .unwrap_or_else(|| Err(bridge_down_error()))
}

pub async fn stop_game(leyen_id: &str) -> Result<bool, DaemonError> {
    call(|tx| DaemonCommand::Stop(leyen_id.to_string(), tx))
        .await
        .unwrap_or_else(|| Err(bridge_down_error()))
}

pub async fn running_games_snapshot() -> Vec<RunningGameSnapshot> {
    call(DaemonCommand::GetRunning)
        .await
        .and_then(Result::ok)
        .unwrap_or_default()
}

/// What the daemon says about umu-launcher and winetricks, or `None` when it does not
/// answer: that is not the same as "still downloading".
pub async fn get_runtime_status() -> Option<RuntimeReadiness> {
    call(DaemonCommand::GetRuntime).await.and_then(Result::ok)
}

pub async fn get_logs(since_offset: u64) -> (u64, Vec<LogEntry>) {
    call(|tx| DaemonCommand::GetLogs(since_offset, tx))
        .await
        .and_then(Result::ok)
        .unwrap_or((since_offset, Vec::new()))
}

pub async fn clear_logs() {
    let _ = call(DaemonCommand::ClearLogs).await;
}

pub async fn install_dep(prefix: &str, dep_id: &str, proton: &str) -> Result<String, DaemonError> {
    call(|reply| DaemonCommand::InstallDep {
        prefix: prefix.to_string(),
        dep_id: dep_id.to_string(),
        proton: proton.to_string(),
        reply,
    })
    .await
    .unwrap_or_else(|| Err(bridge_down_error()))
}

pub async fn uninstall_dep(
    prefix: &str,
    dep_id: &str,
    proton: &str,
) -> Result<String, DaemonError> {
    call(|reply| DaemonCommand::UninstallDep {
        prefix: prefix.to_string(),
        dep_id: dep_id.to_string(),
        proton: proton.to_string(),
        reply,
    })
    .await
    .unwrap_or_else(|| Err(bridge_down_error()))
}

/// The dependency jobs in progress; empty when the daemon does not answer.
pub async fn dep_jobs() -> Vec<DepJob> {
    call(DaemonCommand::GetDepJobs)
        .await
        .and_then(Result::ok)
        .unwrap_or_default()
}

pub async fn cancel_dep(job_id: &str) -> bool {
    call(|tx| DaemonCommand::CancelDep(job_id.to_string(), tx))
        .await
        .and_then(Result::ok)
        .unwrap_or(false)
}

/// Starts `program` (`winecfg`, `regedit` or the path of a file) in `prefix`
/// through the daemon, which tracks it until everything it started has ended.
pub async fn run_in_prefix(prefix: &str, proton: &str, program: &str) -> Result<(), DaemonError> {
    call(|reply| DaemonCommand::RunInPrefix {
        prefix: prefix.to_string(),
        proton: proton.to_string(),
        program: program.to_string(),
        reply,
    })
    .await
    .unwrap_or_else(|| Err(bridge_down_error()))
}

/// The error every action call collapses to when the bridge itself is gone
/// (no command channel / reply dropped) rather than the daemon failing.
fn bridge_down_error() -> DaemonError {
    log::warn!("daemon bridge unavailable: command could not be delivered");
    DaemonError::Unreachable
}

/// Identity of a running set for change detection: which games, which
/// launches. Excludes `tracked_pid_count`, which flutters every monitor tick.
pub fn sessions_identity(sessions: &[RunningGameSnapshot]) -> Vec<(String, u64, u64)> {
    let mut key: Vec<_> = sessions
        .iter()
        .map(|s| (s.game_id.clone(), s.pid, s.started_at_epoch_seconds))
        .collect();
    key.sort();
    key
}

/// Runs `f` on the loop's pool for blocking work and awaits the result. Used
/// for local blocking work (file reads, icon extraction, desktop entries) since
/// the loop runs no tokio. A library refresh sends one of these per icon, so
/// they share the pool rather than start a thread each.
///
/// A panicking `f` is caught and logged. On panic this returns `None`; callers
/// must degrade gracefully instead of unwrapping.
pub async fn off_loop<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    match meridian_loop::off_thread(f).await {
        Ok(value) => Some(value),
        Err(payload) => {
            let msg = payload
                .downcast_ref::<&str>()
                .map(|s| s.to_string())
                .or_else(|| payload.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_string());
            log::error!("off_loop: blocking task panicked: {msg}");
            None
        }
    }
}

#[cfg(test)]
mod tests;
