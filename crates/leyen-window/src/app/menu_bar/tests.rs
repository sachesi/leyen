use std::collections::HashSet;

use leyen_ipc::RunningGameSnapshot;
use leyen_model::models::{Game, GameGroup, GlobalSettings, LibraryItem};
use meridian_toolkit::testing::AppDriver;

use crate::app::{Leyen, MAIN_WINDOW_SIZE, Message, Screen};
use crate::app_about;
use crate::game_form::GameForm;
use crate::library::Shelf;

struct ItemInfo {
    id: u32,
    enabled: bool,
    accelerator: Option<String>,
}

fn game(id: &str, title: &str) -> Game {
    Game {
        id: id.to_string(),
        leyen_id: format!("L{id}"),
        title: title.to_string(),
        ..Game::default()
    }
}

fn sample_shelf() -> Shelf {
    Shelf {
        items: vec![
            LibraryItem::Game(game("a", "Alpha")),
            LibraryItem::Group(GameGroup {
                id: "g".to_string(),
                title: "Valve".to_string(),
                games: vec![game("h", "Half-Life")],
                ..GameGroup::default()
            }),
        ],
        icons: HashSet::new(),
    }
}

fn driver_with(shelf: Shelf, running: Vec<RunningGameSnapshot>) -> AppDriver<Leyen> {
    let mut driver = AppDriver::with_about(
        app_about(),
        MAIN_WINDOW_SIZE.0 as f32,
        MAIN_WINDOW_SIZE.1 as f32,
        Leyen::idle,
    );
    driver.send(Message::Loaded(Ok(shelf), running));
    driver
}

fn find_item(driver: &AppDriver<Leyen>, menu_label: &str, item_label: &str) -> ItemInfo {
    let snapshot = driver.app_menu_snapshot().expect("global menu snapshot");
    let menu = snapshot
        .menus
        .iter()
        .find(|m| m.label == menu_label)
        .unwrap_or_else(|| panic!("menu {menu_label:?} missing"));
    let item = menu
        .items
        .iter()
        .find(|i| i.label == item_label)
        .unwrap_or_else(|| panic!("item {item_label:?} missing in {menu_label:?}"));
    ItemInfo {
        id: item.id,
        enabled: item.enabled,
        accelerator: item.accelerator.clone(),
    }
}

#[test]
fn publishes_app_library_and_window_menus() {
    let driver = driver_with(sample_shelf(), Vec::new());
    let snapshot = driver.app_menu_snapshot().expect("global menu snapshot");
    let labels: Vec<&str> = snapshot.menus.iter().map(|m| m.label.as_str()).collect();
    assert_eq!(labels, vec!["Leyen", "Library", "Window"]);

    let prefs = find_item(&driver, "Leyen", "Preferences");
    assert!(prefs.enabled);
    assert_eq!(prefs.accelerator.as_deref(), Some("Ctrl+,"));

    let add_game = find_item(&driver, "Library", "Add Game");
    assert!(add_game.enabled);
    assert_eq!(add_game.accelerator.as_deref(), Some("Ctrl+N"));

    let search = find_item(&driver, "Library", "Search Games");
    assert!(search.enabled);
    assert_eq!(search.accelerator.as_deref(), Some("Ctrl+F"));

    let clear = find_item(&driver, "Library", "Clear Search");
    assert!(!clear.enabled);
}

#[test]
fn search_disabled_on_empty_library_and_activations_work() {
    let mut empty = driver_with(Shelf::default(), Vec::new());
    assert!(!find_item(&empty, "Library", "Search Games").enabled);
    assert!(!find_item(&empty, "Library", "Clear Search").enabled);

    let logs = find_item(&empty, "Window", "Logs");
    assert!(empty.activate_global_menu_item(logs.id));
    assert_eq!(empty.window_count(), 2);

    let mut loaded = driver_with(sample_shelf(), Vec::new());
    let search = find_item(&loaded, "Library", "Search Games");
    assert!(loaded.activate_global_menu_item(search.id));
    assert!(loaded.with(|app| app.search_open));
    assert!(find_item(&loaded, "Library", "Clear Search").enabled);

    // Activating Search Games from the menu again closes and clears search.
    loaded.send(Message::Search("alpha".to_string()));
    let search_again = find_item(&loaded, "Library", "Search Games");
    assert!(loaded.activate_global_menu_item(search_again.id));
    assert!(loaded.with(|app| !app.search_open && app.search.is_empty()));
    assert!(!find_item(&loaded, "Library", "Clear Search").enabled);

    // Re-open search and clear via Clear Search as well.
    let reopen = find_item(&loaded, "Library", "Search Games");
    assert!(loaded.activate_global_menu_item(reopen.id));
    assert!(loaded.with(|app| app.search_open));
    let clear = find_item(&loaded, "Library", "Clear Search");
    assert!(loaded.activate_global_menu_item(clear.id));
    assert!(loaded.with(|app| !app.search_open));
}

#[test]
fn group_and_form_screens_update_library_menu_items() {
    let running = vec![RunningGameSnapshot {
        game_id: "a".to_string(),
        leyen_id: "La".to_string(),
        pid: 42,
        started_at_epoch_seconds: 0,
        tracked_pid_count: 1,
    }];
    let mut driver = driver_with(sample_shelf(), running);
    assert!(find_item(&driver, "Window", "Running Games (1)").enabled);

    driver.press("Valve");
    assert!(find_item(&driver, "Library", "Edit Group").enabled);

    let form = GameForm::adding(
        GlobalSettings::default(),
        None,
        Vec::new(),
        "ABCDEFGH".to_string(),
        false,
    );
    driver.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(form))))));
    let save = find_item(&driver, "Library", "Save");
    assert!(!save.enabled);
    assert_eq!(save.accelerator.as_deref(), Some("Ctrl+S"));
    assert!(!find_item(&driver, "Library", "Search Games").enabled);
}

#[test]
fn standalone_window_menu_exposes_folded_submenus_and_preferences() {
    let mut driver = driver_with(sample_shelf(), Vec::new());
    driver.set_global_menu_active(false);
    driver.press("Window Menu");
    assert!(driver.shows("Library"));
    assert!(driver.shows("Window"));
    assert!(driver.shows("Preferences"));
}
