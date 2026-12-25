use super::*;

#[test]
fn a_suggested_prefix_follows_the_title_until_it_is_edited() {
    let mut suggestion = PrefixSuggestion::new("/prefixes/default", "");
    let prefix = suggestion.toggled(true, "", "Half Life");
    assert_eq!(prefix, "/prefixes/half-life");
    let prefix = suggestion.title_changed(&prefix, "Half-Life 2");
    assert_eq!(prefix, "/prefixes/half-life-2");
    assert_eq!(suggestion.title_changed("/mine", "Portal"), "/mine");
}

#[test]
fn switching_the_prefix_off_and_on_brings_back_what_was_typed() {
    let mut suggestion = PrefixSuggestion::new("/prefixes", "");
    assert_eq!(suggestion.toggled(false, "/games/pfx", "Game"), "");
    assert_eq!(suggestion.toggled(true, "", "Game"), "/games/pfx");
}

#[test]
fn a_folder_is_shared_once_and_starts_read_only() {
    let mut folders = Vec::new();
    edit_folders(&mut folders, FolderEdit::Add(" /mods ".to_string()));
    edit_folders(&mut folders, FolderEdit::Add("/mods".to_string()));
    assert_eq!(folders.len(), 1);
    assert!(!folders[0].writable);
    edit_folders(&mut folders, FolderEdit::Writable(0, true));
    assert!(folders[0].writable);
    edit_folders(&mut folders, FolderEdit::Remove(0));
    assert!(folders.is_empty());
}

#[test]
fn an_icon_backup_puts_the_previous_icon_back() {
    let dir = tempfile::tempdir().unwrap();
    let edited = dir.path().join("edited.png");
    let added = dir.path().join("added.png");
    std::fs::write(&edited, b"old").unwrap();
    let mut looping = meridian_loop::Loop::new().unwrap();
    let done = std::rc::Rc::new(std::cell::Cell::new(false));
    let finished = done.clone();
    let (first, second) = (edited.clone(), added.clone());
    meridian_loop::spawn(async move {
        let backup = IconBackup::take(first.clone()).await;
        std::fs::write(&first, b"new").unwrap();
        backup.restore().await;
        let backup = IconBackup::take(second.clone()).await;
        std::fs::write(&second, b"new").unwrap();
        backup.restore().await;
        finished.set(true);
    });
    looping.turn_until(|| done.get());
    assert_eq!(std::fs::read(&edited).unwrap(), b"old");
    assert!(!added.exists());
}

#[test]
fn zbus_block_on_does_not_trap_shared_bus_on_parked_tokio_runtime() {
    let inside_tokio = zbus::block_on(async { tokio::runtime::Handle::try_current().is_ok() });
    assert!(
        !inside_tokio,
        "zbus::block_on must not enter a single-threaded tokio runtime that parks the shared session bus after startup"
    );
}
