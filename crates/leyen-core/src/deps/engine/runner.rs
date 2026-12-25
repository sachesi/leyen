use std::collections::{BTreeMap, VecDeque};
use std::fs;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use leyen_model::deps::get_deps_cache_dir;
use log::warn;
use tokio::process::Command as AsyncCommand;

use crate::deps::DepError;
use crate::sandbox::{Confined, SandboxRequest, Share, confine_in_scope, is_available};

use super::snapshot::{
    FileFingerprint, PrefixSnapshot, diff_snapshots, remove_created_files, snapshot_prefix,
};

pub(super) const COMMAND_TIMEOUT_SECS: u64 = 600;
/// How many lines of a failed command's error output go into its message.
const STDERR_TAIL_LINES: usize = 10;
/// Maximum bytes retained per stderr line so a single runaway line from an
/// installer cannot allocate unbounded memory.
const MAX_STDERR_LINE_BYTES: usize = 4 * 1024;
/// How long a stopped command gets to end after SIGTERM, and again after SIGKILL.
const POST_KILL_WAIT: Duration = Duration::from_secs(5);

/// Runs a umu command to completion with a timeout, sandboxed in a transient
/// systemd user scope like a game. Cancel and the timeout stop the whole scope —
/// every process the command started, including those that left its process group
/// (wineserver calls setsid) — with SIGTERM first and SIGKILL after a grace.
pub(in crate::deps) async fn run_umu_command(
    cmd: AsyncCommand,
    label: String,
    cancel: Arc<AtomicBool>,
) -> Result<std::process::Output, DepError> {
    run_umu_command_watched(cmd, label, cancel, None).await
}

/// Calls `on_line` with each line of a umu command's error output as it comes.
pub(super) type LineWatcher = Arc<dyn Fn(&str) + Send + Sync>;

/// [`run_umu_command`], with each line the command writes to its error output
/// passed to `on_line` while it runs.
pub(super) async fn run_umu_command_watched(
    cmd: AsyncCommand,
    label: String,
    cancel: Arc<AtomicBool>,
    on_line: Option<LineWatcher>,
) -> Result<std::process::Output, DepError> {
    if !tokio::task::spawn_blocking(crate::launch::systemd_user_available)
        .await
        .unwrap_or(false)
    {
        return Err(DepError::SystemdRequired);
    }
    // An installer is a Windows program from the internet: no sandbox, no run.
    tokio::task::spawn_blocking(is_available).await??;

    let settings = crate::config::load_settings().await;
    let unit = format!("leyen-dep-{}.scope", uuid::Uuid::new_v4());
    let shares =
        tokio::task::spawn_blocking(move || dependency_shares(&settings.global_sandbox_folders))
            .await?;
    let sandbox = dependency_sandbox(&cmd, shares);
    let Confined {
        command: mut scoped,
        lease,
    } = confine_in_scope(&cmd, &unit, &sandbox).await?;
    scoped.stdin(Stdio::null());
    // Nothing reads stdout; piping it only buffered installer chatter in memory.
    scoped.stdout(Stdio::null());
    scoped.stderr(Stdio::piped());

    // Run on the Tokio runtime (not the UI loop) so the process and
    // timer drivers advance while the main loop stays responsive for Cancel.
    tokio::spawn(async move {
        let output = match scoped.spawn() {
            Ok(child) => {
                lease.spawned(child.id());
                run_umu_command_inner(child, unit, label, cancel, on_line).await
            }
            Err(source) => {
                drop(lease);
                Err(DepError::CommandLaunch { label, source })
            }
        };
        crate::sandbox::release_namespace(&sandbox.prefix_path).await;
        output
    })
    .await?
}

/// Stops what a dependency job left running when the daemon running it died:
/// nobody follows it any more or records what it installed, and it would change
/// its prefix under whatever starts there next. Run once at startup.
pub fn stop_orphaned_jobs() {
    for unit in crate::launch::active_units("leyen-dep-*").unwrap_or_default() {
        warn!("[dep] Stopping '{unit}', left running by an earlier daemon");
        crate::launch::stop_scope_verified(&unit);
    }
}

/// An install whose steps are running, kept on disk until it is recorded or
/// rolled back, so that a daemon that dies meanwhile is followed by one that
/// can take its files back out of the prefix.
#[derive(serde::Serialize, serde::Deserialize)]
struct PendingInstall {
    prefix: String,
    dep_id: String,
    files_before: BTreeMap<String, FileFingerprint>,
}

fn pending_installs_dir() -> PathBuf {
    leyen_model::paths::get_config_dir().join("pending-deps")
}

/// Writes down an install about to run its steps, and returns the file to
/// delete once it is recorded or rolled back. A daemon stopped in between,
/// even cleanly, leaves the file to the next one.
pub(super) fn record_pending(
    prefix: &str,
    dep_id: &str,
    before: &PrefixSnapshot,
) -> Result<PathBuf, DepError> {
    let pending = PendingInstall {
        prefix: prefix.to_string(),
        dep_id: dep_id.to_string(),
        files_before: before.files.clone(),
    };
    let dir = pending_installs_dir();
    fs::create_dir_all(&dir).map_err(|source| DepError::PendingDirCreate {
        path: dir.clone(),
        source,
    })?;
    let path = dir.join(format!("{}.json", uuid::Uuid::new_v4()));
    let json = serde_json::to_string(&pending).map_err(DepError::PendingSerialize)?;
    leyen_model::paths::atomic_write(&path, &json).map_err(|source| DepError::PendingWrite {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// Takes the files of installs an earlier daemon left unfinished back out of
/// their prefixes, as a failed install's are. Run once at startup, after
/// [`stop_orphaned_jobs`] has stopped what was still running.
pub fn roll_back_interrupted_installs() {
    let Ok(entries) = fs::read_dir(pending_installs_dir()) else {
        return;
    };
    for path in entries.flatten().map(|entry| entry.path()) {
        let pending = fs::read_to_string(&path)
            .ok()
            .and_then(|json| serde_json::from_str::<PendingInstall>(&json).ok());
        if let Some(pending) = pending {
            let before = PrefixSnapshot {
                files: pending.files_before,
                ..PrefixSnapshot::default()
            };
            match snapshot_prefix(&pending.prefix) {
                Ok(after) => {
                    let created = diff_snapshots(&before, &after).created_files;
                    warn!(
                        "[dep:{}] rolling back {} files of an install an earlier daemon left unfinished in '{}'",
                        pending.dep_id,
                        created.len(),
                        pending.prefix
                    );
                    if let Err(e) = remove_created_files(&pending.prefix, &created) {
                        warn!("[dep:{}] rollback failed: {e}", pending.dep_id);
                    }
                }
                Err(e) => warn!("[dep:{}] rollback failed: {e}", pending.dep_id),
            }
        }
        let _ = fs::remove_file(&path);
    }
}

/// The sandbox a dependency install runs in. The prefix and the Proton are on
/// the command as environment variables already, so they are read back from
/// there rather than threaded through every caller.
fn dependency_sandbox(cmd: &AsyncCommand, shares: Vec<Share>) -> SandboxRequest {
    let value = |name: &str| {
        cmd.as_std()
            .get_envs()
            .find(|(key, _)| *key == name)
            .and_then(|(_, value)| value)
            .map(|value| value.to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    SandboxRequest {
        prefix_path: value("WINEPREFIX"),
        proton_path: value("PROTONPATH"),
        work_dir: None,
        shares,
        // Installers fetch what they install.
        network: true,
    }
}

/// What a dependency install is given besides its prefix and its Proton.
fn dependency_shares(shared_folders: &[leyen_model::models::SandboxFolder]) -> Vec<Share> {
    let home = std::env::var("HOME").unwrap_or_default();
    // What the preferences share with everything Leyen runs. A refused folder is
    // logged by the launch that owns it; here it is skipped.
    let (mut shares, _) = crate::sandbox::shares_from(shared_folders);
    // winetricks keeps what it downloads in a cache it shares between prefixes,
    // and re-downloading every component per prefix is no gain.
    let winetricks_cache = PathBuf::from(home).join(".cache/winetricks");
    let _ = std::fs::create_dir_all(&winetricks_cache);
    shares.push(Share::writable(winetricks_cache));
    // The installers Leyen downloaded and verified: readable, so a component
    // being installed cannot tamper with the one installed next.
    shares.push(Share::read_only(get_deps_cache_dir()));
    shares
}

async fn run_umu_command_inner(
    mut child: tokio::process::Child,
    unit: String,
    label: String,
    cancel: Arc<AtomicBool>,
    on_line: Option<LineWatcher>,
) -> Result<std::process::Output, DepError> {
    // Until systemd-run has registered the scope, the command is only reachable
    // as this child.
    let pidfd = child
        .id()
        .and_then(|pid| crate::launch::pidfd_open(pid).ok());
    let stderr = child.stderr.take();
    let wait_fut = async move {
        let collect = async {
            match stderr {
                Some(stderr) => collect_bounded_stderr(stderr, on_line.as_ref()).await,
                None => Vec::new(),
            }
        };
        // The output ends once every holder of the pipe is gone, which is every
        // process in the scope.
        let (status, stderr) = tokio::join!(child.wait(), collect);
        status.map(|status| std::process::Output {
            status,
            stdout: Vec::new(),
            stderr,
        })
    };
    tokio::pin!(wait_fut);

    let start = tokio::time::Instant::now();
    let timeout = Duration::from_secs(COMMAND_TIMEOUT_SECS);

    loop {
        tokio::select! {
            out = &mut wait_fut => {
                return out.map_err(|source| DepError::CommandRun { label, source });
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {
                let error = if cancel.load(Ordering::Relaxed) {
                    DepError::Cancelled
                } else if start.elapsed() >= timeout {
                    warn!("[dep] '{}' timed out after {} seconds", label, COMMAND_TIMEOUT_SECS);
                    DepError::CommandTimedOut {
                        label,
                        timeout_secs: COMMAND_TIMEOUT_SECS,
                    }
                } else {
                    continue;
                };
                signal_scope(&unit, pidfd.as_ref(), libc::SIGTERM).await;
                if tokio::time::timeout(POST_KILL_WAIT, &mut wait_fut).await.is_err() {
                    signal_scope(&unit, pidfd.as_ref(), libc::SIGKILL).await;
                    let _ = tokio::time::timeout(POST_KILL_WAIT, &mut wait_fut).await;
                }
                return Err(error);
            }
        }
    }
}

/// Sends `signal` to every process of the scope `unit`, and to the command
/// itself in case the scope is not there yet.
async fn signal_scope(unit: &str, command: Option<&std::os::fd::OwnedFd>, signal: libc::c_int) {
    if let Some(pidfd) = command {
        crate::launch::pidfd_signal(pidfd, signal);
    }
    let name = if signal == libc::SIGKILL {
        "SIGKILL"
    } else {
        "SIGTERM"
    };
    let unit = unit.to_string();
    let _ = tokio::task::spawn_blocking(move || {
        crate::launch::systemctl(&["kill", &format!("--signal={name}"), &unit])
    })
    .await;
}

/// Streams `reader` line-by-line, invoking `on_line` and retaining only the
/// last `STDERR_TAIL_LINES` non-empty lines capped at `MAX_STDERR_LINE_BYTES`
/// each so chatty installers cannot grow daemon memory without bound.
pub(super) async fn collect_bounded_stderr<R>(reader: R, on_line: Option<&LineWatcher>) -> Vec<u8>
where
    R: tokio::io::AsyncRead + Unpin,
{
    let mut reader = tokio::io::BufReader::new(reader);
    let mut tail: VecDeque<Vec<u8>> = VecDeque::with_capacity(STDERR_TAIL_LINES);
    let mut line = Vec::new();

    while read_bounded_line(&mut reader, &mut line).await {
        if let Some(on_line) = on_line {
            on_line(&String::from_utf8_lossy(&line));
        }
        if !line.iter().all(|b| b.is_ascii_whitespace()) {
            if tail.len() == STDERR_TAIL_LINES {
                tail.pop_front();
            }
            tail.push_back(line.clone());
        }
    }

    flatten_stderr_tail(tail)
}

async fn read_bounded_line<R>(reader: &mut tokio::io::BufReader<R>, line: &mut Vec<u8>) -> bool
where
    R: tokio::io::AsyncRead + Unpin,
{
    use tokio::io::AsyncBufReadExt;

    line.clear();
    let mut saw_any = false;
    loop {
        let Ok(buf) = reader.fill_buf().await else {
            return false;
        };
        if buf.is_empty() {
            return saw_any;
        }
        saw_any = true;
        let (take, saw_newline) = match buf.iter().position(|&b| b == b'\n') {
            Some(pos) => (pos + 1, true),
            None => (buf.len(), false),
        };
        let payload = if saw_newline {
            &buf[..take - 1]
        } else {
            &buf[..take]
        };
        let room = MAX_STDERR_LINE_BYTES.saturating_sub(line.len());
        if room > 0 {
            line.extend_from_slice(&payload[..payload.len().min(room)]);
        }
        reader.consume(take);
        if saw_newline {
            return true;
        }
    }
}

fn flatten_stderr_tail(tail: VecDeque<Vec<u8>>) -> Vec<u8> {
    let total: usize = tail.iter().map(|line| line.len() + 1).sum();
    let mut out = Vec::with_capacity(total);
    for line in tail {
        out.extend_from_slice(&line);
        out.push(b'\n');
    }
    out
}

/// The last lines of a command's error output, enough to say why it failed
/// without carrying an installer's whole log into the message.
pub(super) fn stderr_tail(stderr: &[u8]) -> String {
    let text = String::from_utf8_lossy(stderr);
    let lines: Vec<&str> = text.trim().lines().collect();
    lines[lines.len().saturating_sub(STDERR_TAIL_LINES)..].join("\n")
}

/// Refuses a Proton umu-run cannot use: it exits 0 then, having run nothing.
/// An empty path is umu-launcher's own Proton.
pub(super) async fn check_proton(proton_path: &str) -> Result<(), DepError> {
    if proton_path.is_empty() {
        return Ok(());
    }
    let dir = PathBuf::from(proton_path);
    let usable = tokio::task::spawn_blocking(move || {
        dir.join("proton").is_file() && dir.join("toolmanifest.vdf").is_file()
    })
    .await?;
    if usable {
        Ok(())
    } else {
        warn!("[dep] Proton '{proton_path}' has no proton script or toolmanifest.vdf");
        Err(DepError::ProtonNotFound)
    }
}

pub(in crate::deps) fn configure_umu_command_async(
    cmd: &mut AsyncCommand,
    prefix_path: &str,
    proton_path: &str,
) {
    cmd.env("WINEPREFIX", prefix_path);
    if !proton_path.is_empty() {
        cmd.env("PROTONPATH", proton_path);
    }
    cmd.env("GAMEID", "leyen-dep-install");
    cmd.env(
        "WINEDLLOVERRIDES",
        "mscoree=b;mshtml=b;winemenubuilder.exe=d",
    );
    cmd.env("WINEDEBUG", "fixme-all");
}
