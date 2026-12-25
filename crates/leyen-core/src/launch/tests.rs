use std::io;
use std::time::Duration;

use super::{
    LaunchClaim, MAX_OUTPUT_LINE, PidUniverse, PrefixOccupant, ProcInfo, Process, ProcessKind,
    RunningGameSession, active_from_exit_code, cgroup_within, claim_session_finalize,
    current_epoch_seconds, for_each_output_line, in_scope, mark_session_finalized, occupant,
    process_kind, read_bounded_utf8, run_sessions_monitor_loop, session_finalize_done,
    session_game_pids, session_is_live, signal_pid_in_cgroups,
};

#[test]
fn a_command_keeps_its_arguments_environment_and_folder_in_its_scope() {
    let mut cmd = tokio::process::Command::new("umu-run");
    cmd.args(["regedit.exe", "/S", "my file.reg"])
        .env("WINEPREFIX", "/p")
        .env_remove("DISPLAY")
        .current_dir("/tmp");
    let scoped = in_scope(&cmd, "leyen-dep-x.scope");
    let scoped = scoped.as_std();

    assert_eq!(scoped.get_program(), "systemd-run");
    let args: Vec<&std::ffi::OsStr> = scoped.get_args().collect();
    assert_eq!(
        args,
        [
            "--user",
            "--scope",
            "--quiet",
            "--collect",
            "--unit=leyen-dep-x.scope",
            "--",
            "umu-run",
            "regedit.exe",
            "/S",
            "my file.reg"
        ]
    );
    let envs: Vec<_> = scoped.get_envs().collect();
    assert!(envs.contains(&(
        std::ffi::OsStr::new("WINEPREFIX"),
        Some(std::ffi::OsStr::new("/p"))
    )));
    assert!(envs.contains(&(std::ffi::OsStr::new("DISPLAY"), None)));
    assert_eq!(scoped.get_current_dir(), Some(std::path::Path::new("/tmp")));
}

#[test]
fn a_unit_systemd_no_longer_knows_is_not_active() {
    assert_eq!(active_from_exit_code(Some(0)), Some(true));
    assert_eq!(active_from_exit_code(Some(3)), Some(false));
    assert_eq!(active_from_exit_code(Some(4)), Some(false));
    // No bus, a timeout or a signal is no answer, not a dead game.
    assert_eq!(active_from_exit_code(Some(1)), None);
    assert_eq!(active_from_exit_code(None), None);
}

#[test]
fn a_process_is_told_by_its_command_line() {
    // As read from Proton 10 processes, lowercased.
    for (cmdline, kind) in [
        (r"s:\games\pw\client.exe role:q1 25", ProcessKind::Game),
        (r#""c:\program files\game\game.exe" -w"#, ProcessKind::Game),
        (
            r"c:\windows\system32\umu.exe /games/pw/client.exe",
            ProcessKind::Wine,
        ),
        (r"c:\windows\system32\services.exe", ProcessKind::Wine),
        (
            r"\\?\x:\.local\share\steam\compatibilitytools.d\ge-proton10-34\files\share\wine/../xalia/xalia.exe",
            ProcessKind::Wine,
        ),
        ("/proton/files/bin/wineserver", ProcessKind::Server),
        ("/proton/files/bin/wineserver -w", ProcessKind::Other),
        (
            "python3 /umu/umu-run /games/pw/client.exe role:q1",
            ProcessKind::Other,
        ),
    ] {
        assert_eq!(process_kind(cmdline), kind, "{cmdline}");
    }
}

fn process(kind: ProcessKind, game_id: Option<&str>, cgroup: &str) -> Process {
    Process {
        info: ProcInfo {
            kind,
            game_id: game_id.map(str::to_string),
        },
        cgroup: cgroup.to_string(),
    }
}

fn session(game_id: &str, cgroup: &std::path::Path) -> RunningGameSession {
    RunningGameSession {
        game_id: game_id.to_string(),
        match_game_id: Some(format!("umu-{game_id}")),
        cgroup_dir: Some(cgroup.to_string_lossy().into_owned()),
        ..Default::default()
    }
}

#[test]
fn a_game_is_its_own_windows_programs_wherever_they_run() {
    let a = session("a", std::path::Path::new("/a.scope"));
    let b = session("b", std::path::Path::new("/b.scope"));
    let universe: PidUniverse = [
        (1, process(ProcessKind::Game, Some("umu-a"), "/a.scope")),
        (2, process(ProcessKind::Game, Some("umu-b"), "/a.scope")),
        (3, process(ProcessKind::Wine, Some("umu-a"), "/a.scope")),
        (4, process(ProcessKind::Server, Some("umu-a"), "/a.scope")),
        (5, process(ProcessKind::Game, None, "/b.scope")),
    ]
    .into_iter()
    .collect();

    assert_eq!(session_game_pids(&a, &universe), [1]);
    let mut of_b = session_game_pids(&b, &universe);
    of_b.sort();
    assert_eq!(of_b, [2, 5]);
}

#[test]
fn a_game_that_ended_is_not_kept_running_by_the_others_on_its_prefix() {
    let scope = tempfile::tempdir().unwrap();
    std::fs::write(scope.path().join("cgroup.events"), "populated 1\n").unwrap();
    let cgroup = scope.path().to_string_lossy().into_owned();
    let mut game = session("a", scope.path());
    // Proton's launcher shim and the wineserver stay in the scope.
    let mut universe: PidUniverse = [
        (1, process(ProcessKind::Wine, Some("umu-a"), &cgroup)),
        (2, process(ProcessKind::Server, None, &cgroup)),
    ]
    .into_iter()
    .collect();

    assert_eq!(
        session_is_live(&mut game, &universe, true),
        Some(true),
        "still starting"
    );
    universe.insert(3, process(ProcessKind::Game, Some("umu-a"), &cgroup));
    assert_eq!(session_is_live(&mut game, &universe, true), Some(true));
    assert!(game.game_seen);

    universe.remove(&3);
    assert_eq!(
        session_is_live(&mut game, &universe, false),
        Some(true),
        "winding down alone"
    );
    assert_eq!(session_is_live(&mut game, &universe, true), Some(false));
    universe.insert(4, process(ProcessKind::Unknown, None, &cgroup));
    assert_eq!(
        session_is_live(&mut game, &universe, true),
        Some(true),
        "unread program"
    );
}

#[test]
fn a_process_is_signalled_only_inside_the_given_cgroups() {
    assert!(cgroup_within(
        "/user.slice/a.scope",
        &["/user.slice/a.scope"]
    ));
    assert!(cgroup_within(
        "/user.slice/a.scope/sub",
        &["/user.slice/a.scope"]
    ));
    assert!(!cgroup_within(
        "/user.slice/a.scope2",
        &["/user.slice/a.scope"]
    ));

    let mut child = std::process::Command::new("sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let pid = child.id();
    let own = std::fs::read_to_string(format!("/proc/{pid}/cgroup")).unwrap();
    let own = own.lines().find_map(|l| l.strip_prefix("0::")).unwrap();

    assert!(!signal_pid_in_cgroups(
        pid,
        &["/elsewhere.scope"],
        libc::SIGKILL
    ));
    assert!(
        child.try_wait().unwrap().is_none(),
        "outside the cgroups: left alone"
    );
    assert!(signal_pid_in_cgroups(pid, &[own], libc::SIGKILL));
    assert!(
        child.wait().unwrap().code().is_none(),
        "killed by the signal"
    );
}

#[test]
fn a_game_joins_a_running_prefix_only_on_the_same_proton() {
    let temp = tempfile::tempdir().unwrap();
    let prefix = temp.path().join("prefix");
    std::fs::create_dir(&prefix).unwrap();
    let link = temp.path().join("link");
    std::os::unix::fs::symlink(&prefix, &link).unwrap();
    let running = [RunningGameSession {
        game_id: "a".to_string(),
        match_prefix_path: Some(prefix.to_string_lossy().into_owned()),
        proton: "/proton/GE-Proton10".to_string(),
        ..Default::default()
    }];
    let ge10 = "/proton/GE-Proton10";

    let link = link.to_string_lossy();
    assert_eq!(occupant(&running, &link, ge10), PrefixOccupant::SameProton);
    assert_eq!(
        occupant(&running, &format!("{link}/"), ge10),
        PrefixOccupant::SameProton
    );
    assert_eq!(
        occupant(&running, &link, "/proton/GE-Proton9"),
        PrefixOccupant::OtherProton
    );
    let other = temp.path().join("other");
    assert_eq!(
        occupant(&running, &other.to_string_lossy(), ge10),
        PrefixOccupant::Nobody
    );
}

#[tokio::test]
async fn output_survives_bytes_that_are_not_utf8_and_long_lines() {
    let mut input = b"first\n\xcf\xf0\xe8\xe2\xe5\xf2\r\n".to_vec();
    input.extend(std::iter::repeat_n(b'x', MAX_OUTPUT_LINE + 100));
    input.extend_from_slice(b"\nlast");
    let mut lines = Vec::new();
    for_each_output_line(input.as_slice(), |line| lines.push(line)).await;

    assert_eq!(lines.len(), 4);
    assert_eq!(lines[0], "first");
    assert_eq!(lines[1], "\u{fffd}".repeat(6));
    assert_eq!(
        lines[2].chars().filter(|c| *c == 'x').count(),
        MAX_OUTPUT_LINE
    );
    assert!(lines[2].ends_with('…'));
    assert_eq!(lines[3], "last");
}

#[test]
fn launch_claim_is_exclusive_until_dropped() {
    let claim = LaunchClaim::try_claim("test-launch-claim");
    assert!(claim.is_some(), "first claim must win");
    assert!(
        LaunchClaim::try_claim("test-launch-claim").is_none(),
        "second claim must lose while the first is held"
    );
    assert!(
        LaunchClaim::try_claim("test-launch-claim-other").is_some(),
        "claims on other game ids must be independent"
    );
    drop(claim);
    assert!(
        LaunchClaim::try_claim("test-launch-claim").is_some(),
        "the claim must be released on drop"
    );
}

#[test]
fn session_finalize_claim_is_exclusive_and_gates_removal() {
    let key = ("test-finalize-claim".to_string(), current_epoch_seconds());
    assert!(claim_session_finalize(&key), "first claim must win");
    assert!(!claim_session_finalize(&key), "second claim must lose");
    assert!(
        !session_finalize_done(&key),
        "removal must stay blocked until the finalize is marked done"
    );
    mark_session_finalized(&key);
    assert!(session_finalize_done(&key));
    assert!(
        !claim_session_finalize(&key),
        "late claim must lose after finalize"
    );
    assert!(
        session_finalize_done(&key),
        "a losing late claim must not clobber the finalized flag"
    );
}

#[tokio::test]
async fn sessions_monitor_parks_with_zero_idle_wakeups() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let wake = Arc::new(tokio::sync::Notify::new());
    let sync_calls = Arc::new(AtomicUsize::new(0));
    let release_calls = Arc::new(AtomicUsize::new(0));

    let handle = {
        let wake = wake.clone();
        let sync_calls = sync_calls.clone();
        let release_calls = release_calls.clone();
        tokio::spawn(async move {
            run_sessions_monitor_loop(
                &wake,
                || {
                    sync_calls.fetch_add(1, Ordering::SeqCst);
                    async { Ok((Vec::new(), 0)) }
                },
                || {
                    release_calls.fetch_add(1, Ordering::SeqCst);
                    async {}
                },
            )
            .await;
        })
    };

    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(sync_calls.load(Ordering::SeqCst), 1);
    assert_eq!(release_calls.load(Ordering::SeqCst), 2);

    // Remaining idle must not trigger any periodic polling wakeups.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(sync_calls.load(Ordering::SeqCst), 1);
    assert_eq!(release_calls.load(Ordering::SeqCst), 2);

    // Explicitly waking the monitor triggers an immediate sync.
    wake.notify_one();
    tokio::time::sleep(Duration::from_millis(40)).await;
    assert_eq!(sync_calls.load(Ordering::SeqCst), 2);
    assert_eq!(release_calls.load(Ordering::SeqCst), 3);

    handle.abort();
}

#[test]
fn bounded_utf8_read_accepts_up_to_limit_and_rejects_oversized_input() {
    assert_eq!(
        read_bounded_utf8(b"/user.slice/app.scope\n".as_slice(), 22),
        Some("/user.slice/app.scope\n".to_string())
    );
    assert_eq!(
        read_bounded_utf8(b"abcdef".as_slice(), 6),
        Some("abcdef".to_string())
    );
    assert_eq!(read_bounded_utf8(b"abcdefg".as_slice(), 6), None);
    assert_eq!(read_bounded_utf8([0xff, 0xfe].as_slice(), 16), None);

    struct CountingReader {
        remaining: usize,
        read_total: usize,
    }
    impl io::Read for CountingReader {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = buf.len().min(self.remaining);
            buf[..n].fill(b'a');
            self.remaining -= n;
            self.read_total += n;
            Ok(n)
        }
    }

    let mut huge = CountingReader {
        remaining: 1024 * 1024,
        read_total: 0,
    };
    assert_eq!(read_bounded_utf8(&mut huge, 64), None);
    assert_eq!(huge.read_total, 65);
}
