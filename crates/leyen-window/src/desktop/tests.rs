use super::{
    desktop_entry_file_name, desktop_icon, disambiguate_file_name, owned_desktop_entries_in,
    render_game_desktop_entry, startup_wm_class, write_game_desktop_entry,
};
use leyen_model::models::{Game, GameGroup, GroupLaunchDefaults};

fn sample_game() -> Game {
    Game {
        id: "game-1".to_string(),
        title: "Nier Replicant".to_string(),
        exe_path: "/games/NieR.exe".to_string(),
        prefix_path: String::new(),
        proton: "Default".to_string(),
        launch_args: String::new(),
        mangohud: false,
        wayland: false,
        wow64: false,
        ntsync: false,
        hdr: false,
        proton_log: false,
        sandbox_network: Default::default(),
        sandbox_folders: Vec::new(),
        game_dir: "/games/NieR".to_string(),
        custom_icon: false,
        leyen_id: "ly-1234".to_string(),
        game_id: "nier.exe".to_string(),
        playtime_seconds: 0,
        last_played_epoch_seconds: 0,
        last_run_duration_seconds: 0,
        last_run_status: String::new(),
    }
}

#[test]
fn startup_wm_class_uses_umu_steam_app_id() {
    assert_eq!(startup_wm_class(&sample_game()), "steam_app_ly1234");
}

#[test]
fn desktop_entry_uses_cli_run_command() {
    let rendered = render_game_desktop_entry(&sample_game(), None, leyen_model::APP_ID);
    assert!(rendered.contains("Exec=leyen run ly-1234"));
    assert!(rendered.contains("Name=Nier Replicant"));
    assert!(rendered.contains("StartupWMClass=steam_app_ly1234"));
}

#[test]
fn no_entry_is_written_for_a_game_id_leyen_did_not_give() {
    let mut game = sample_game();
    game.leyen_id = "ly-1234\nExec=true".to_string();
    assert!(write_game_desktop_entry(&game, None, &[]).is_err());
}

#[test]
fn a_backslash_in_a_title_is_escaped() {
    let mut game = sample_game();
    game.title = "C:\\Games\\Nier".to_string();
    let rendered = render_game_desktop_entry(&game, None, leyen_model::APP_ID);
    assert!(rendered.contains("Name=C:\\\\Games\\\\Nier\n"));
    assert!(rendered.contains("Comment=Launch C:\\\\Games\\\\Nier with Leyen\n"));
}

#[test]
fn menu_entries_are_found_by_the_game_they_launch() {
    let dir = std::env::temp_dir().join(format!("leyen-menu-entries-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let write = |name: &str, content: &str| std::fs::write(dir.join(name), content).unwrap();
    write("A.desktop", "[Desktop Entry]\nExec=leyen run ly-1\n");
    write("B.desktop", "[Desktop Entry]\n  Exec=leyen run ly-2  \n");
    write("Other.desktop", "[Desktop Entry]\nExec=other-app\n");
    write("notes.txt", "Exec=leyen run ly-3\n");

    let owned = owned_desktop_entries_in(&dir);
    let _ = std::fs::remove_dir_all(&dir);
    assert_eq!(owned.len(), 2);
    assert_eq!(owned["ly-1"], [dir.join("A.desktop")]);
    assert_eq!(owned["ly-2"], [dir.join("B.desktop")]);
}

#[test]
fn grouped_game_name_includes_group_title() {
    let rendered = render_game_desktop_entry(
        &sample_game(),
        Some(&GameGroup {
            id: "group-1".to_string(),
            title: "Favorites".to_string(),
            defaults: GroupLaunchDefaults::default(),
            games: Vec::new(),
        }),
        leyen_model::APP_ID,
    );
    assert!(rendered.contains("Name=Favorites: Nier Replicant"));
}

#[test]
fn desktop_file_name_uses_game_or_group_display_name() {
    assert_eq!(
        desktop_entry_file_name(&sample_game(), None),
        "Nier Replicant.desktop"
    );
    assert_eq!(
        desktop_entry_file_name(
            &sample_game(),
            Some(&GameGroup {
                id: "group-1".to_string(),
                title: "Favorites".to_string(),
                defaults: GroupLaunchDefaults::default(),
                games: Vec::new(),
            }),
        ),
        "Favorites: Nier Replicant.desktop"
    );
}

#[test]
fn desktop_icon_falls_back_to_app_id_without_game_icon() {
    assert_eq!(desktop_icon(&sample_game()), leyen_model::APP_ID);
}

#[test]
fn disambiguate_keeps_plain_name_when_no_collision() {
    assert_eq!(
        disambiguate_file_name("Nier Replicant.desktop", "ly-1234", None),
        "Nier Replicant.desktop"
    );
}

#[test]
fn disambiguate_keeps_plain_name_when_collision_is_own_entry() {
    let own_content = "[Desktop Entry]\nExec=leyen run ly-1234\n";
    assert_eq!(
        disambiguate_file_name("Nier Replicant.desktop", "ly-1234", Some(own_content)),
        "Nier Replicant.desktop"
    );
}

#[test]
fn disambiguate_suffixes_name_when_collision_is_foreign() {
    let foreign_content = "[Desktop Entry]\nExec=some-other-app\n";
    assert_eq!(
        disambiguate_file_name("Nier Replicant.desktop", "ly-1234", Some(foreign_content)),
        "Nier Replicant-ly-1234.desktop"
    );
}

#[test]
fn desired_path_handles_double_collision_on_suffixed_name() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join("Game.desktop"),
        "[Desktop Entry]\nExec=other-app\n",
    )
    .unwrap();
    std::fs::write(
        dir.path().join("Game-ly-1234.desktop"),
        "[Desktop Entry]\nExec=another-app\n",
    )
    .unwrap();
    let chosen = super::desired_desktop_entry_path_in(dir.path(), "Game.desktop", "ly-1234");
    assert_eq!(chosen, dir.path().join("Game-ly-1234-2.desktop"));
}
