use super::unit_name;

#[test]
fn one_prefix_has_one_holder_however_it_is_spelled() {
    let dir = tempfile::tempdir().unwrap();
    let prefix = dir.path().join("pfx");
    std::fs::create_dir(&prefix).unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink(&prefix, &link).unwrap();

    let plain = unit_name(prefix.to_str().unwrap());
    assert_eq!(unit_name(&format!("{}/", prefix.display())), plain);
    assert_eq!(unit_name(link.to_str().unwrap()), plain);
    // A prefix that is not there yet, or no longer, still loses the slash.
    assert_eq!(unit_name("/nowhere/pfx/"), unit_name("/nowhere/pfx"));
    assert_ne!(unit_name("/nowhere/pfx"), plain);
}
