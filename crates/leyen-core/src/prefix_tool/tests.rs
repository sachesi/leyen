use super::{PrefixProgram, is_running_in, running};

#[test]
fn a_prefix_is_in_use_however_its_path_is_spelled() {
    let dir = tempfile::tempdir().unwrap();
    let prefix = dir.path().join("pfx");
    std::fs::create_dir(&prefix).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&prefix, &link).unwrap();
    let unit = "leyen-tool-spelling.scope";
    running().insert(
        unit.to_string(),
        PrefixProgram {
            unit: unit.to_string(),
            prefix: link.to_string_lossy().into_owned(),
            label: "winecfg".to_string(),
        },
    );

    let in_use = is_running_in(&prefix.to_string_lossy());
    let with_slash = is_running_in(&format!("{}/", prefix.display()));
    let other = is_running_in(&dir.path().to_string_lossy());
    running().remove(unit);

    assert!(in_use);
    assert!(with_slash);
    assert!(!other);
}
