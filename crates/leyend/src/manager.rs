use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Instant;

use log::{info, warn};
use zbus::Connection;

use leyen_ipc::{INTERFACE, OBJECT_PATH, RuntimeReadiness};
use leyen_model::library::find_game_by_leyen_id;

use crate::{
    ActivityGuard, LAUNCHES_IN_FLIGHT, LaunchGuard, LibraryIdCache, current_runtime_readiness,
    idle_notify, library_id_map, map_programs, map_snapshots,
};

/// Max size of a `SaveLibrary` TOML payload over D-Bus (8 MiB, far beyond any
/// real library while preventing unbounded allocation before parsing).
pub(crate) const MAX_LIBRARY_PAYLOAD_BYTES: usize = 8 * 1024 * 1024;

/// Max concurrent dependency jobs (`dep_jobs` entries). Generous for real
/// multi-prefix use, but stops a buggy/looping client from spawning unbounded
/// curl/umu-run children by varying `prefix`.
const MAX_DEP_JOBS: usize = 4;

pub(crate) fn validate_library_payload_size(len: usize) -> Result<(), leyen_ipc::Error> {
    if len > MAX_LIBRARY_PAYLOAD_BYTES {
        return Err(leyen_ipc::Error::Failed(format!(
            "Library payload too large ({len} bytes, max {MAX_LIBRARY_PAYLOAD_BYTES})"
        )));
    }
    Ok(())
}

/// Fail closed on a poisoned `dep_jobs` lock: proceeding blind could let a
/// launch and a dependency job overlap — the corruption the lock prevents.
/// Logs why a dependency job was not started, which the caller only shows.
fn dep_job_refused(prefix: &str, dep_id: &str, reason: String) -> leyen_ipc::Error {
    warn!("[dep:{dep_id}] refused for '{prefix}': {reason}");
    leyen_ipc::Error::Failed(reason)
}

fn poisoned_lock_error() -> leyen_ipc::Error {
    leyen_ipc::Error::Failed("Internal state lock poisoned; restart the daemon".to_string())
}

/// A dependency job in progress, by its id.
pub(crate) struct DepJob {
    pub(crate) cancel: Arc<AtomicBool>,
    prefix: String,
    dep_id: String,
    install: bool,
}

pub(crate) type DepJobs = Arc<Mutex<HashMap<String, DepJob>>>;

#[derive(Clone)]
pub(crate) struct Manager {
    /// Tokio runtime entered on D-Bus method polls because `zbus` runs its
    /// object server on `zruntime` so the GUI binary does not unify `zbus/tokio`.
    pub(crate) rt: tokio::runtime::Handle,
    pub(crate) conn: Arc<OnceLock<Connection>>,
    pub(crate) dep_jobs: DepJobs,
    pub(crate) last_activity: Arc<Mutex<Instant>>,
    /// Bumped on every successful `SaveLibrary`; the optimistic-concurrency
    /// token clients pass back as `base_version`. Session-scoped.
    pub(crate) library_version: Arc<AtomicU64>,
    /// Serializes `SaveLibrary` bodies so the version check, the write and the
    /// version bump are atomic against concurrent saves.
    pub(crate) save_lock: Arc<tokio::sync::Mutex<()>>,
    /// Cached `game.id -> game.leyen_id` map refreshed on `SaveLibrary`.
    pub(crate) library_ids: LibraryIdCache,
    /// True once the games, programs and dependency jobs an earlier daemon left
    /// running have been taken over. The name is owned and calls arrive before
    /// that; until then nothing knows a game is running.
    pub(crate) recovered: tokio::sync::watch::Receiver<bool>,
}

impl Manager {
    pub(crate) async fn on_tokio<F: std::future::Future>(&self, future: F) -> F::Output {
        let mut future = std::pin::pin!(future);
        std::future::poll_fn(|cx| {
            let _guard = self.rt.enter();
            future.as_mut().poll(cx)
        })
        .await
    }

    fn touch(&self) {
        if let Ok(mut t) = self.last_activity.lock() {
            *t = Instant::now();
        }
        idle_notify().notify_one();
    }

    fn connection(&self) -> Option<Connection> {
        self.conn.get().cloned()
    }

    async fn wait_recovered(&self) {
        let _ = self
            .recovered
            .clone()
            .wait_for(|recovered| *recovered)
            .await;
    }

    /// Spawns a dependency install/uninstall job: progress → `DepProgress`,
    /// terminal result → `DepFinished`.
    #[allow(clippy::too_many_arguments)]
    fn spawn_dep_job(
        &self,
        conn: Connection,
        job_id: String,
        prefix: &str,
        dep_id: &str,
        proton_path: &str,
        cancel: Arc<AtomicBool>,
        install: bool,
    ) {
        let prefix = prefix.to_string();
        let dep_id = dep_id.to_string();
        let proton_path = proton_path.to_string();
        let jobs = self.dep_jobs.clone();
        // Hold a work token for the job's lifetime: a multi-minute winetricks
        // install must keep the idle-exit at bay even with no game running.
        let work = ActivityGuard::new();

        // Progress callback emits DepProgress. Called on the tokio runtime.
        let progress_ctx = Arc::new((conn.clone(), job_id.clone(), prefix.clone(), dep_id.clone()));
        let rt = self.rt.clone();
        let on_progress = move |step: usize, total: usize, msg: String| {
            let ctx = progress_ctx.clone();
            let fraction = if total > 0 {
                step as f64 / total as f64
            } else {
                0.0
            };
            rt.spawn(async move {
                let (conn, job_id, prefix, dep_id) = (&ctx.0, &ctx.1, &ctx.2, &ctx.3);
                if let Err(e) =
                    emit_dep_progress(conn, job_id, prefix, dep_id, "running", fraction, &msg).await
                {
                    warn!("leyend: failed to emit DepProgress: {e}");
                }
            });
        };

        self.rt.spawn(async move {
            let _work = work;
            let mut job_guard = DepJobGuard::new(jobs, job_id.clone());
            let result = if install {
                leyen_core::deps::install_dep(&dep_id, &prefix, &proton_path, cancel, on_progress)
                    .await
            } else {
                leyen_core::deps::uninstall_dep(&dep_id, &prefix, &proton_path, cancel, on_progress)
                    .await
            };
            job_guard.finish();
            drop(job_guard);
            let (success, message) = match result {
                Ok(note) => (true, note.unwrap_or_default()),
                Err(e) => {
                    let job = if install { "install" } else { "removal" };
                    warn!("[dep:{dep_id}] {job} in '{prefix}' failed: {e}");
                    (false, e)
                }
            };
            if let Err(e) = emit_dep_finished(&conn, &job_id, success, &message).await {
                warn!("leyend: failed to emit DepFinished: {e}");
            }
        });
    }
}

#[zbus::interface(name = "io.github.sachesi.leyen.Manager")]
impl Manager {
    async fn launch_game(&self, leyen_id: &str) -> Result<(), leyen_ipc::Error> {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            self.wait_recovered().await;
            // Dependency jobs mutate prefixes (wineserver, registry); launching a
            // game mid-install would corrupt both. `install_dep` refuses while a
            // game runs or launches — this is the same exclusion in the other
            // direction, made atomic by marking the launch under the same lock.
            let _launch = {
                let jobs = self.dep_jobs.lock().map_err(|_| poisoned_lock_error())?;
                if !jobs.is_empty() {
                    return Err(leyen_ipc::Error::Failed(
                        "A dependency operation is in progress; try again when it finishes"
                            .to_string(),
                    ));
                }
                LaunchGuard::new()
            };
            let library = leyen_core::config::load_library().await.map_err(|e| {
                log::error!("LaunchGame: failed to read the library: {e}");
                leyen_ipc::Error::Failed(format!("Failed to read the game library: {e}"))
            })?;
            let Some((game, _group)) = find_game_by_leyen_id(&library, leyen_id) else {
                log::error!("LaunchGame: no game for leyen_id '{leyen_id}'");
                return Err(leyen_ipc::Error::Failed(format!(
                    "No game with id '{leyen_id}'"
                )));
            };
            let game = game.clone();
            match leyen_core::launch::launch_game_headless(&game).await {
                Ok(_) => Ok(()),
                Err(e) => {
                    log::error!(
                        target: &format!("game:{}", game.id),
                        "Launch of '{}' ({leyen_id}) failed: {e}",
                        game.title
                    );
                    Err(leyen_ipc::Error::Failed(e.to_string()))
                }
            }
        })
        .await
    }

    async fn stop_game(&self, leyen_id: &str) -> Result<bool, leyen_ipc::Error> {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            self.wait_recovered().await;
            let library = leyen_core::config::load_library().await.map_err(|e| {
                log::error!("StopGame: failed to read the library: {e}");
                leyen_ipc::Error::Failed(format!("Failed to read the game library: {e}"))
            })?;
            let Some((game, _group)) = find_game_by_leyen_id(&library, leyen_id) else {
                return Ok(false);
            };
            let game_id = game.id.clone();
            leyen_core::launch::stop_game(&game_id)
                .await
                .map_err(|e| leyen_ipc::Error::Failed(e.to_string()))
        })
        .await
    }

    async fn get_running_games(&self) -> Vec<leyen_ipc::RunningGameSnapshot> {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            self.wait_recovered().await;
            map_snapshots(
                leyen_core::launch::running_games_snapshot().await,
                &self.library_ids,
            )
            .await
        })
        .await
    }

    async fn get_runtime_status(&self) -> RuntimeReadiness {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            current_runtime_readiness().await
        })
        .await
    }

    async fn get_logs(&self, since_offset: u64) -> (u64, Vec<leyen_ipc::LogEntry>) {
        let _work = ActivityGuard::new();
        self.touch();
        let (next, entries) = leyen_core::logging::get_logs_since(since_offset);
        let mapped = entries
            .into_iter()
            .map(|e| leyen_ipc::LogEntry {
                timestamp: e.timestamp,
                line: e.line,
                game_id: e.game_id.unwrap_or_default(),
            })
            .collect();
        (next, mapped)
    }

    async fn clear_logs(&self) {
        let _work = ActivityGuard::new();
        self.touch();
        leyen_core::logging::clear_log_buffer();
    }

    async fn save_library(
        &self,
        toml_bytes: Vec<u8>,
        base_version: u64,
        #[zbus(signal_emitter)] emitter: zbus::object_server::SignalEmitter<'_>,
    ) -> Result<u64, leyen_ipc::Error> {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            validate_library_payload_size(toml_bytes.len())?;
            // Serialize saves: version check, write and bump must be atomic
            // against a concurrent SaveLibrary.
            let _save = self.save_lock.lock().await;
            let current = self.library_version.load(Ordering::SeqCst);
            if base_version != current {
                return Err(leyen_ipc::Error::StaleLibraryVersion(format!(
                    "library version is {current}, the save was built against {base_version}; \
                     reload and retry"
                )));
            }
            let items = tokio::task::spawn_blocking(move || {
                let text = String::from_utf8(toml_bytes).map_err(|_| {
                    warn!("SaveLibrary: payload is not valid UTF-8");
                    leyen_ipc::Error::Failed("Library payload is not valid UTF-8".to_string())
                })?;
                toml::from_str::<leyen_model::models::GamesConfig>(&text)
                    .map(|c| c.items)
                    .map_err(|e| {
                        warn!("SaveLibrary: parse failed: {e}");
                        // The message quotes the payload, and a NUL in a D-Bus string
                        // makes the bus drop the daemon's connection.
                        let e = e.to_string().replace('\0', "\u{fffd}");
                        leyen_ipc::Error::Failed(format!("Library payload failed to parse: {e}"))
                    })
            })
            .await
            .map_err(|e| leyen_ipc::Error::Failed(format!("Internal task error: {e}")))??;
            let updated_ids = library_id_map(&items);
            if !leyen_core::config::save_library_merged(items).await {
                return Err(leyen_ipc::Error::Failed(
                    "Failed to persist the library".to_string(),
                ));
            }
            *self.library_ids.write().await = Some(updated_ids);
            let new_version = self.library_version.fetch_add(1, Ordering::SeqCst) + 1;
            if let Err(e) = Manager::library_changed(&emitter, new_version).await {
                warn!("leyend: failed to emit LibraryChanged: {e}");
            }
            Ok(new_version)
        })
        .await
    }

    async fn get_library_version(&self) -> u64 {
        let _work = ActivityGuard::new();
        self.touch();
        self.library_version.load(Ordering::SeqCst)
    }

    async fn reload_settings(&self) {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            let settings = leyen_core::config::load_settings().await;
            leyen_core::logging::apply_log_settings(&settings);
            info!("leyend: settings reloaded");
        })
        .await
    }

    async fn install_dep(
        &self,
        prefix: &str,
        dep_id: &str,
        proton_path: &str,
    ) -> Result<String, leyen_ipc::Error> {
        let _work = ActivityGuard::new();
        self.touch();
        self.wait_recovered().await;
        let Some(conn) = self.connection() else {
            return Err(leyen_ipc::Error::Failed(
                "The daemon is still starting; try again shortly".to_string(),
            ));
        };
        let job_id = uuid::Uuid::new_v4().to_string();
        let cancel = Arc::new(AtomicBool::new(false));
        {
            // Check-and-insert under one lock: `launch_game` checks `dep_jobs`
            // under the same lock, so a launch can't slip in between the
            // running check and the job becoming visible.
            let mut jobs = self.dep_jobs.lock().map_err(|_| poisoned_lock_error())?;
            if leyen_core::prefix_tool::any_running() {
                return Err(dep_job_refused(
                    prefix,
                    dep_id,
                    "Cannot install dependencies while a program runs in a prefix".to_string(),
                ));
            }
            if leyen_core::launch::is_any_game_running()
                || LAUNCHES_IN_FLIGHT.load(Ordering::SeqCst) > 0
            {
                return Err(dep_job_refused(
                    prefix,
                    dep_id,
                    "Cannot install dependencies while a game is running".to_string(),
                ));
            }
            if jobs.len() >= MAX_DEP_JOBS {
                return Err(dep_job_refused(
                    prefix,
                    dep_id,
                    format!("Too many dependency operations in progress (max {MAX_DEP_JOBS})"),
                ));
            }
            jobs.insert(
                job_id.clone(),
                DepJob {
                    cancel: cancel.clone(),
                    prefix: prefix.to_string(),
                    dep_id: dep_id.to_string(),
                    install: true,
                },
            );
        }
        self.spawn_dep_job(
            conn,
            job_id.clone(),
            prefix,
            dep_id,
            proton_path,
            cancel,
            true,
        );
        Ok(job_id)
    }

    async fn uninstall_dep(
        &self,
        prefix: &str,
        dep_id: &str,
        proton_path: &str,
    ) -> Result<String, leyen_ipc::Error> {
        let _work = ActivityGuard::new();
        self.touch();
        self.wait_recovered().await;
        let Some(conn) = self.connection() else {
            return Err(leyen_ipc::Error::Failed(
                "The daemon is still starting; try again shortly".to_string(),
            ));
        };
        let job_id = uuid::Uuid::new_v4().to_string();
        let cancel = Arc::new(AtomicBool::new(false));
        {
            // Same atomic check-and-insert as `install_dep`.
            let mut jobs = self.dep_jobs.lock().map_err(|_| poisoned_lock_error())?;
            if leyen_core::prefix_tool::any_running() {
                return Err(dep_job_refused(
                    prefix,
                    dep_id,
                    "Cannot uninstall dependencies while a program runs in a prefix".to_string(),
                ));
            }
            if leyen_core::launch::is_any_game_running()
                || LAUNCHES_IN_FLIGHT.load(Ordering::SeqCst) > 0
            {
                return Err(dep_job_refused(
                    prefix,
                    dep_id,
                    "Cannot uninstall dependencies while a game is running".to_string(),
                ));
            }
            if jobs.len() >= MAX_DEP_JOBS {
                return Err(dep_job_refused(
                    prefix,
                    dep_id,
                    format!("Too many dependency operations in progress (max {MAX_DEP_JOBS})"),
                ));
            }
            jobs.insert(
                job_id.clone(),
                DepJob {
                    cancel: cancel.clone(),
                    prefix: prefix.to_string(),
                    dep_id: dep_id.to_string(),
                    install: false,
                },
            );
        }
        self.spawn_dep_job(
            conn,
            job_id.clone(),
            prefix,
            dep_id,
            proton_path,
            cancel,
            false,
        );
        Ok(job_id)
    }

    async fn cancel_dep(&self, job_id: &str) -> bool {
        let _work = ActivityGuard::new();
        self.touch();
        if let Ok(jobs) = self.dep_jobs.lock()
            && let Some(job) = jobs.get(job_id)
        {
            job.cancel.store(true, Ordering::Relaxed);
            return true;
        }
        false
    }

    async fn get_dep_jobs(&self) -> Vec<leyen_ipc::DepJob> {
        let _work = ActivityGuard::new();
        self.touch();
        self.dep_jobs
            .lock()
            .map(|jobs| {
                jobs.iter()
                    .map(|(job_id, job)| leyen_ipc::DepJob {
                        job_id: job_id.clone(),
                        prefix: job.prefix.clone(),
                        dep_id: job.dep_id.clone(),
                        install: job.install,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    async fn run_in_prefix(
        &self,
        prefix: &str,
        proton_path: &str,
        program: &str,
    ) -> Result<(), leyen_ipc::Error> {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            self.wait_recovered().await;
            // Same exclusion as a launch: no dependency job may be changing the
            // prefix, and none may start until the program is registered.
            let _launch = {
                let jobs = self.dep_jobs.lock().map_err(|_| poisoned_lock_error())?;
                if !jobs.is_empty() {
                    return Err(leyen_ipc::Error::Failed(
                        "A dependency operation is in progress; try again when it finishes"
                            .to_string(),
                    ));
                }
                // A launch not yet registered as running is not seen below.
                if LAUNCHES_IN_FLIGHT.load(Ordering::SeqCst) > 0 {
                    return Err(leyen_ipc::Error::Failed(
                        "Cannot run a program in a prefix while a game is running".to_string(),
                    ));
                }
                LaunchGuard::new()
            };
            if leyen_core::launch::is_any_game_running() {
                return Err(leyen_ipc::Error::Failed(
                    "Cannot run a program in a prefix while a game is running".to_string(),
                ));
            }
            leyen_core::prefix_tool::run_in_prefix(program, prefix, proton_path)
                .await
                .map_err(|e| {
                    warn!("RunInPrefix '{program}' in '{prefix}' failed: {e}");
                    leyen_ipc::Error::Failed(e)
                })
        })
        .await
    }

    async fn get_dep_status(&self, prefix: &str) -> Result<leyen_ipc::DepStatus, leyen_ipc::Error> {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            let prefix = prefix.to_string();
            let state = tokio::task::spawn_blocking(move || {
                leyen_model::deps::read_prefix_dep_state_checked(&prefix)
            })
            .await
            .map_err(|e| leyen_ipc::Error::Failed(e.to_string()))?
            .map_err(leyen_ipc::Error::Failed)?;
            Ok(leyen_ipc::DepStatus {
                installed: state.installed.into_keys().collect(),
            })
        })
        .await
    }

    async fn get_prefix_programs(&self) -> Vec<leyen_ipc::PrefixProgram> {
        let _work = ActivityGuard::new();
        self.touch();
        self.wait_recovered().await;
        map_programs(leyen_core::prefix_tool::programs())
    }

    async fn stop_prefix_program(&self, unit: &str) -> bool {
        self.on_tokio(async move {
            let _work = ActivityGuard::new();
            self.touch();
            self.wait_recovered().await;
            leyen_core::prefix_tool::stop_program(unit).await
        })
        .await
    }

    #[zbus(signal)]
    async fn sessions_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        sessions: Vec<leyen_ipc::RunningGameSnapshot>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn prefix_programs_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        programs: Vec<leyen_ipc::PrefixProgram>,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn logs_appended(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        total_offset: u64,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn dep_progress(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        job_id: &str,
        prefix: &str,
        dep_id: &str,
        phase: &str,
        fraction: f64,
        msg: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn dep_finished(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        job_id: &str,
        success: bool,
        message: &str,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn runtime_status(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        umu_ready: bool,
        winetricks_ready: bool,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn library_changed(
        emitter: &zbus::object_server::SignalEmitter<'_>,
        version: u64,
    ) -> zbus::Result<()>;
}

/// RAII guard on a `dep_jobs` entry: removes it on drop (panic-safe), like
/// `ActivityGuard`/`LaunchGuard`. `finish()` marks the completion as normal;
/// if dropped without it (the job's future panicked), the entry is still
/// cleared but a warning is logged.
struct DepJobGuard {
    jobs: DepJobs,
    job_id: String,
    finished: bool,
}

impl DepJobGuard {
    fn new(jobs: DepJobs, job_id: String) -> Self {
        DepJobGuard {
            jobs,
            job_id,
            finished: false,
        }
    }

    fn finish(&mut self) {
        self.finished = true;
    }
}

impl Drop for DepJobGuard {
    fn drop(&mut self) {
        if let Ok(mut jobs) = self.jobs.lock() {
            jobs.remove(&self.job_id);
        }
        if !self.finished {
            warn!(
                "leyend: dep job '{}' ended without a normal finish (likely panicked); entry cleared",
                self.job_id
            );
        }
    }
}

async fn emit_dep_progress(
    conn: &Connection,
    job_id: &str,
    prefix: &str,
    dep_id: &str,
    phase: &str,
    fraction: f64,
    msg: &str,
) -> zbus::Result<()> {
    conn.emit_signal(
        Option::<&str>::None,
        OBJECT_PATH,
        INTERFACE,
        "DepProgress",
        &(job_id, prefix, dep_id, phase, fraction, msg),
    )
    .await
}

async fn emit_dep_finished(
    conn: &Connection,
    job_id: &str,
    success: bool,
    message: &str,
) -> zbus::Result<()> {
    conn.emit_signal(
        Option::<&str>::None,
        OBJECT_PATH,
        INTERFACE,
        "DepFinished",
        &(job_id, success, message),
    )
    .await
}
