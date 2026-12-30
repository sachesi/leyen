use leyen_model::models::{Game, GameGroup, GlobalSettings};
use meridian_toolkit::Role;
use meridian_toolkit::testing::AppDriver;

use super::*;

fn game(id: &str, title: &str) -> Game {
    Game {
        id: id.to_string(),
        leyen_id: format!("L{id}"),
        title: title.to_string(),
        ..Game::default()
    }
}

fn shelf() -> Shelf {
    Shelf {
        items: vec![
            LibraryItem::Game(game("a", "Alpha")),
            LibraryItem::Group(GameGroup {
                id: "g".to_string(),
                title: "Valve".to_string(),
                games: vec![game("h", "Half-Life"), game("p", "Portal")],
                ..GameGroup::default()
            }),
        ],
        icons: HashSet::new(),
    }
}

fn running(game_id: &str) -> RunningGameSnapshot {
    RunningGameSnapshot {
        game_id: game_id.to_string(),
        leyen_id: format!("L{game_id}"),
        pid: 42,
        started_at_epoch_seconds: 0,
        tracked_pid_count: 1,
    }
}

/// The window with the library read, nothing asked of a daemon or the disk.
fn window(running: Vec<RunningGameSnapshot>) -> AppDriver<Leyen> {
    let mut window = AppDriver::new(Leyen::idle);
    window.send(Message::Loaded(Ok(shelf()), running));
    window
}

#[test]
fn a_group_opens_on_a_page_of_its_games_and_back_leaves_it() {
    let mut window = window(Vec::new());
    assert!(window.shows("Valve"));
    assert!(window.shows("Alpha"));
    assert!(!window.shows("Portal"));
    window.press("Valve");
    assert!(window.shows("Half-Life"));
    assert!(window.shows("Portal"));
    assert_eq!(window.with(|app| app.screens.len()), 1);
    window.press("Back");
    assert!(window.with(|app| app.screens.is_empty()));
    assert!(!window.shows("Portal"));
    assert!(window.shows("Alpha"));
}

#[test]
fn search_opens_on_demand_finds_grouped_games_and_clears() {
    let mut window = window(Vec::new());
    assert!(!window.shows("Search games…"));
    window.press("Search Games");
    assert!(window.shows("Search games…"));
    window.type_into("Search games…", "portal");
    assert!(window.shows("Portal"));
    assert!(!window.shows("Alpha"));
    window.type_into("Search games…", "nothing like it");
    assert!(window.shows("No Results"));
    window.press("Clear Search");
    assert!(!window.shows("Search games…"));
    assert!(window.shows("Alpha"));

    // Ctrl+F toggles the Library search pill open and closed.
    window.send(Message::FocusSearch);
    assert!(window.shows("Search games…"));
    window.send(Message::Search("half".to_string()));
    assert!(window.shows("Half-Life"));
    assert!(!window.shows("Alpha"));
    window.send(Message::FocusSearch);
    assert!(!window.shows("Search games…"));
    assert!(window.shows("Alpha"));
    assert!(window.with(|app| !app.search_open && app.search.is_empty()));
}

#[test]
fn a_running_game_shows_it_and_cannot_be_deleted() {
    let mut window = window(vec![running("a")]);
    assert!(window.shows("Running"));
    assert!(window.shows("Stop Game"));
    window.send(Message::Delete("a".to_string()));
    assert!(window.shows("“Alpha” Is Running"));
    window.press("OK");
    assert!(!window.shows("“Alpha” Is Running"));
}

#[test]
fn deleting_a_game_asks_first() {
    let mut window = window(Vec::new());
    window.send(Message::Delete("a".to_string()));
    assert!(window.shows("Delete “Alpha”?"));
    window.press("Cancel");
    assert!(!window.shows("Delete “Alpha”?"));
    assert!(window.shows("Alpha"));
}

#[test]
fn a_custom_prefix_is_suggested_from_the_title_and_unsaved_back_asks_to_discard() {
    let mut window = window(Vec::new());
    let settings = GlobalSettings {
        default_prefix_path: "/prefixes/default".to_string(),
        available_proton_versions: vec!["Default".to_string()],
        ..GlobalSettings::default()
    };
    let form = GameForm::adding(settings, None, Vec::new(), "ABCDEFGH".to_string(), false);
    window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(form))))));
    assert!(window.shows("Add Game"));
    window.press("Game Identifiers");
    assert!(window.shows("ABCDEFGH"));
    window.type_into("Title", "Half-Life");
    window.press_as(Role::Switch, "Custom Prefix");
    assert_eq!(
        window.value_of("Prefix Path").as_deref(),
        Some("/prefixes/half-life")
    );
    window.press("Back");
    assert!(window.shows("Discard Changes?"));
    window.press("Keep Editing");
    assert!(!window.shows("Discard Changes?"));
    assert!(window.shows("Add Game"));
    window.press("Back");
    window.press("Discard");
    assert!(window.with(|app| app.screens.is_empty()));
    assert!(window.shows("Alpha"));
}

#[test]
fn preferences_tabs_search_and_secondary_windows_open_and_close() {
    let mut window = window(Vec::new());
    let settings = GlobalSettings {
        default_prefix_path: "/prefixes/default".to_string(),
        available_proton_versions: vec!["Default".to_string()],
        ..GlobalSettings::default()
    };
    window.send(Message::PreferencesOpened(Box::new(Preferences::new(
        settings, false,
    ))));
    assert!(window.shows("Preferences"));
    assert!(window.shows("Manage Dependencies"));
    window.send(Message::PreferencesSubpageOpened(Ok(Box::new(
        Dependencies::empty_for_test("/prefixes/default"),
    ))));
    assert!(window.shows("Search dependencies…"));
    window.press("Back");
    assert!(!window.shows("Search dependencies…"));
    assert!(window.shows("Preferences"));
    window.press("Sandbox");
    assert!(window.shows("Default Sandbox"));
    window.type_into("Search", "Repair");
    assert!(window.shows("Repair Runtime"));
    assert!(!window.shows("Default Prefix Path"));
    window.send(Message::ClosePreferences);
    assert!(!window.shows("Preferences"));

    assert_eq!(window.window_count(), 1);
    window.send(Message::ShowRunning);
    assert_eq!(window.window_count(), 2);
    assert!(window.shows("No Running Games"));
    window.send(Message::CloseRunning);
    assert_eq!(window.window_count(), 1);
}

#[test]
fn closing_while_a_game_runs_hides_the_window_instead_of_quitting() {
    let mut window = window(vec![running("a")]);
    assert!(!window.closed());
    window.send(Message::CloseRequested);
    assert!(window.with(|app| app.hidden));
    assert!(window.closed());
    window.send(Message::Show);
    assert!(!window.closed());
}

#[test]
fn secondary_windows_reopen_under_stable_keys() {
    let mut window = window(Vec::new());
    window.send(Message::ShowRunning);
    assert_eq!(window.window_count(), 2);
    window.send(Message::ShowLogs(None));
    assert_eq!(window.window_count(), 3);
    window.send(Message::CloseLogs);
    assert_eq!(window.window_count(), 2);
    window.send(Message::ShowLogs(None));
    assert_eq!(window.window_count(), 3);
    window.send(Message::CloseRunning);
    assert_eq!(window.window_count(), 2);
    window.send(Message::ShowRunning);
    assert_eq!(window.window_count(), 3);
}

#[test]
fn shortcut_sections_place_preferences_in_general_and_scope_search() {
    let mut window = AppDriver::new(Leyen::idle);
    window.send(Message::Loaded(Ok(Shelf::default()), Vec::new()));
    let empty_sections = window.with(Leyen::shortcut_sections);
    assert!(empty_sections.iter().any(|s| {
        s.title == "General" && s.shortcuts.iter().any(|(label, _)| label == "Preferences")
    }));
    assert!(
        !empty_sections
            .iter()
            .flat_map(|s| &s.shortcuts)
            .any(|(label, _)| label == "Search Games" || label == "Clear Search")
    );

    window.send(Message::Loaded(Ok(shelf()), Vec::new()));
    let loaded_sections = window.with(Leyen::shortcut_sections);
    assert!(loaded_sections.iter().any(|s| {
        s.title == "Library"
            && s.shortcuts.iter().any(|(label, _)| label == "Search Games")
            && s.shortcuts
                .iter()
                .any(|(label, keys)| label == "Clear Search" && keys == &["Escape"])
    }));

    let form = GameForm::adding(
        GlobalSettings::default(),
        None,
        Vec::new(),
        "ABCDEFGH".to_string(),
        false,
    );
    window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(form))))));
    let form_sections = window.with(Leyen::shortcut_sections);
    assert!(
        form_sections
            .iter()
            .any(|s| s.title == "Form" && s.shortcuts.iter().any(|(label, _)| label == "Save"))
    );
    assert!(
        !form_sections
            .iter()
            .flat_map(|s| &s.shortcuts)
            .any(|(label, _)| label == "Search Games" || label == "Clear Search")
    );
}

#[test]
fn description_and_toast_punctuation_follow_hig() {
    for id in [
        "empty-library-description",
        "no-results-library",
        "empty-group-description",
        "no-results-dependencies",
        "no-logs-description",
        "no-running-games-description",
    ] {
        let text = tr!(id);
        assert!(
            text.ends_with('.'),
            "empty-state description {id} must end with a period: {text:?}"
        );
    }
    for id in [
        "extra-folders-description",
        "game-section-description",
        "game-sandbox-description",
        "group-defaults-description",
        "preferences-tools-description",
        "new-game-defaults-description",
        "default-sandbox-description",
        "log-verbosity-description",
        "dep-cancelled",
        "dep-already-installed",
        "dep-removed-from-tracking",
        "systemd-required-launch",
        "prefix-program-running",
        "sandbox-pidns-failed",
    ] {
        let text = tr!(id);
        assert!(
            !text.ends_with('.'),
            "subtitle, section description, or single-sentence toast {id} must not end with a period: {text:?}"
        );
    }
}

#[test]
fn logs_copy_writes_visible_lines_to_clipboard() {
    let mut window = window(Vec::new());
    window.send(Message::ShowLogs(None));
    window.send(Message::Log(Log::Pulled {
        full: true,
        next: 2,
        entries: vec![
            leyen_ipc::LogEntry {
                timestamp: "2026-12-11T16:40:31Z".to_string(),
                game_id: String::new(),
                line: "[INFO] first".to_string(),
            },
            leyen_ipc::LogEntry {
                timestamp: "2026-12-11T16:40:32Z".to_string(),
                game_id: String::new(),
                line: "[INFO] second".to_string(),
            },
        ],
    }));
    window.send(Message::Log(Log::Copy));
    assert_eq!(
        window.clipboard_text(),
        Some("[16:40:31] [INFO] first\n[16:40:32] [INFO] second")
    );
}

#[test]
fn narrow_library_keeps_rows_visible_with_pinned_search() {
    let mut window = window(Vec::new());
    window.resize(360.0, 640.0);
    assert!(window.shows("Alpha"));
    assert!(window.shows("Valve"));
    window.press("Search Games");
    assert!(window.shows("Search games…"));
    assert!(window.shows("Alpha"));
    window.type_into("Search games…", "portal");
    assert!(window.shows("Portal"));
}

#[test]
fn locked_main_window_renders_all_views_cleanly() {
    let mut window = AppDriver::with_size(
        MAIN_WINDOW_SIZE.0 as f32,
        MAIN_WINDOW_SIZE.1 as f32,
        Leyen::idle,
    );
    window.send(Message::Loaded(Ok(shelf()), vec![running("a")]));
    window.send(Message::Runtime(Some(RuntimeReadiness {
        umu_ready: false,
        winetricks_ready: true,
    })));

    // Library view with banner, running game, group, and header controls.
    assert!(window.shows("Alpha"));
    assert!(window.shows("Valve"));
    assert!(window.shows("Search Games"));
    assert!(window.shows("Add Group"));
    assert!(window.shows("Add Game"));
    window.press("Search Games");
    assert!(window.shows("Search games…"));
    window.press("Search Games");

    // Group view.
    window.press("Valve");
    assert!(window.shows("Half-Life"));
    assert!(window.shows("Portal"));
    assert!(window.shows("Edit Group"));
    window.press("Back");

    // Game form (narrow layout uses the header back button alongside Add).
    let settings = GlobalSettings {
        default_prefix_path: "/prefixes/default".to_string(),
        available_proton_versions: vec!["Default".to_string()],
        ..GlobalSettings::default()
    };
    let game_form = GameForm::adding(
        settings.clone(),
        None,
        Vec::new(),
        "ABCDEFGH".to_string(),
        true,
    );
    window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(
        game_form,
    ))))));
    assert!(window.shows("Add Game"));
    assert!(!window.shows("Cancel"));
    assert!(window.shows("Network Access"));
    assert!(window.shows("Allowed"));
    assert!(window.shows("Blocked"));
    assert!(window.shows("Extra Folders"));
    window.press("Back");

    // Group form (narrow layout uses the header back button alongside Add).
    let group_form = GroupForm::adding(settings.clone());
    window.send(Message::Opened(Ok(Box::new(Screen::GroupForm(Box::new(
        group_form,
    ))))));
    assert!(window.shows("Add Group"));
    assert!(!window.shows("Cancel"));
    assert!(window.shows("Group Defaults"));
    assert!(window.shows("Network Access"));
    window.press("Back");

    // Standalone Manage Dependencies page.
    window.send(Message::Opened(Ok(Box::new(Screen::Dependencies(
        Box::new(Dependencies::empty_for_test("/prefixes/default")),
    )))));
    assert!(window.shows("Manage Dependencies"));
    assert!(window.shows("Search dependencies…"));
    window.press("Back");

    // Preferences dialog (all tabs + Manage Dependencies subpage).
    window.send(Message::PreferencesOpened(Box::new(Preferences::new(
        settings, true,
    ))));
    assert!(window.shows("Preferences"));
    assert!(window.shows("Default Prefix Path"));
    assert!(window.shows("Manage Dependencies"));
    window.press("Games");
    assert!(window.shows("New Game Defaults"));
    window.press("Sandbox");
    assert!(window.shows("Default Sandbox"));
    window.press("Logging");
    assert!(window.shows("Log Verbosity"));
    window.send(Message::PreferencesSubpageOpened(Ok(Box::new(
        Dependencies::empty_for_test("/prefixes/default"),
    ))));
    assert!(window.shows("Search dependencies…"));
    window.press("Back");
    window.press("Close");
    assert!(!window.shows("Preferences"));
}

#[test]
fn logs_filter_choices_refresh_when_library_changes() {
    let mut window = window(Vec::new());
    window.send(Message::ShowLogs(Some("a".to_string())));
    assert_eq!(
        window.with(|app| app
            .logs
            .as_ref()
            .and_then(Logs::selected_game)
            .map(str::to_owned)),
        Some("a".to_string())
    );

    // Library updates with a renamed game and a second standalone game; selection stays on "a".
    let mut updated = shelf();
    updated.items.push(LibraryItem::Game(game("z", "Zelda")));
    if let LibraryItem::Game(alpha) = &mut updated.items[0] {
        alpha.title = "Alpha Remastered".to_string();
    }
    window.send(Message::Loaded(Ok(updated), Vec::new()));
    assert_eq!(
        window.with(|app| app
            .logs
            .as_ref()
            .and_then(Logs::selected_game)
            .map(str::to_owned)),
        Some("a".to_string())
    );
    assert!(window.with(|app| {
        app.logs.as_ref().is_some_and(|logs| {
            logs.has_choice_label("Alpha Remastered") && logs.has_choice_label("Zelda")
        })
    }));

    // Deleting the selected game resets the filter to All Logs.
    let mut removed = shelf();
    removed.items.remove(0);
    window.send(Message::Loaded(Ok(removed), Vec::new()));
    assert_eq!(
        window.with(|app| app
            .logs
            .as_ref()
            .and_then(Logs::selected_game)
            .map(str::to_owned)),
        None
    );
}

#[test]
fn page_shortcuts_do_not_trigger_behind_modal_overlays() {
    let mut window = window(Vec::new());
    window.send(Message::Delete("a".to_string()));
    assert!(window.shows("Delete “Alpha”?"));

    window.shortcut("<Control>f");
    assert!(!window.with(|app| app.search_open));

    window.press("Cancel");
    window.shortcut("<Control>f");
    assert!(window.with(|app| app.search_open));
}

#[test]
fn background_daemon_signals_do_not_trigger_idle_redraws() {
    let driver = window(Vec::new());
    let mut app = Leyen::idle(driver.sender());
    assert!(!app.update_changed(Message::Daemon(DaemonEvent::LogsAppended)));
    assert!(!app.update_changed(Message::Daemon(DaemonEvent::PrefixProgramsChanged(vec![]))));
    assert!(
        app.update_changed(Message::Daemon(DaemonEvent::RuntimeStatus {
            umu_ready: true,
            winetricks_ready: true,
        }))
    );
    assert!(
        !app.update_changed(Message::Daemon(DaemonEvent::RuntimeStatus {
            umu_ready: true,
            winetricks_ready: true,
        }))
    );
}

#[test]
fn adaptive_window_renders_narrow_and_wide_layouts_and_logs_cleanly() {
    let mut window = AppDriver::with_size(
        MAIN_WINDOW_MIN_SIZE.0 as f32,
        MAIN_WINDOW_SIZE.1 as f32,
        Leyen::idle,
    );
    window.send(Message::Loaded(Ok(shelf()), vec![running("a")]));
    assert!(window.shows("Alpha"));
    assert!(window.shows("Valve"));

    // Narrow 360x640 game form hides Cancel in the header.
    let settings = GlobalSettings {
        default_prefix_path: "/prefixes/default".to_string(),
        available_proton_versions: vec!["Default".to_string()],
        ..GlobalSettings::default()
    };
    let form = GameForm::adding(settings, None, Vec::new(), "ly-9999".to_string(), false);
    window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(form))))));
    assert!(window.shows("Add Game"));
    assert!(!window.shows("Cancel"));

    // Maximum main-window size uses the same Back + Add toolbar without a duplicate Cancel button.
    window.resize(MAIN_WINDOW_MAX_SIZE.0 as f32, MAIN_WINDOW_MAX_SIZE.1 as f32);
    assert!(window.shows("Add Game"));
    assert!(!window.shows("Cancel"));
    window.press("Back");
    assert!(window.shows("Alpha"));

    // Logs secondary window shows the toolbar game filter in both empty and populated states.
    window.send(Message::ShowLogs(None));
    assert_eq!(window.window_count(), 2);
    assert!(window.shows("No Logs"));
    assert!(window.shows("Game"));
    window.send(Message::Log(Log::Pulled {
        full: true,
        next: 2,
        entries: vec![
            leyen_ipc::LogEntry {
                timestamp: "2026-12-11T16:40:31Z".to_string(),
                game_id: String::new(),
                line: "[INFO] daemon ready".to_string(),
            },
            leyen_ipc::LogEntry {
                timestamp: "2026-12-11T16:40:32Z".to_string(),
                game_id: "a".to_string(),
                line: "[Alpha:stdout] frame 1".to_string(),
            },
        ],
    }));
    assert!(window.shows("[16:40:31] [INFO] daemon ready"));
    assert!(window.shows("[16:40:32] [Alpha:stdout] frame 1"));
}

#[test]
fn main_window_bounds_cap_size_and_keep_default_within_limits() {
    assert_eq!(MAIN_WINDOW_MAX_SIZE, (529, 894));
    assert!(MAIN_WINDOW_MIN_SIZE.0 <= MAIN_WINDOW_SIZE.0);
    assert!(MAIN_WINDOW_SIZE.0 <= MAIN_WINDOW_MAX_SIZE.0);
    assert!(MAIN_WINDOW_MIN_SIZE.1 <= MAIN_WINDOW_SIZE.1);
    assert!(MAIN_WINDOW_SIZE.1 <= MAIN_WINDOW_MAX_SIZE.1);
}

#[test]
fn file_picker_and_extra_folders_update_game_form_and_preferences() {
    let mut window = window(Vec::new());
    let settings = GlobalSettings {
        default_prefix_path: "/prefixes/default".to_string(),
        available_proton_versions: vec!["Default".to_string()],
        ..GlobalSettings::default()
    };
    let form = GameForm::adding(
        settings.clone(),
        None,
        Vec::new(),
        "ly-7777".to_string(),
        false,
    );
    window.send(Message::Opened(Ok(Box::new(Screen::Game(Box::new(form))))));

    window.send(Message::Chosen(
        Field::Executable,
        Ok(Some("/games/demo/game.exe".to_string())),
    ));
    window.send(Message::Chosen(
        Field::GameFolder,
        Ok(Some("/games/demo".to_string())),
    ));
    assert_eq!(
        window.value_of("Executable").as_deref(),
        Some("/games/demo/game.exe")
    );
    assert_eq!(
        window.value_of("Game Folder").as_deref(),
        Some("/games/demo")
    );

    window.press("Extra Folders");
    window.send(Message::Chosen(
        Field::SharedFolder,
        Ok(Some("/games/mods".to_string())),
    ));
    assert!(window.shows("1 folder shared"));
    assert!(window.shows("/games/mods"));
    assert!(window.shows("Read-only"));

    window.press_as(Role::Switch, "Writable");
    assert!(window.shows("Writable"));

    window.press("Stop sharing this folder");
    assert!(!window.shows("/games/mods"));
    assert!(!window.shows("1 folder shared"));

    // File chooser failure leaves existing form fields intact.
    window.send(Message::Chosen(
        Field::Executable,
        Err(WindowError::FileChooserUnavailable),
    ));
    assert_eq!(
        window.value_of("Executable").as_deref(),
        Some("/games/demo/game.exe")
    );

    // Preferences routes chosen prefix and extra folders to GlobalSettings.
    window.send(Message::PreferencesOpened(Box::new(Preferences::new(
        settings, false,
    ))));
    window.send(Message::Chosen(
        Field::Prefix,
        Ok(Some("/prefixes/custom".to_string())),
    ));
    assert_eq!(
        window.value_of("Default Prefix Path").as_deref(),
        Some("/prefixes/custom")
    );
    window.press("Sandbox");
    window.press("Extra Folders");
    window.send(Message::Chosen(
        Field::SharedFolder,
        Ok(Some("/shared/mods".to_string())),
    ));
    assert!(window.shows("/shared/mods"));
    assert!(window.shows("Read-only"));
    window.press_as(Role::Switch, "Writable");
    assert!(window.shows("Writable"));
    assert_eq!(
        window.with(|app| {
            app.preferences
                .as_ref()
                .map(|prefs| prefs.settings().global_sandbox_folders)
        }),
        Some(vec![leyen_model::models::SandboxFolder {
            path: "/shared/mods".to_string(),
            writable: true,
        }])
    );
}

#[test]
fn dependencies_floating_search_filters_clears_and_escapes_before_going_back() {
    let mut window = AppDriver::with_size(
        MAIN_WINDOW_SIZE.0 as f32,
        MAIN_WINDOW_SIZE.1 as f32,
        Leyen::idle,
    );
    window.send(Message::Loaded(Ok(shelf()), Vec::new()));
    window.send(Message::Opened(Ok(Box::new(Screen::Dependencies(
        Box::new(Dependencies::empty_for_test("/prefixes/default")),
    )))));
    assert!(window.shows("Manage Dependencies"));
    assert!(window.shows("Search dependencies…"));

    // Filtering narrows the list, and unmatched queries expose Clear Search.
    window.type_into("Search dependencies…", "zzzz-no-such-dep");
    assert!(window.shows("No Results"));
    assert!(window.shows("Clear Search"));
    window.press("Clear Search");
    assert!(!window.shows("No Results"));

    // Escape clears a non-empty query first, then pops Back when already empty.
    window.type_into("Search dependencies…", "vcredist2022");
    window.shortcut("Escape");
    assert_eq!(window.with(|app| app.screens.len()), 1);
    assert!(window.with(|app| {
        matches!(
            app.screens.last(),
            Some(Screen::Dependencies(deps)) if !deps.has_search()
        )
    }));
    window.shortcut("Escape");
    assert!(window.with(|app| app.screens.is_empty()));
}

#[test]
fn typing_across_results_and_empty_state_keeps_floating_search_text_intact() {
    let mut window = window(Vec::new());
    window.press("Search Games");
    for expected in ["a", "al", "alz", "alzz"] {
        window.type_into("Search games…", expected);
        assert_eq!(window.value_of("Search games…").as_deref(), Some(expected));
    }
    assert!(window.shows("No Results"));
    window.press("Clear");
    assert_eq!(window.value_of("Search games…").as_deref(), Some(""));
    assert!(window.shows("Alpha"));
}
