use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use leyen_model::deps::InstalledDependency;
use leyen_model::tr;
use log::{info, warn};
use sha2::{Digest, Sha256};
use tokio::process::Command as AsyncCommand;

use crate::runtime::umu::{get_umu_run_path, get_winetricks_path};

use super::runner::{
    COMMAND_TIMEOUT_SECS, configure_umu_command_async, join_err, run_umu_command, stderr_tail,
};
use super::snapshot::{forget_winetricks_verb, winetricks_logged, write_dll_overrides};

/// Files currently being downloaded/verified in the shared dependency cache.
/// `get_deps_cache_dir()` is one global directory across all prefixes, so two
/// installs/uninstalls for *different* prefixes (which `busy_prefixes` does not
/// serialize against each other) can target the same cached file; this stops
/// one from treating a sibling's half-written download as complete, or
/// deleting a file the other still needs mid-verification.
fn busy_cache_files() -> &'static Mutex<HashSet<String>> {
    static BUSY: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    BUSY.get_or_init(|| Mutex::new(HashSet::new()))
}

/// Releases the cache file claim on drop.
struct CacheFileGuard(String);

impl Drop for CacheFileGuard {
    fn drop(&mut self) {
        if let Ok(mut set) = busy_cache_files().lock() {
            set.remove(&self.0);
        }
    }
}

/// Attempts to claim exclusive access to `file_name` in the shared dependency
/// cache, or returns `None` if another task already holds it.
fn try_claim_cache_file(file_name: &str) -> Option<CacheFileGuard> {
    let mut set = busy_cache_files().lock().ok()?;
    if !set.insert(file_name.to_string()) {
        return None;
    }
    Some(CacheFileGuard(file_name.to_string()))
}

/// Claims `file_name`, waiting (honoring `cancel`) while another task holds it.
async fn claim_cache_file(
    file_name: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<CacheFileGuard, String> {
    loop {
        if let Some(guard) = try_claim_cache_file(file_name) {
            return Ok(guard);
        }
        if cancel.load(Ordering::Relaxed) {
            return Err(tr!("dep-cancelled"));
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
}

#[derive(Clone)]
pub enum DepStepAction {
    DownloadFile {
        url: &'static str,
        file_name: &'static str,
        sha256: &'static str,
    },
    RunExe {
        file_name: &'static str,
        args: &'static str,
        extra_env: &'static str,
    },
    RunMsi {
        file_name: &'static str,
        args: &'static str,
    },
    OverrideDlls {
        dlls: &'static str,
    },
    RunWinetricks {
        verb: String,
    },
    Verify {
        description: &'static str,
        action: VerifyAction,
    },
}

#[derive(Clone)]
pub enum VerifyAction {
    RegistryKeyExists { path: &'static str },
}

#[derive(Clone)]
pub struct DepStep {
    pub description: &'static str,
    pub action: DepStepAction,
}

#[derive(Default, Debug)]
pub struct StepChanges {
    pub created_files: Vec<String>,
    pub touched_existing_files: bool,
    pub dll_overrides: Vec<String>,
    pub registered_dlls: Vec<String>,
    pub winetricks_verbs: Vec<String>,
    pub uninstall_entries: Vec<String>,
}

impl StepChanges {
    pub(super) fn merge(&mut self, other: StepChanges) {
        self.created_files = merge_unique_strings(&self.created_files, &other.created_files);
        self.touched_existing_files |= other.touched_existing_files;
        self.dll_overrides = merge_unique_strings(&self.dll_overrides, &other.dll_overrides);
        self.registered_dlls = merge_unique_strings(&self.registered_dlls, &other.registered_dlls);
        self.winetricks_verbs =
            merge_unique_strings(&self.winetricks_verbs, &other.winetricks_verbs);
        self.uninstall_entries =
            merge_unique_strings(&self.uninstall_entries, &other.uninstall_entries);
    }

    pub(super) fn into_dependency_record(self) -> InstalledDependency {
        InstalledDependency {
            created_files: self.created_files,
            touched_existing_files: self.touched_existing_files,
            dll_overrides: self.dll_overrides,
            registered_dlls: self.registered_dlls,
            winetricks_verbs: self.winetricks_verbs,
            uninstall_entries: self.uninstall_entries,
            ..InstalledDependency::default()
        }
    }
}

pub async fn execute_dep_step(
    step: &DepStep,
    prefix_path: &str,
    proton_path: &str,
    cache_dir: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<StepChanges, String> {
    // Verify tokio runtime context for timeout/process drivers
    match tokio::runtime::Handle::try_current() {
        Ok(_) => info!(
            "[dep] Tokio runtime available for step '{}'",
            step.description
        ),
        Err(_) => warn!("[dep] No tokio runtime context! Timeout won't fire."),
    }
    match &step.action {
        DepStepAction::DownloadFile {
            url,
            file_name,
            sha256,
        } => {
            if !url.starts_with("https://") {
                return Err(format!(
                    "Refusing to download '{}' from a non-HTTPS source",
                    file_name
                ));
            }

            // Claimed for the whole exists-check + download + verify sequence
            // below: a sibling operation for another prefix may share this
            // exact cache file.
            let _cache_claim = claim_cache_file(file_name, cancel).await?;

            let dest = Path::new(cache_dir).join(file_name);
            let expected_sha = sha256.to_string();

            // A cached copy is trusted only if its checksum still matches;
            // a partial file from an interrupted download (or a stale pin)
            // is deleted and fetched again instead of failing the install.
            let cached_ok = {
                let d = dest.clone();
                let expected = expected_sha.clone();
                tokio::task::spawn_blocking(move || {
                    if !d.exists() {
                        return Ok(false);
                    }
                    match verify_sha256(&d, &expected) {
                        Ok(true) => Ok(true),
                        Ok(false) => {
                            warn!(
                                "[dep] cached '{}' has a stale checksum; re-downloading",
                                d.display()
                            );
                            fs::remove_file(&d)
                                .map_err(|e| format!("Failed to remove stale cached file: {e}"))?;
                            Ok(false)
                        }
                        Err(e) => Err(e),
                    }
                })
                .await
                .map_err(join_err)
                .and_then(|r| r)?
            };

            if cached_ok {
                info!("[dep] {} already cached, skipping download", file_name);
                return Ok(StepChanges::default());
            }

            // Check cancel before starting download
            if cancel.load(Ordering::Relaxed) {
                return Err(tr!("dep-cancelled"));
            }

            info!("[dep] Downloading {} from {}", file_name, url);
            let cache_dir_clone = cache_dir.to_string();
            tokio::task::spawn_blocking(move || fs::create_dir_all(cache_dir_clone))
                .await
                .map_err(join_err)
                .and_then(|r| {
                    r.map_err(|err| format!("Failed to create dependency cache directory: {err}"))
                })?;

            // Download to a unique temp name and rename into place only after
            // the checksum matches, so `dest` is either absent or complete.
            let temp = Path::new(cache_dir).join(format!(
                "{}.tmp.{}.{}",
                file_name,
                std::process::id(),
                uuid::Uuid::new_v4()
            ));

            let mut cmd = AsyncCommand::new("curl");
            cmd.stdout(Stdio::null()).stderr(Stdio::piped());
            cmd.args([
                "--proto",
                "=https",
                "--proto-redir",
                "=https",
                "--tlsv1.2",
                "--silent",
                "--show-error",
                "--fail",
                "--location",
                "--connect-timeout",
                "15",
                "--max-time",
                "300",
                "--retry",
                "3",
                "--retry-delay",
                "1",
                "-o",
                temp.to_string_lossy().as_ref(),
                url,
            ]);

            let output = {
                let child = cmd
                    .spawn()
                    .map_err(|err| format!("Failed to spawn curl: {err}"))?;
                let pid = child.id();
                let wait_fut = child.wait_with_output();
                tokio::pin!(wait_fut);

                loop {
                    tokio::select! {
                        out = &mut wait_fut => {
                            break out.map_err(|e| format!("Failed to run curl: {e}"))?;
                        }
                        _ = tokio::time::sleep(Duration::from_millis(200)) => {
                            if cancel.load(Ordering::Relaxed) {
                                if let Some(pid) = pid {
                                    unsafe {
                                        libc::kill(pid as i32, libc::SIGKILL);
                                    }
                                }
                                let _ = (&mut wait_fut).await;
                                let _ = tokio::fs::remove_file(&temp).await;
                                return Err(tr!("dep-cancelled"));
                            }
                        }
                    }
                }
            };

            if !output.status.success() {
                let _ = tokio::fs::remove_file(&temp).await;
                let stderr = String::from_utf8_lossy(&output.stderr);
                return Err(format!(
                    "Download failed for {}: {}",
                    file_name,
                    stderr.trim()
                ));
            }
            info!("[dep] Downloaded {}", file_name);

            info!("[dep] Verifying SHA256 for {}", file_name);
            let file_name = *file_name;
            tokio::task::spawn_blocking(move || -> Result<(), String> {
                match verify_sha256(&temp, &expected_sha) {
                    Ok(true) => fs::rename(&temp, &dest).map_err(|e| {
                        let _ = fs::remove_file(&temp);
                        format!("Failed to move downloaded file into the cache: {e}")
                    }),
                    Ok(false) => {
                        let _ = fs::remove_file(&temp);
                        Err(format!(
                            "Checksum mismatch for {}: expected {}; download rejected",
                            file_name, expected_sha
                        ))
                    }
                    Err(e) => {
                        let _ = fs::remove_file(&temp);
                        Err(e)
                    }
                }
            })
            .await
            .map_err(join_err)
            .and_then(|r| r)?;
            info!("[dep] SHA256 verified for {}", file_name);

            Ok(StepChanges::default())
        }

        DepStepAction::RunExe {
            file_name,
            args,
            extra_env,
        } => {
            let exe_path = Path::new(cache_dir).join(file_name);
            info!(
                "[dep] Running {} {} (timeout: {}s)",
                file_name, args, COMMAND_TIMEOUT_SECS
            );
            let output = {
                let mut cmd = AsyncCommand::new(get_umu_run_path());
                configure_umu_command_async(&mut cmd, prefix_path, proton_path);
                for pair in extra_env.split_whitespace() {
                    if let Some(eq) = pair.find('=') {
                        cmd.env(&pair[..eq], &pair[eq + 1..]);
                    }
                }
                cmd.arg(exe_path.to_string_lossy().as_ref());
                for arg in args.split_whitespace() {
                    cmd.arg(arg);
                }
                run_umu_command(cmd, file_name.to_string(), cancel.clone()).await?
            };

            let exit_code = output.status.code();
            info!("[dep] {} completed (exit code: {:?})", file_name, exit_code);
            if !output.status.success() && exit_code != Some(3010) {
                return Err(format!(
                    "Installer '{}' failed (code {}): {}",
                    file_name,
                    exit_code
                        .map(|c| c.to_string())
                        .unwrap_or_else(|| "unknown".to_string()),
                    stderr_tail(&output.stderr)
                ));
            }

            if exit_code == Some(3010) {
                info!(
                    "[dep] Installer '{}' requested a reboot (3010) — continuing.",
                    file_name
                );
            }

            Ok(StepChanges::default())
        }

        DepStepAction::RunMsi { file_name, args } => {
            let msi_path = Path::new(cache_dir).join(file_name);
            info!(
                "[dep] Running msiexec /i {} {} (timeout: {}s)",
                file_name, args, COMMAND_TIMEOUT_SECS
            );
            let output = {
                let mut cmd = AsyncCommand::new(get_umu_run_path());
                configure_umu_command_async(&mut cmd, prefix_path, proton_path);
                cmd.args(["msiexec.exe", "/i"]);
                cmd.arg(msi_path.to_string_lossy().as_ref());
                for arg in args.split_whitespace() {
                    cmd.arg(arg);
                }
                run_umu_command(cmd, file_name.to_string(), cancel.clone()).await?
            };

            let exit_code = output.status.code();
            info!(
                "[dep] msiexec {} completed (exit code: {:?})",
                file_name, exit_code
            );
            if !output.status.success() && exit_code != Some(3010) {
                return Err(format!(
                    "MSI install '{}' failed (code {:?}): {}",
                    file_name,
                    exit_code,
                    stderr_tail(&output.stderr)
                ));
            }

            if exit_code == Some(3010) {
                info!(
                    "[dep] MSI installer '{}' requested a reboot (3010) — continuing.",
                    file_name
                );
            }

            Ok(StepChanges::default())
        }

        DepStepAction::OverrideDlls { dlls, .. } => {
            let overrides = split_csv_values(dlls);
            info!("[dep] Applying DLL overrides: {:?}", overrides);
            write_dll_overrides(
                prefix_path,
                proton_path,
                cache_dir,
                &overrides,
                Some("native,builtin"),
                cancel.clone(),
            )
            .await?;
            Ok(StepChanges {
                dll_overrides: overrides,
                ..StepChanges::default()
            })
        }

        DepStepAction::RunWinetricks { verb } => {
            info!(
                "[dep] Running winetricks {} (timeout: {}s)",
                verb, COMMAND_TIMEOUT_SECS
            );
            // umu refuses to run a verb that winetricks.log lists, before
            // winetricks and its `--force` see it, so a reinstall or a verb that
            // came in with another one would fail.
            {
                let prefix = prefix_path.to_string();
                let verb = verb.clone();
                tokio::task::spawn_blocking(move || forget_winetricks_verb(&prefix, &verb))
                    .await
                    .map_err(join_err)
                    .and_then(|r| r)?;
            }
            let output = {
                let mut cmd = AsyncCommand::new(get_umu_run_path());
                configure_umu_command_async(&mut cmd, prefix_path, proton_path);
                // `--force`: winetricks skips a verb whose files it finds.
                cmd.args([
                    get_winetricks_path().as_str(),
                    "-q",
                    "--force",
                    verb.as_str(),
                ]);
                run_umu_command(cmd, format!("winetricks {}", verb), cancel.clone()).await?
            };
            // umu-run exits 0 when it fails before running winetricks; winetricks
            // logs a verb once it has installed it.
            let logged = {
                let prefix = prefix_path.to_string();
                let verb = verb.clone();
                tokio::task::spawn_blocking(move || winetricks_logged(&prefix, &verb))
                    .await
                    .map_err(join_err)?
            };
            if !output.status.success() || !logged {
                return Err(format!(
                    "winetricks '{}' failed: {}",
                    verb,
                    stderr_tail(&output.stderr)
                ));
            }
            info!("[dep] winetricks {} completed", verb);
            Ok(StepChanges::default())
        }

        DepStepAction::Verify {
            description,
            action,
        } => {
            info!("[dep] Verifying: {}", description);
            let verified = match action {
                VerifyAction::RegistryKeyExists { path } => {
                    crate::deps::verify::check_registry_key_exists(
                        prefix_path,
                        proton_path,
                        path,
                        cancel.clone(),
                    )
                    .await?
                }
            };

            if !verified {
                warn!("[dep] Verification failed: {}", description);
                return Err(format!("Verification failed: {}", description));
            }
            info!("[dep] Verified: {}", description);
            Ok(StepChanges::default())
        }
    }
}

/// Streams `path` through SHA-256 and compares with `expected` (hex).
fn verify_sha256(path: &Path, expected: &str) -> Result<bool, String> {
    let mut file =
        fs::File::open(path).map_err(|err| format!("Failed to open downloaded file: {err}"))?;
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 8192];
    loop {
        let n = file
            .read(&mut buffer)
            .map_err(|err| format!("Failed to read downloaded file: {err}"))?;
        if n == 0 {
            break;
        }
        hasher.update(&buffer[..n]);
    }
    Ok(hex::encode(hasher.finalize()).eq_ignore_ascii_case(expected))
}

fn split_csv_values(values: &str) -> Vec<String> {
    values
        .split(',')
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(|value| value.to_string())
        .collect()
}

fn merge_unique_strings(existing: &[String], additional: &[String]) -> Vec<String> {
    let mut merged: BTreeSet<String> = existing.iter().cloned().collect();
    merged.extend(additional.iter().cloned());
    merged.into_iter().collect()
}
