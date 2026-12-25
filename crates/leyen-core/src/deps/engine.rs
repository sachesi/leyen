mod runner;
mod snapshot;
mod steps;

use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use futures::future::join_all;
use leyen_model::deps::{
    DepProfile, InstalledDependency, find_installed_dependents, get_dep_profile,
    get_deps_cache_dir, read_prefix_dep_state_checked,
};
use leyen_model::tr;
use log::{error, info, warn};
use tokio::process::Command as AsyncCommand;

use crate::runtime::umu::{
    UMU_DOWNLOADING, WINETRICKS_DOWNLOAD_STARTED, WINETRICKS_DOWNLOADING, claim_download,
    download_winetricks, get_umu_run_path, is_umu_run_available, is_winetricks_available,
};

use super::recipes::get_dep_steps;
use super::state::{remove_installed_dep, upsert_installed_dep};

use runner::{
    LineWatcher, check_proton, join_err, record_pending, run_umu_command_watched, stderr_tail,
};
pub(super) use runner::{configure_umu_command_async, run_umu_command};
pub use runner::{roll_back_interrupted_installs, stop_orphaned_jobs};
use snapshot::{
    CleanupAction, build_cleanup_actions, bundles_among, diff_snapshots, forget_winetricks_verb,
    overrides_to_remove, remove_created_files, remove_dll_overrides, run_uninstallers,
    snapshot_prefix, unregister_dlls, verbs_to_forget,
};
pub use steps::{DepStep, DepStepAction, StepChanges, VerifyAction, execute_dep_step};

#[cfg(test)]
use snapshot::{
    FileFingerprint, PrefixSnapshot, dll_overrides, uninstall_entries, windows_command,
    winetricks_known_dll_overrides,
};

/// Prefixes with a dependency install/uninstall in progress. Prevents two
/// concurrent operations on the same prefix (e.g. the deps page opened from both
/// Preferences and a game's edit dialog) from interleaving their prefix
/// snapshots and corrupting the tracked file list.
fn busy_prefixes() -> &'static Mutex<HashSet<String>> {
    static BUSY: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    BUSY.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Whether a dependency operation runs on any prefix.
pub fn any_in_progress() -> bool {
    busy_prefixes().lock().map_or(true, |set| !set.is_empty())
}

/// Releases the prefix lock on drop.
struct PrefixOpGuard(String);

impl Drop for PrefixOpGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = busy_prefixes().lock() {
            set.remove(&self.0);
        }
    }
}

/// Acquires an exclusive lock for dependency operations on `prefix`, or returns
/// `None` if one is already in progress. Keyed by the canonical path so
/// `/x/pfx`, `/x/pfx/` and a symlink to it share one lock.
async fn try_lock_prefix_op(prefix: &str) -> Option<PrefixOpGuard> {
    let raw = prefix.to_string();
    let key = tokio::task::spawn_blocking(move || {
        fs::canonicalize(&raw)
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or(raw)
    })
    .await
    .unwrap_or_else(|_| prefix.to_string());
    let mut set = busy_prefixes().lock().ok()?;
    if !set.insert(key.clone()) {
        return None;
    }
    Some(PrefixOpGuard(key))
}

/// Installs a dependency (and its prerequisites) into a prefix. Runtime-agnostic:
/// progress is reported via `on_progress`; the terminal outcome is the `Result`
/// (`Ok(Some(note))`/`Ok(None)` on success, `Err(message)` on failure). The
/// daemon spawns this and maps it onto `DepProgress`/`DepFinished` signals.
pub async fn install_dep(
    dep_id: &str,
    prefix_path: &str,
    proton_path: &str,
    cancel: Arc<AtomicBool>,
    on_progress: impl Fn(usize, usize, String) + Send + Sync + 'static,
) -> Result<Option<String>, String> {
    let on_progress = Arc::new(on_progress);
    let profile = get_dep_profile(dep_id);
    let needs_winetricks = profile
        .map(|p| {
            get_dep_steps(p.id)
                .iter()
                .any(|s| matches!(s.action, DepStepAction::RunWinetricks { .. }))
        })
        .unwrap_or(false);

    let dep_id = dep_id.to_string();
    let prefix_path = prefix_path.to_string();
    let proton_path = proton_path.to_string();
    let cache_dir = get_deps_cache_dir();

    let Some(_prefix_guard) = try_lock_prefix_op(&prefix_path).await else {
        return Err(tr!("dep-operation-already-running"));
    };

    // Preflight: the dependency cache must be writable for downloads.
    let cache_check = cache_dir.clone();
    tokio::task::spawn_blocking(move || fs::create_dir_all(&cache_check))
        .await
        .map_err(join_err)
        .and_then(|r| r.map_err(|e| tr!("dep-cache-not-writable", error = e.to_string())))?;

    ensure_umu_ready(needs_winetricks, &*on_progress, &cancel).await?;

    let prefix_path_for_state = prefix_path.clone();
    let state = match tokio::task::spawn_blocking(move || {
        read_prefix_dep_state_checked(&prefix_path_for_state)
    })
    .await
    .map_err(join_err)
    .and_then(|r| r)
    {
        Ok(state) => state,
        Err(err) => {
            return Err(tr!("dep-state-corrupt", error = &err));
        }
    };

    let install_plan = match build_install_plan(&dep_id, &state) {
        Ok(plan) if !plan.is_empty() => plan,
        Ok(_) => return Ok(Some(tr!("dep-already-installed"))),
        Err(message) => return Err(message),
    };

    let total_steps = install_plan
        .iter()
        .map(|profile| get_dep_steps(profile.id).len())
        .sum::<usize>();
    if total_steps == 0 {
        return Err(format!("No install steps defined for '{}'", dep_id));
    }

    info!(
        "[dep:{}] starting install plan ({} profiles, {} steps)",
        dep_id,
        install_plan.len(),
        total_steps
    );

    // Proton creates a missing prefix, and upgrades one another Proton made, on
    // the first command it runs. Done inside a component's snapshot, its whole
    // Wine install would be recorded as that component's files, and removed
    // with it.
    check_proton(&proton_path).await?;
    on_progress(0, total_steps, "Preparing the prefix…".to_string());
    {
        let mut cmd = AsyncCommand::new(get_umu_run_path());
        configure_umu_command_async(&mut cmd, &prefix_path, &proton_path);
        cmd.arg("createprefix");
        // umu-launcher fetches its own Proton here when none is chosen, the first
        // time several hundred megabytes, and says so as it starts.
        let on_line: LineWatcher = {
            let on_progress = on_progress.clone();
            Arc::new(move |line: &str| {
                if line.contains("Downloading ") {
                    on_progress(0, total_steps, tr!("downloading-proton"));
                }
            })
        };
        // Proton then runs no program and exits 1 even though the prefix is ready,
        // so whether it is ready is read from the prefix.
        let output = run_umu_command_watched(
            cmd,
            "createprefix".to_string(),
            cancel.clone(),
            Some(on_line),
        )
        .await?;
        let registry = Path::new(&prefix_path).join("system.reg");
        if !tokio::task::spawn_blocking(move || registry.is_file())
            .await
            .map_err(join_err)?
        {
            return Err(tr!(
                "proton-prepare-prefix-failed",
                error = stderr_tail(&output.stderr)
            ));
        }
    }

    let mut completed_steps = 0usize;
    for profile in &install_plan {
        let steps = get_dep_steps(profile.id);
        let mut recorded = StepChanges::default();

        // Parallelize independent downloads
        let download_steps: Vec<&DepStep> = steps
            .iter()
            .filter(|s| matches!(s.action, DepStepAction::DownloadFile { .. }))
            .collect();
        let execution_steps: Vec<&DepStep> = steps
            .iter()
            .filter(|s| !matches!(s.action, DepStepAction::DownloadFile { .. }))
            .collect();

        if !download_steps.is_empty() {
            let description = "Downloading files…";
            info!(
                "[dep:{}] {} {}/{}",
                profile.id,
                description,
                completed_steps + 1,
                total_steps
            );
            on_progress(completed_steps + 1, total_steps, description.to_string());

            // Downloads run in parallel under a shared stop flag: the user's
            // cancel is mirrored into it, and the first failure sets it, so a
            // checksum mismatch on one file does not wait out the others'
            // transfers. Each download cleans its own temp file on stop.
            let stop = Arc::new(AtomicBool::new(false));
            let done = Arc::new(AtomicBool::new(false));
            {
                let stop = stop.clone();
                let done = done.clone();
                let cancel = cancel.clone();
                tokio::spawn(async move {
                    while !done.load(Ordering::Relaxed) {
                        if cancel.load(Ordering::Relaxed) {
                            stop.store(true, Ordering::Relaxed);
                        }
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                });
            }
            let (prefix_ref, proton_ref, cache_ref) = (
                prefix_path.as_str(),
                proton_path.as_str(),
                cache_dir.as_str(),
            );
            let futures: Vec<_> = download_steps
                .iter()
                .map(|step| {
                    let stop = stop.clone();
                    async move {
                        let result =
                            execute_dep_step(step, prefix_ref, proton_ref, cache_ref, &stop).await;
                        if result.is_err() {
                            stop.store(true, Ordering::Relaxed);
                        }
                        result
                    }
                })
                .collect();

            let results = join_all(futures).await;
            done.store(true, Ordering::Relaxed);
            let mut first_error: Option<String> = None;
            for result in results {
                match result {
                    Ok(changes) => recorded.merge(changes),
                    // Siblings aborted by the flag report "Canceled."; keep
                    // the error that actually caused the abort.
                    Err(error) => {
                        error!("[dep:{}] download failed: {}", profile.id, error);
                        let cancelled = tr!("dep-cancelled");
                        if first_error.is_none()
                            || (error != cancelled
                                && first_error.as_deref() == Some(cancelled.as_str()))
                        {
                            first_error = Some(error);
                        }
                    }
                }
            }
            if let Some(error) = first_error {
                if cancel.load(Ordering::Relaxed) {
                    return Err(tr!("dep-cancelled"));
                }
                return Err(error);
            }
            completed_steps += download_steps.len();
        }

        // Snapshot the prefix once before the file-creating steps; all new
        // or changed files are attributed to this profile after they run.
        // This is cheaper than per-step scans and more robust.
        let snapshot_before = {
            let p = prefix_path.clone();
            tokio::task::spawn_blocking(move || snapshot_prefix(&p))
                .await
                .map_err(join_err)
                .and_then(|r| r)?
        };
        let (pending, snapshot_before) = {
            let (prefix, dep_id) = (prefix_path.clone(), profile.id.to_string());
            tokio::task::spawn_blocking(move || {
                record_pending(&prefix, &dep_id, &snapshot_before)
                    .map(|path| (path, snapshot_before))
            })
            .await
            .map_err(join_err)
            .and_then(|r| r)?
        };

        let mut step_error: Option<String> = None;
        for step in &execution_steps {
            if cancel.load(Ordering::Relaxed) {
                step_error = Some(tr!("dep-cancelled"));
                break;
            }
            completed_steps += 1;
            let description = if install_plan.len() > 1 {
                format!("{}: {}", profile.name, step.description)
            } else {
                step.description.to_string()
            };

            info!(
                "[dep:{}] step {}/{}: {}",
                profile.id, completed_steps, total_steps, description
            );
            on_progress(completed_steps, total_steps, description);

            match execute_dep_step(step, &prefix_path, &proton_path, &cache_dir, &cancel).await {
                Ok(changes) => recorded.merge(changes),
                Err(error) => {
                    error!("[dep:{}] install failed: {}", profile.id, error);
                    step_error = Some(error);
                    break;
                }
            }
        }

        // Diff once after the steps so we know what this attempt created. A
        // failed snapshot would record the dependency with no file list, so
        // nothing could ever be rolled back or uninstalled: treat it as a
        // failed step instead.
        {
            let p = prefix_path.clone();
            match tokio::task::spawn_blocking(move || snapshot_prefix(&p))
                .await
                .map_err(join_err)
                .and_then(|r| r)
            {
                Ok(after) => recorded.merge(diff_snapshots(&snapshot_before, &after)),
                Err(err) => {
                    error!("[dep:{}] post-install snapshot failed: {}", profile.id, err);
                    step_error.get_or_insert(err);
                }
            }
        }

        // On cancel or a failed step, do NOT mark the dependency installed.
        // Best-effort remove the files this attempt created so the prefix is
        // left clean and the entry stays in the available list.
        if let Some(error) = step_error {
            let cleanup_files = recorded.created_files.clone();
            if !cleanup_files.is_empty() {
                let cleanup_prefix = prefix_path.clone();
                info!(
                    "[dep:{}] rolling back {} files from the cancelled/failed attempt",
                    profile.id,
                    cleanup_files.len()
                );
                if let Err(cleanup_err) = tokio::task::spawn_blocking(move || {
                    remove_created_files(&cleanup_prefix, &cleanup_files)
                })
                .await
                .map_err(join_err)
                .and_then(|r| r)
                {
                    warn!(
                        "[dep:{}] cleanup failed during rollback: {}",
                        profile.id, cleanup_err
                    );
                }
            }
            let _ = tokio::fs::remove_file(&pending).await;
            return Err(error);
        }

        {
            let upsert_prefix = prefix_path.clone();
            let upsert_id = profile.id.to_string();
            let upsert_deps: Vec<String> =
                profile.dependencies.iter().map(|d| d.to_string()).collect();
            let upsert_record = recorded.into_dependency_record();
            tokio::task::spawn_blocking(move || {
                let upsert_deps_refs: Vec<&str> = upsert_deps.iter().map(|d| d.as_str()).collect();
                upsert_installed_dep(
                    &upsert_prefix,
                    &upsert_id,
                    &upsert_deps_refs,
                    &upsert_record,
                )
            })
            .await
            .map_err(join_err)
            .and_then(|r| r)?;
        }
        let _ = tokio::fs::remove_file(&pending).await;

        for provided_id in profile.provides {
            let stub_prefix = prefix_path.clone();
            let stub_id = provided_id.to_string();
            let stub = InstalledDependency::default();
            let deps: Vec<&str> = Vec::new();
            if let Err(error) = tokio::task::spawn_blocking(move || {
                upsert_installed_dep(&stub_prefix, &stub_id, &deps, &stub)
            })
            .await
            .map_err(join_err)
            .and_then(|r| r)
            {
                warn!(
                    "[dep:{}] failed to create stub for '{}': {}",
                    profile.id, provided_id, error
                );
            }
        }
    }

    let note = if install_plan.len() > 1 {
        let prerequisites = install_plan
            .iter()
            .map(|profile| profile.id)
            .filter(|profile_id| *profile_id != dep_id)
            .collect::<Vec<_>>();
        if prerequisites.is_empty() {
            None
        } else {
            Some(tr!(
                "installed-prerequisites",
                names = prerequisites.join(", ")
            ))
        }
    } else {
        None
    };

    info!("[dep:{}] install complete", dep_id);
    Ok(note)
}

/// Removes a tracked dependency from a prefix. Runtime-agnostic: progress via
/// `on_progress`, terminal outcome via the `Result`.
pub async fn uninstall_dep(
    dep_id: &str,
    prefix_path: &str,
    proton_path: &str,
    cancel: Arc<AtomicBool>,
    on_progress: impl Fn(usize, usize, String) + Send + 'static,
) -> Result<Option<String>, String> {
    let dep_id = dep_id.to_string();
    let prefix_path = prefix_path.to_string();
    let proton_path = proton_path.to_string();
    let cache_dir = get_deps_cache_dir();

    let Some(_prefix_guard) = try_lock_prefix_op(&prefix_path).await else {
        return Err(tr!("dep-operation-already-running"));
    };
    let prefix_path_for_state = prefix_path.clone();
    let state = match tokio::task::spawn_blocking(move || {
        read_prefix_dep_state_checked(&prefix_path_for_state)
    })
    .await
    .map_err(join_err)
    .and_then(|r| r)
    {
        Ok(state) => state,
        Err(err) => {
            return Err(tr!("dep-state-corrupt", error = &err));
        }
    };

    let installed = match state.installed.get(&dep_id).cloned() {
        Some(installed) => installed,
        None => return Ok(Some(tr!("dep-no-longer-tracked"))),
    };
    let dependents = find_installed_dependents(&state, &dep_id);
    if !dependents.is_empty() {
        return Err(tr!(
            "dep-cannot-remove-required",
            name = &dep_id,
            dependents = dependents.join(", ")
        ));
    }

    let uninstall_entries = if installed.uninstall_entries.is_empty() {
        let prefix = prefix_path.clone();
        let files = installed.created_files.clone();
        tokio::task::spawn_blocking(move || bundles_among(&prefix, &files))
            .await
            .map_err(join_err)?
    } else {
        installed.uninstall_entries.clone()
    };
    let actions = build_cleanup_actions(&InstalledDependency {
        dll_overrides: overrides_to_remove(&state, &dep_id),
        uninstall_entries,
        ..installed.clone()
    });

    let requires_umu = actions.iter().any(|(_, action)| {
        matches!(
            action,
            CleanupAction::RemoveDllOverrides(_)
                | CleanupAction::UnregisterDlls(_)
                | CleanupAction::RunUninstallers(_)
        )
    });
    if requires_umu {
        ensure_umu_ready(false, &on_progress, &cancel).await?;
        check_proton(&proton_path).await?;
    }

    info!(
        "[dep:{}] starting removal ({} cleanup actions)",
        dep_id,
        actions.len()
    );

    let total_actions = actions.len();
    for (index, (description, action)) in actions.into_iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            return Err(tr!("dep-cancelled"));
        }
        on_progress(index + 1, total_actions, description.clone());

        let prefix_path = prefix_path.clone();
        let proton_path = proton_path.clone();
        let cache_dir = cache_dir.clone();

        let result = match action {
            CleanupAction::RemoveDllOverrides(dlls) => {
                remove_dll_overrides(
                    &prefix_path,
                    &proton_path,
                    &cache_dir,
                    &dlls,
                    cancel.clone(),
                )
                .await
            }
            CleanupAction::UnregisterDlls(dlls) => {
                unregister_dlls(&prefix_path, &proton_path, &dlls, cancel.clone()).await
            }
            CleanupAction::RunUninstallers(entries) => {
                run_uninstallers(&prefix_path, &proton_path, &entries, cancel.clone()).await
            }
            CleanupAction::RemoveCreatedFiles(files) => {
                tokio::task::spawn_blocking(move || remove_created_files(&prefix_path, &files))
                    .await
                    .map_err(join_err)
                    .and_then(|r| r)
            }
        };
        result.inspect_err(|error| error!("[dep:{}] removal failed: {}", dep_id, error))?;
    }

    {
        // A verb winetricks.log still lists counts as installed for winetricks
        // and for umu, which skip it.
        let forget_prefix = prefix_path.clone();
        let verbs = verbs_to_forget(&state, &dep_id);
        tokio::task::spawn_blocking(move || {
            verbs
                .iter()
                .try_for_each(|verb| forget_winetricks_verb(&forget_prefix, verb))
        })
        .await
        .map_err(join_err)
        .and_then(|r| r)
        .inspect_err(|error| error!("[dep:{}] removal failed: {}", dep_id, error))?;
    }

    {
        let remove_prefix = prefix_path.clone();
        let remove_id = dep_id.clone();
        tokio::task::spawn_blocking(move || remove_installed_dep(&remove_prefix, &remove_id))
            .await
            .map_err(join_err)
            .and_then(|r| r)?;
    }

    if let Some(profile) = get_dep_profile(&dep_id) {
        for provided_id in profile.provides {
            if let Some(entry) = state.installed.get(*provided_id)
                && !entry.has_removable_changes()
                && !entry.touched_existing_files
            {
                let remove_prefix = prefix_path.clone();
                let remove_id = provided_id.to_string();
                if let Err(error) = tokio::task::spawn_blocking(move || {
                    remove_installed_dep(&remove_prefix, &remove_id)
                })
                .await
                .map_err(join_err)
                .and_then(|r| r)
                {
                    warn!(
                        "[dep:{}] failed to remove stub for '{}': {}",
                        dep_id, provided_id, error
                    );
                }
            }
        }
    }

    let note = match (
        installed.has_removable_changes(),
        installed.touched_existing_files,
    ) {
        (true, true) => Some(tr!("dep-existing-files-not-reverted")),
        (false, true) => Some(tr!("dep-removed-existing-not-reverted")),
        (false, false) => Some(tr!("dep-removed-from-tracking")),
        (true, false) => None,
    };

    info!("[dep:{}] removal complete", dep_id);
    Ok(note)
}

async fn ensure_umu_ready<F: Fn(usize, usize, String)>(
    check_winetricks: bool,
    on_progress: &F,
    cancel: &AtomicBool,
) -> Result<(), String> {
    info!("[dep] Checking umu-launcher availability…");
    if UMU_DOWNLOADING.load(Ordering::Relaxed) {
        return Err(tr!("umu-still-downloading"));
    }

    if !tokio::task::spawn_blocking(is_umu_run_available)
        .await
        .unwrap_or_else(|e| {
            log::warn!("is_umu_run_available task failed: {}", join_err(e));
            false
        })
    {
        info!("[dep] umu-launcher not available");
        return Err(tr!("umu-not-installed"));
    }
    info!("[dep] umu-launcher is available");

    if check_winetricks {
        info!("[dep] Checking winetricks availability…");
        if WINETRICKS_DOWNLOADING.load(Ordering::Relaxed) {
            return Err(tr!("winetricks-still-downloading"));
        }

        if !tokio::task::spawn_blocking(is_winetricks_available)
            .await
            .unwrap_or_else(|e| {
                log::warn!("is_winetricks_available task failed: {}", join_err(e));
                false
            })
        {
            info!("[dep] winetricks not found, triggering download");
            on_progress(0, 0, tr!("banner-downloading-winetricks"));

            if claim_download(&WINETRICKS_DOWNLOAD_STARTED, &WINETRICKS_DOWNLOADING) {
                info!("[dep] Starting winetricks download…");
                let result = tokio::task::spawn_blocking(download_winetricks)
                    .await
                    .map_err(join_err)
                    .and_then(|r| r.map_err(|e| e.to_string()));
                if result.is_err() {
                    warn!("[dep] winetricks download failed");
                    WINETRICKS_DOWNLOAD_STARTED.store(false, Ordering::Relaxed);
                } else {
                    info!("[dep] winetricks download completed");
                }
                WINETRICKS_DOWNLOADING.store(false, Ordering::Relaxed);
                result.map_err(|_| tr!("winetricks-download-failed"))?;
            }

            // Wait for the download to complete if another caller started it
            if WINETRICKS_DOWNLOADING.load(Ordering::Relaxed) {
                info!("[dep] Waiting for winetricks download from another caller…");
            }
            while WINETRICKS_DOWNLOADING.load(Ordering::Relaxed) {
                if cancel.load(Ordering::Relaxed) {
                    return Err(tr!("dep-cancelled"));
                }
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }

            if !tokio::task::spawn_blocking(is_winetricks_available)
                .await
                .unwrap_or_else(|e| {
                    log::warn!("is_winetricks_available task failed: {}", join_err(e));
                    false
                })
            {
                return Err("winetricks not available after download".to_string());
            }
            info!("[dep] winetricks is available");
        } else {
            info!("[dep] winetricks already available");
        }
    }

    Ok(())
}

fn build_install_plan(
    dep_id: &str,
    state: &leyen_model::deps::PrefixDependencyState,
) -> Result<Vec<&'static DepProfile>, String> {
    let mut visiting = BTreeSet::new();
    let mut planned_ids = BTreeSet::new();
    let mut planned = Vec::new();
    append_install_plan(
        dep_id,
        state,
        &mut visiting,
        &mut planned_ids,
        &mut planned,
        true,
    )?;
    Ok(planned)
}

fn append_install_plan(
    dep_id: &str,
    state: &leyen_model::deps::PrefixDependencyState,
    visiting: &mut BTreeSet<String>,
    planned_ids: &mut BTreeSet<String>,
    planned: &mut Vec<&'static DepProfile>,
    include_even_if_installed: bool,
) -> Result<(), String> {
    if planned_ids.contains(dep_id) {
        return Ok(());
    }

    if !visiting.insert(dep_id.to_string()) {
        return Err(format!("Dependency cycle detected for '{}'", dep_id));
    }

    let profile = get_dep_profile(dep_id)
        .ok_or_else(|| format!("No dependency profile found for '{}'", dep_id))?;

    for dependency in profile.dependencies {
        append_install_plan(dependency, state, visiting, planned_ids, planned, false)?;
    }

    let should_add = include_even_if_installed || !state.installed.contains_key(dep_id);
    if should_add && planned_ids.insert(dep_id.to_string()) {
        planned.push(profile);
    }

    visiting.remove(dep_id);
    Ok(())
}

#[cfg(test)]
mod tests;
