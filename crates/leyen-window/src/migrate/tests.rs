use super::migrate_desktop_entry;

#[test]
fn application_icon_moves_to_the_new_id() {
    let entry = "[Desktop Entry]\nExec=leyen run ly-1234\nIcon=com.github.sachesi.leyen\n";
    assert_eq!(
        migrate_desktop_entry(entry).as_deref(),
        Some("[Desktop Entry]\nExec=leyen run ly-1234\nIcon=io.github.sachesi.leyen\n")
    );
}

#[test]
fn managed_icon_path_moves_to_the_new_file_name() {
    let entry = "Icon=/home/u/.local/share/icons/hicolor/256x256/apps/com.github.sachesi.leyen.game-1.png\nName=A";
    assert_eq!(
        migrate_desktop_entry(entry).as_deref(),
        Some(
            "Icon=/home/u/.local/share/icons/hicolor/256x256/apps/io.github.sachesi.leyen.game-1.png\nName=A"
        )
    );
}

#[test]
fn entry_without_the_old_id_is_left_alone() {
    assert_eq!(
        migrate_desktop_entry("Icon=io.github.sachesi.leyen\nComment=com.github.sachesi.leyen\n"),
        None
    );
}
