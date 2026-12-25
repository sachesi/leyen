use super::*;

#[test]
fn missing_version_field_parses_as_one() {
    let config: GamesConfig = toml::from_str("items = []").unwrap();
    assert_eq!(config.version, 1);

    let settings: GlobalSettings = toml::from_str("").unwrap();
    assert_eq!(settings.version, 1);
}

#[test]
fn the_narrowest_answer_decides_whether_a_game_has_network() {
    use NetworkAccess::{Allowed, Blocked, Inherit};
    // The game answers for itself, whatever the group and the setting say.
    assert!(resolve_network_access(Allowed, Some(Blocked), false));
    assert!(!resolve_network_access(Blocked, Some(Allowed), true));
    // Otherwise the group answers, and last the global setting.
    assert!(!resolve_network_access(Inherit, Some(Blocked), true));
    assert!(resolve_network_access(Inherit, Some(Inherit), true));
    assert!(!resolve_network_access(Inherit, None, false));
}

#[test]
fn a_folder_named_at_several_levels_keeps_the_narrowest_answer() {
    let folder = |path: &str, writable: bool| SandboxFolder {
        path: path.to_string(),
        writable,
    };
    let resolved = resolve_sandbox_folders(
        &[folder("/games/mods", true)],
        Some(&[folder("/games/shared", false)]),
        &[folder("/games/mods", false), folder("/media/assets", true)],
    );
    assert_eq!(
        resolved,
        vec![
            folder("/games/mods", true),
            folder("/games/shared", false),
            folder("/media/assets", true),
        ]
    );
}

#[test]
fn an_empty_folder_entry_is_dropped() {
    let resolved = resolve_sandbox_folders(
        &[SandboxFolder {
            path: "   ".to_string(),
            writable: true,
        }],
        None,
        &[],
    );
    assert!(resolved.is_empty());
}

#[test]
fn current_version_round_trips() {
    let config = GamesConfig {
        version: GAMES_CONFIG_VERSION,
        items: Vec::new(),
    };
    let text = toml::to_string_pretty(&config).unwrap();
    let parsed: GamesConfig = toml::from_str(&text).unwrap();
    assert_eq!(parsed.version, GAMES_CONFIG_VERSION);

    let settings = GlobalSettings::default();
    let text = toml::to_string_pretty(&settings).unwrap();
    let parsed: GlobalSettings = toml::from_str(&text).unwrap();
    assert_eq!(parsed.version, GLOBAL_SETTINGS_VERSION);
}
