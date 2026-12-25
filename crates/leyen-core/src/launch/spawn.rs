use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::Ordering;

use leyen_model::library::{effective_game_id, find_game_and_group};
use leyen_model::models::{
    Game, GameGroup, SandboxFolder, resolve_network_access, resolve_sandbox_folders,
};
use leyen_model::runtime::resolve_proton_path;
use leyen_model::tr;
use log::{error, info, warn};
use tokio::io::{AsyncBufReadExt, BufReader as AsyncBufReader};

use crate::config::{load_library, record_game_launch_start};
use crate::runtime::umu::{
    UMU_DOWNLOADING, UmuReservation, get_umu_run_path, is_umu_run_available,
};
use crate::sandbox::SandboxRequest;
use crate::tools::{join_err, mangohud_available};

use super::registry::{
    current_epoch_seconds, launch_exits, republish_running_sessions, session_finalize_done,
    try_register_running_session,
};
use super::scope::{scope_unit_name, stop_scope_verified, systemd_user_available};
use super::{
    LaunchClaim, LaunchError, LaunchReport, PrefixOccupant, RunningGameSession, claim_prefix,
    is_game_running, output_capture_tasks, prefix_occupant, session_start_instants,
};

fn split_shell_words(input: &str) -> Vec<String> {
    shlex::split(input).unwrap_or_else(|| input.split_whitespace().map(str::to_string).collect())
}

fn is_valid_env_key(key: &str) -> bool {
    !key.is_empty() && key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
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

/// Longest line of a process's output that is kept; the rest of a longer line is
/// dropped, so output without newlines cannot grow the daemon without bound.
pub(super) const MAX_OUTPUT_LINE: usize = 16 * 1024;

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
        .map_err(join_err)
        .and_then(|r| r.map_err(|e| e.to_string()))
    {
        error!(target: &format!("game:{}", game.id), "{}", reason);
        return Err(LaunchError::Other(reason));
    }

    // Settings load re-scans the Proton install dir — keep it off the async
    // worker (crate::config::load_settings wraps it in spawn_blocking).
    let settings = crate::config::load_settings().await;
    let library = load_library()
        .await
        .map_err(|e| LaunchError::Other(e.to_string()))?;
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
        Ok::<_, crate::sandbox::SandboxError>((shares, refused))
    })
    .await
    .map_err(|e| LaunchError::Other(join_err(e)))?
    .map_err(|e| LaunchError::Other(e.to_string()))?;
    for reason in refused {
        let text = reason.to_string();
        warn!(target: &format!("game:{}", game.id), "{}", text);
        notices.push(text);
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
        .map_err(|e| LaunchError::Other(e.to_string()))?;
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
