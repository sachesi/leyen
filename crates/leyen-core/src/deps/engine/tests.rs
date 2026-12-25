use super::{
    FileFingerprint, PrefixSnapshot, collect_bounded_stderr, diff_snapshots, dll_overrides,
    forget_winetricks_verb, overrides_to_remove, remove_created_files, stderr_tail,
    uninstall_entries, verbs_to_forget, windows_command, winetricks_known_dll_overrides,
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
