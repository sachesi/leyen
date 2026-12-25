use super::{read_prefix_dep_state_checked, save_prefix_dep_state, upsert_installed_dep};
use leyen_model::deps::{DEP_STATE_VERSION, InstalledDependency, PrefixDependencyState};
use std::fs;
use std::path::PathBuf;

fn temp_prefix() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "leyen-deps-test-{}",
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

#[test]
fn save_stamps_current_schema_version() {
    let prefix = temp_prefix();
    let prefix_str = prefix.to_string_lossy().to_string();

    // Pass a state with a stale version; the writer must stamp current
    // regardless of what the caller handed it.
    let stale = PrefixDependencyState {
        version: 0,
        ..PrefixDependencyState::default()
    };
    save_prefix_dep_state(&prefix_str, &stale).unwrap();

    let state = read_prefix_dep_state_checked(&prefix_str).unwrap();
    assert_eq!(state.version, DEP_STATE_VERSION);

    let _ = fs::remove_dir_all(prefix);
}

#[test]
fn checked_read_refuses_newer_schema_version() {
    let prefix = temp_prefix();
    let prefix_str = prefix.to_string_lossy().to_string();

    let state_path = prefix.join(".leyen/deps/state.toml");
    fs::create_dir_all(state_path.parent().unwrap()).unwrap();
    fs::write(
        &state_path,
        format!("version = {}\n", DEP_STATE_VERSION + 1),
    )
    .unwrap();

    let err = read_prefix_dep_state_checked(&prefix_str).unwrap_err();
    assert!(err.to_string().contains("newer version of leyen"), "{err}");

    let _ = fs::remove_dir_all(prefix);
}

#[test]
fn installed_dep_merge_keeps_unique_records() {
    let prefix = temp_prefix();
    let prefix_str = prefix.to_string_lossy().to_string();

    save_prefix_dep_state(&prefix_str, &PrefixDependencyState::default()).unwrap();

    let first = InstalledDependency {
        created_files: vec!["drive_c/windows/system32/a.dll".to_string()],
        dll_overrides: vec!["a".to_string()],
        ..InstalledDependency::default()
    };
    upsert_installed_dep(&prefix_str, "test", &["base"], &first).unwrap();

    let second = InstalledDependency {
        created_files: vec!["drive_c/windows/system32/a.dll".to_string()],
        registered_dlls: vec!["a.dll".to_string()],
        touched_existing_files: true,
        ..InstalledDependency::default()
    };
    upsert_installed_dep(&prefix_str, "test", &["base"], &second).unwrap();

    let content =
        fs::read_to_string(prefix.join(".leyen/deps/state.toml")).expect("state file missing");
    assert!(content.contains("drive_c/windows/system32/a.dll"));
    assert!(content.contains("a.dll"));
    assert!(content.contains("touched_existing_files = true"));

    let _ = fs::remove_dir_all(prefix);
}

#[test]
fn concurrent_upserts_serialize_through_flock_without_data_loss() {
    let dir = tempfile::tempdir().unwrap();
    let prefix = dir.path().to_string_lossy().to_string();

    let handles: Vec<_> = (0..4)
        .map(|idx| {
            let prefix = prefix.clone();
            std::thread::spawn(move || {
                let dep_id = format!("dep-{idx}");
                let delta = InstalledDependency {
                    created_files: vec![format!("drive_c/windows/system32/lib{idx}.dll")],
                    ..InstalledDependency::default()
                };
                upsert_installed_dep(&prefix, &dep_id, &[], &delta).unwrap();
            })
        })
        .collect();

    for handle in handles {
        handle.join().unwrap();
    }

    let state = read_prefix_dep_state_checked(&prefix).unwrap();
    assert_eq!(state.installed.len(), 4);
    for idx in 0..4 {
        assert!(state.installed.contains_key(&format!("dep-{idx}")));
    }
}
