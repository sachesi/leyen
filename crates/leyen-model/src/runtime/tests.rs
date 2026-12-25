use super::remove_umu_runtimes;

#[test]
fn every_runtime_goes_and_nothing_else() {
    let temp = tempfile::tempdir().unwrap();
    let umu = temp.path().join("umu");
    let outside = temp.path().join("outside");
    for runtime in ["steamrt3", "steamrt4"] {
        std::fs::create_dir_all(umu.join(runtime).join("var")).unwrap();
    }
    std::fs::create_dir_all(&outside).unwrap();
    std::os::unix::fs::symlink(&outside, umu.join("steamrt3-arm64")).unwrap();
    std::fs::write(umu.join("umu-shim"), "").unwrap();

    assert_eq!(remove_umu_runtimes(&umu).unwrap(), 3);
    let left: Vec<_> = std::fs::read_dir(&umu)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(left, ["umu-shim"]);
    assert!(outside.is_dir(), "a link is removed, not followed");
    assert_eq!(remove_umu_runtimes(&umu).unwrap(), 0);
}
