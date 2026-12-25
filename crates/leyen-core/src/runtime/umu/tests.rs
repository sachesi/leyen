use super::{UmuReservation, exchange, keep_if_sha256, replace_unless_used};

#[test]
fn an_update_swaps_the_install_in_one_step() {
    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join("staged");
    let installed = dir.path().join("umu");
    std::fs::create_dir(&staged).unwrap();
    std::fs::create_dir(&installed).unwrap();
    std::fs::write(staged.join("umu-run"), "new").unwrap();
    std::fs::write(installed.join("umu-run"), "old").unwrap();

    exchange(&staged, &installed).unwrap();
    assert_eq!(
        std::fs::read_to_string(installed.join("umu-run")).unwrap(),
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(staged.join("umu-run")).unwrap(),
        "old"
    );
}

#[test]
fn an_update_waits_for_a_launch_being_set_up() {
    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join("staged");
    let installed = dir.path().join("umu");
    std::fs::create_dir(&staged).unwrap();
    std::fs::create_dir(&installed).unwrap();
    std::fs::write(installed.join("umu-run"), "old").unwrap();

    // Programs and games other tests register are not this test's.
    let launch = UmuReservation::reserve();
    assert!(replace_unless_used(&staged, &installed, || false).is_err());
    assert!(installed.join("umu-run").exists(), "the install stays");
    drop(launch);
    replace_unless_used(&staged, &installed, || false).unwrap();
    assert!(staged.join("umu-run").exists(), "swapped once it is free");
}

#[test]
fn a_download_is_kept_only_with_the_pinned_digest() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("winetricks");
    // SHA-256 of "abc".
    let abc = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    std::fs::write(&path, b"abc").unwrap();
    keep_if_sha256(&path, abc).unwrap();
    assert!(path.exists());

    std::fs::write(&path, b"abd").unwrap();
    assert!(keep_if_sha256(&path, abc).is_err());
    assert!(!path.exists(), "a mismatched download is removed");
}
