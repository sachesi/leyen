use std::collections::HashMap;
use std::fs;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{Command as StdCommand, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::time::Duration;

use log::warn;

use super::{RunningGameSession, prefix_folder};

/// Hard cap on every `systemctl --user` invocation. The user manager can stall
/// for seconds while pressure-vessel containers churn; without a cap a stalled
/// query blocks its `spawn_blocking` thread indefinitely and, repeated, exhausts
/// the blocking pool so every game action hangs. A timed-out call is killed and
/// reported as failure — the periodic monitor retries.
const SYSTEMCTL_TIMEOUT: Duration = Duration::from_secs(3);
/// Upper bound on a single `systemctl show --value` reply (such as a cgroup
/// path), preventing a runaway child from allocating unbounded memory.
pub(super) const MAX_SYSTEMCTL_PROPERTY_BYTES: usize = 64 * 1024;
/// Upper bound on `systemctl list-units` output, large enough for thousands of
/// active units while bounding memory before parsing.
pub(super) const MAX_SYSTEMCTL_UNITS_BYTES: usize = 1024 * 1024;
/// Upper bound on `/proc/PID/cmdline` and `/proc/PID/environ` reads.
const MAX_PROC_READ_BYTES: usize = 1024 * 1024;

/// Reads UTF-8 output from `reader` up to `max_bytes`; returns `None` if the
/// stream exceeds `max_bytes`, fails to read, or is not valid UTF-8.
pub(super) fn read_bounded_utf8(reader: impl Read, max_bytes: usize) -> Option<String> {
    let bytes = read_bounded_bytes(reader, max_bytes)?;
    String::from_utf8(bytes).ok()
}

fn read_bounded_bytes(reader: impl Read, max_bytes: usize) -> Option<Vec<u8>> {
    let cap = (max_bytes as u64).saturating_add(1);
    let mut bytes = Vec::new();
    reader.take(cap).read_to_end(&mut bytes).ok()?;
    if bytes.len() > max_bytes {
        return None;
    }
    Some(bytes)
}

fn read_bounded_file(path: &str, max_bytes: usize) -> Option<Vec<u8>> {
    let file = fs::File::open(path).ok()?;
    read_bounded_bytes(file, max_bytes)
}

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
    let out = read_bounded_utf8(child.stdout.take()?, MAX_SYSTEMCTL_PROPERTY_BYTES)?;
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
    let out = read_bounded_utf8(child.stdout.take()?, MAX_SYSTEMCTL_UNITS_BYTES)?;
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
pub(super) fn scope_unit_name(game_id: &str, epoch: u64) -> String {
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
pub(super) fn resolve_cgroup_dir(session: &mut RunningGameSession) -> Option<String> {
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
pub(super) fn scope_alive(session: &mut RunningGameSession) -> Option<bool> {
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
pub(super) fn active_from_exit_code(code: Option<i32>) -> Option<bool> {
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
pub(super) fn wait_until(attempts: u32, mut gone: impl FnMut() -> bool) -> bool {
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
pub(super) fn kill_scope_forcibly(session: &RunningGameSession) -> bool {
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
pub(super) struct ProcInfo {
    pub(super) kind: ProcessKind,
    /// `GAMEID` from `/proc/PID/environ`, if the process carries one.
    pub(super) game_id: Option<String>,
}

/// A process in one of Leyen's scopes, with the cgroup of the scope it is in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Process {
    pub(super) info: ProcInfo,
    pub(super) cgroup: String,
}

pub(super) type PidUniverse = HashMap<u32, Process>;

/// Blocking read of `/proc/PID/cmdline` → space-joined, lowercased, collapsed.
fn read_process_cmdline_blocking(pid: u32) -> Option<String> {
    let raw = read_bounded_file(&format!("/proc/{pid}/cmdline"), MAX_PROC_READ_BYTES)?;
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
    let raw = read_bounded_file(&format!("/proc/{pid}/environ"), MAX_PROC_READ_BYTES)?;
    raw.split(|b| *b == 0)
        .find_map(|entry| entry.strip_prefix(b"GAMEID="))
        .map(|value| String::from_utf8_lossy(value).into_owned())
        .filter(|value| !value.is_empty())
}

/// What a process in a game's scope is. Wine shows a Windows program's own
/// command line as the process's, `C:\…` or `\\?\X:\…`, so that is how they are
/// told from the rest.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ProcessKind {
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
pub(super) fn process_kind(cmdline: &str) -> ProcessKind {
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
pub(super) fn leyen_processes(sessions: &mut [RunningGameSession]) -> PidUniverse {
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
pub(super) fn session_game_pids(session: &RunningGameSession, universe: &PidUniverse) -> Vec<u32> {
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
pub(super) fn session_is_live(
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
pub(super) fn shares_prefix(session: &RunningGameSession, sessions: &[RunningGameSession]) -> bool {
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
pub(super) fn signal_pids(
    pids: &[u32],
    sessions: &[RunningGameSession],
    signal: libc::c_int,
) -> bool {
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
pub(super) fn signal_pid_in_cgroups(pid: u32, cgroups: &[&str], signal: libc::c_int) -> bool {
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

pub(super) fn cgroup_within(path: &str, cgroups: &[&str]) -> bool {
    cgroups.iter().any(|cgroup| {
        path.strip_prefix(cgroup)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}
