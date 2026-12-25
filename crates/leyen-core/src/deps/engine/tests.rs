use super::{
    FileFingerprint, PrefixSnapshot, collect_bounded_stderr, diff_snapshots, dll_overrides,
    forget_winetricks_verb, overrides_to_remove, remove_created_files, snapshot_prefix,
    stderr_tail, uninstall_entries, verbs_to_forget, windows_command,
    winetricks_known_dll_overrides,
};
use leyen_model::deps::{InstalledDependency, PrefixDependencyState};
use std::collections::BTreeMap;

#[test]
fn proton_copying_its_own_files_again_is_not_a_change() {
    let snapshot = |files: &[(&str, u64, u64)]| PrefixSnapshot {
        files: files
            .iter()
            .map(|&(path, len, modified_epoch_seconds)| {
                let fingerprint = FileFingerprint {
                    len,
                    modified_epoch_seconds,
                };
                (path.to_string(), fingerprint)
            })
            .collect(),
        proton_files: ["drive_c/windows/system32/d3d11.dll", "version"]
            .map(str::to_string)
            .into(),
        ..PrefixSnapshot::default()
    };
    let before = snapshot(&[
        ("drive_c/windows/system32/d3d11.dll", 100, 1),
        ("version", 15, 1),
    ]);

    let recopied = snapshot(&[
        ("drive_c/windows/system32/d3d11.dll", 100, 2),
        ("version", 15, 2),
        ("drive_c/windows/Fonts/tahoma.ttf", 50, 2),
    ]);
    let changes = diff_snapshots(&before, &recopied);
    assert_eq!(changes.created_files, ["drive_c/windows/Fonts/tahoma.ttf"]);
    assert!(!changes.touched_existing_files);

    let replaced = snapshot(&[
        ("drive_c/windows/system32/d3d11.dll", 120, 2),
        ("version", 15, 2),
    ]);
    assert!(diff_snapshots(&before, &replaced).touched_existing_files);
}

#[test]
fn overrides_are_read_from_their_own_registry_key() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("user.reg"),
        "[Software\\\\Wine\\\\Direct3D] 1\n\"renderer\"=\"vulkan\"\n\n\
         [Software\\\\Wine\\\\DllOverrides] 2\n#time=1\n\"*vcruntime140\"=\"native,builtin\"\n\
         \"d3d11\"=\"native\"\n\n[Software\\\\Wine\\\\Fonts] 3\n\"x\"=\"y\"\n",
    )
    .unwrap();
    let names: Vec<String> = dll_overrides(dir.path().to_str().unwrap())
        .into_iter()
        .collect();
    assert_eq!(names, ["*vcruntime140", "d3d11"]);
}

#[test]
fn a_verb_another_component_logged_too_stays_in_the_log() {
    let with = |verbs: &[&str]| InstalledDependency {
        winetricks_verbs: verbs.iter().map(|verb| verb.to_string()).collect(),
        ..InstalledDependency::default()
    };
    let state = PrefixDependencyState {
        installed: BTreeMap::from([
            (
                "vcredist2019".to_string(),
                with(&["ucrtbase2019", "vcrun2019"]),
            ),
            (
                "vcredist2015".to_string(),
                with(&["ucrtbase2019", "vcrun2015"]),
            ),
        ]),
        ..PrefixDependencyState::default()
    };
    assert_eq!(verbs_to_forget(&state, "vcredist2019"), ["vcrun2019"]);
}

#[test]
fn uninstall_entries_are_read_from_both_registry_views() {
    let dir = tempfile::tempdir().unwrap();
    let prefix = dir.path().to_str().unwrap();
    std::fs::write(
        dir.path().join("system.reg"),
        concat!(
            "[Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\{9D36}] 1\n",
            "\"DisplayName\"=\"Runtime x64\"\n",
            "\"UninstallString\"=str(2):\"MsiExec.exe /I{9D36}\"\n",
            "\"WindowsInstaller\"=dword:00000001\n\n",
            "[Software\\\\Wow6432Node\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\{a11e}] 1\n",
            "\"DisplayName\"=\"Redistributable x86\"\n",
            "\"QuietUninstallString\"=\"\\\"C:\\\\ProgramData\\\\Package Cache\\\\{a11e}\\\\VC_redist.x86.exe\\\" /uninstall /quiet\"\n\n",
            "[Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\{9D36}\\\\Sub] 1\n",
            "\"DisplayName\"=\"not an entry\"\n",
        ),
    )
    .unwrap();
    let entries = uninstall_entries(prefix);
    let keys: Vec<&str> = entries.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{9D36}",
            "Software\\Wow6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\{a11e}",
        ]
    );
    let msi = &entries[keys[0]];
    assert!(msi.msi && msi.quiet_command.is_none() && msi.name == "Runtime x64");
    let bundle = &entries[keys[1]];
    let (program, args) =
        windows_command(prefix, bundle.quiet_command.as_deref().unwrap()).unwrap();
    assert_eq!(
        program,
        dir.path()
            .join("drive_c/ProgramData/Package Cache/{a11e}/VC_redist.x86.exe")
    );
    assert_eq!(args, ["/uninstall", "/quiet"]);
}

#[test]
fn an_override_another_component_set_too_is_kept() {
    let with = |dlls: &[&str]| InstalledDependency {
        dll_overrides: dlls.iter().map(|dll| dll.to_string()).collect(),
        ..InstalledDependency::default()
    };
    let state = PrefixDependencyState {
        installed: BTreeMap::from([
            ("dotnet40".to_string(), with(&["mscoree"])),
            ("dotnet48".to_string(), with(&["mscoree", "fusion"])),
        ]),
        ..PrefixDependencyState::default()
    };

    assert_eq!(overrides_to_remove(&state, "dotnet48"), vec!["fusion"]);
    assert!(overrides_to_remove(&state, "dotnet40").is_empty());
}

#[test]
fn an_earlier_record_removes_only_what_its_verb_set() {
    let with = |dlls: &[&str]| InstalledDependency {
        dll_overrides: dlls.iter().map(|dll| dll.to_string()).collect(),
        ..InstalledDependency::default()
    };
    let state = PrefixDependencyState {
        installed: BTreeMap::from([
            (
                "qedit".to_string(),
                with(&["qasf", "qcap", "qdvd", "qedit"]),
            ),
            ("qcap".to_string(), with(&["*qcap"])),
        ]),
        ..PrefixDependencyState::default()
    };

    assert_eq!(overrides_to_remove(&state, "qedit"), vec!["*qedit"]);
    assert_eq!(overrides_to_remove(&state, "qcap"), vec!["*qcap"]);
}

#[test]
fn winetricks_overrides_are_named_as_winetricks_writes_them() {
    assert_eq!(winetricks_known_dll_overrides("qcap"), vec!["*qcap"]);
    assert_eq!(
        winetricks_known_dll_overrides("d3dx11_43"),
        vec!["*d3dx11_43"]
    );
    assert_eq!(winetricks_known_dll_overrides("d3dx9").len(), 20);
    assert!(winetricks_known_dll_overrides("dsdmo").is_empty());
}

#[test]
fn a_failure_message_keeps_the_last_lines() {
    let output: String = (1..=30).map(|n| format!("line {n}\n")).collect();
    let tail = stderr_tail(output.as_bytes());
    assert!(tail.starts_with("line 21\n"), "{tail}");
    assert!(tail.ends_with("line 30"), "{tail}");
    assert_eq!(stderr_tail(b"  only\n"), "only");
}

#[test]
fn a_forgotten_verb_leaves_the_others_in_the_log() {
    let prefix = tempfile::tempdir().unwrap();
    let log = prefix.path().join("winetricks.log");
    std::fs::write(&log, "vcrun2019\nd3dx9\nvcrun2019\ncorefonts\n").unwrap();

    forget_winetricks_verb(prefix.path().to_str().unwrap(), "vcrun2019").unwrap();
    assert_eq!(std::fs::read_to_string(&log).unwrap(), "d3dx9\ncorefonts\n");
}

#[test]
fn a_tracked_file_behind_a_linked_folder_is_not_removed() {
    let root = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let outside = home.path().join("save.dat");
    std::fs::write(&outside, b"keep").unwrap();
    let prefix = root.path().join("pfx");
    std::fs::create_dir_all(prefix.join("drive_c/users/me")).unwrap();
    std::os::unix::fs::symlink(home.path(), prefix.join("drive_c/users/me/Documents")).unwrap();
    std::fs::write(prefix.join("drive_c/own.dll"), b"x").unwrap();

    let prefix_str = prefix.to_str().unwrap();
    assert!(
        remove_created_files(
            prefix_str,
            &["drive_c/users/me/Documents/save.dat".to_string()]
        )
        .is_err()
    );
    assert!(outside.exists());

    remove_created_files(prefix_str, &["drive_c/own.dll".to_string()]).unwrap();
    assert!(!prefix.join("drive_c/own.dll").exists());
}

#[test]
fn snapshot_prefix_skips_symlinks_and_handles_proton_pfx_loop() {
    let root = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    std::fs::write(outside.path().join("host_secret.txt"), b"outside").unwrap();

    let prefix = root.path().join("game-prefix");
    std::fs::create_dir_all(prefix.join("drive_c/Program Files/Game")).unwrap();
    std::fs::create_dir_all(prefix.join("drive_c/users/steamuser/AppData/Roaming")).unwrap();
    std::fs::create_dir_all(prefix.join("drive_c/users/steamuser/Documents")).unwrap();
    std::fs::write(prefix.join("drive_c/Program Files/Game/app.dll"), b"dll").unwrap();
    std::fs::write(
        prefix.join("drive_c/users/steamuser/AppData/Roaming/cfg.ini"),
        b"cfg",
    )
    .unwrap();

    // Real umu/Proton prefixes contain self-looping `pfx -> .`, intra-prefix
    // user aliases, links to host folders, and Proton DLL links.
    std::os::unix::fs::symlink(".", prefix.join("pfx")).unwrap();
    std::os::unix::fs::symlink("steamuser", prefix.join("drive_c/users/player")).unwrap();
    std::os::unix::fs::symlink(
        "./AppData/Roaming",
        prefix.join("drive_c/users/steamuser/Application Data"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        outside.path(),
        prefix.join("drive_c/users/steamuser/External"),
    )
    .unwrap();
    std::os::unix::fs::symlink(
        prefix.join("drive_c/missing.dll"),
        prefix.join("drive_c/dangling.dll"),
    )
    .unwrap();
    std::os::unix::fs::symlink("loop_b", prefix.join("drive_c/loop_a")).unwrap();
    std::os::unix::fs::symlink("loop_a", prefix.join("drive_c/loop_b")).unwrap();

    let snap = snapshot_prefix(prefix.to_str().unwrap())
        .expect("snapshot must not follow symlinks or fail on pfx -> . loop");

    let keys: Vec<&str> = snap.files.keys().map(String::as_str).collect();
    assert_eq!(
        keys,
        [
            "drive_c/Program Files/Game/app.dll",
            "drive_c/users/steamuser/AppData/Roaming/cfg.ini",
        ]
    );

    // Simulated installer creates a file inside the prefix while symlinks stay
    // in place: diff tracks only the real path and cleanup removes it safely.
    let added = prefix.join("drive_c/Program Files/Game/vcruntime140.dll");
    std::fs::write(&added, b"vc").unwrap();
    let after = snapshot_prefix(prefix.to_str().unwrap()).unwrap();
    let changes = diff_snapshots(&snap, &after);
    assert_eq!(
        changes.created_files,
        ["drive_c/Program Files/Game/vcruntime140.dll"]
    );
    remove_created_files(prefix.to_str().unwrap(), &changes.created_files).unwrap();
    assert!(!added.exists());
    assert!(outside.path().join("host_secret.txt").exists());
}

#[tokio::test]
async fn bounded_stderr_collector_caps_memory_and_preserves_tail() {
    let mut input = Vec::new();
    for i in 1..=200 {
        input.extend_from_slice(format!("line {i}\n").as_bytes());
    }
    input.extend(std::iter::repeat_n(b'x', 16 * 1024));
    input.push(b'\n');

    let collected = collect_bounded_stderr(input.as_slice(), None).await;
    assert!(collected.len() <= 10 * (4 * 1024 + 1));

    let tail = stderr_tail(&collected);
    let lines: Vec<&str> = tail.lines().collect();
    assert_eq!(lines.len(), 10);
    assert_eq!(lines[0], "line 192");
    assert_eq!(lines[8], "line 200");
    assert_eq!(lines[9].len(), 4 * 1024);
}

#[test]
fn bench_prefix_snapshot_diff_registry_and_cleanup() {
    use std::fmt::Write as _;
    use std::time::Instant;

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let prefix = root.to_str().unwrap();

    // Build a synthetic Wine prefix with 3,000 files across nested dirs.
    let subdirs = [
        "drive_c/windows/system32",
        "drive_c/windows/syswow64",
        "drive_c/windows/Fonts",
        "drive_c/Program Files/Common/Shared",
        "drive_c/Program Files (x86)/Runtime/Lib",
        "drive_c/users/steamuser/AppData/Local/Vendor",
    ];
    for sub in &subdirs {
        std::fs::create_dir_all(root.join(sub)).unwrap();
    }
    for i in 0..3000 {
        let sub = subdirs[i % subdirs.len()];
        std::fs::write(root.join(sub).join(format!("mod_{i:04}.dll")), b"MZ00").unwrap();
    }

    // Build a ~4 MB synthetic system.reg with 15,000 unrelated keys and 30 uninstall entries.
    let mut sys_reg = String::with_capacity(4 * 1024 * 1024);
    for i in 0..15_000 {
        let _ = writeln!(
            sys_reg,
            "[Software\\\\Classes\\\\CLSID\\\\{{00000000-0000-0000-0000-{i:012}}}] 1700000000\n\
             \"InprocServer32\"=\"C:\\\\windows\\\\system32\\\\combase_{i:05}.dll\"\n\
             \"ThreadingModel\"=\"Both\"\n"
        );
    }
    for i in 0..30 {
        let _ = writeln!(
            sys_reg,
            "[Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\{{APP-{i:04}}}] 1700000000\n\
             \"DisplayName\"=\"Sample Runtime {i}\"\n\
             \"WindowsInstaller\"=dword:00000001\n"
        );
    }
    std::fs::write(root.join("system.reg"), &sys_reg).unwrap();
    std::fs::write(
        root.join("user.reg"),
        "[Software\\\\Wine\\\\DllOverrides] 1\n\"*d3dx9_43\"=\"native,builtin\"\n",
    )
    .unwrap();

    let t0 = Instant::now();
    let mut before = PrefixSnapshot::default();
    for _ in 0..3 {
        before = snapshot_prefix(prefix).unwrap();
    }
    let snap_ms = t0.elapsed().as_secs_f64() * 1000.0 / 3.0;
    assert_eq!(before.files.len(), 3000);
    assert_eq!(before.uninstall_entries.len(), 30);

    let mut after = PrefixSnapshot {
        files: before.files.clone(),
        proton_files: before.proton_files.clone(),
        dll_overrides: before.dll_overrides.clone(),
        winetricks_verbs: before.winetricks_verbs.clone(),
        uninstall_entries: before.uninstall_entries.clone(),
    };
    let mut created_list = Vec::with_capacity(1000);
    for i in 0..1000 {
        let rel = format!("drive_c/Program Files/Common/Shared/added_{i:04}.dll");
        std::fs::write(root.join(&rel), b"new").unwrap();
        after.files.insert(
            rel.clone(),
            FileFingerprint {
                len: 3,
                modified_epoch_seconds: 2,
            },
        );
        created_list.push(rel);
    }

    let t1 = Instant::now();
    let mut diff_count = 0usize;
    for _ in 0..50 {
        diff_count = diff_snapshots(&before, &after).created_files.len();
    }
    let diff_ms = t1.elapsed().as_secs_f64() * 1000.0 / 50.0;
    assert_eq!(diff_count, 1000);

    let t2 = Instant::now();
    let mut reg_count = 0usize;
    for _ in 0..10 {
        reg_count = uninstall_entries(prefix).len();
    }
    let reg_ms = t2.elapsed().as_secs_f64() * 1000.0 / 10.0;
    assert_eq!(reg_count, 30);

    let t3 = Instant::now();
    remove_created_files(prefix, &created_list).unwrap();
    let rm_ms = t3.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "BENCH_LEYEN_SNAPSHOT: snapshot_3k={snap_ms:.3}ms diff_4k={diff_ms:.3}ms uninstall_reg_4mb={reg_ms:.3}ms remove_1k={rm_ms:.3}ms"
    );
}
