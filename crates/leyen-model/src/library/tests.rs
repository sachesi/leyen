use super::*;

#[test]
fn valid_leyen_id_matches_expected_shape() {
    assert!(is_valid_leyen_id("ly-2534"));
    assert!(!is_valid_leyen_id("ly-253"));
    assert!(!is_valid_leyen_id("ly-25a4"));
    assert!(!is_valid_leyen_id("game-2534"));
}

#[test]
fn leyen_ids_are_ly_and_digits() {
    assert!(is_leyen_id("ly-2534"));
    assert!(is_leyen_id("ly-10000"));
    assert!(!is_leyen_id("ly-"));
    assert!(!is_leyen_id("ly-1 --help"));
    assert!(!is_leyen_id("ly-1\nExec=true"));
    assert!(!is_leyen_id("game-2534"));
}

#[test]
fn generate_unique_leyen_id_avoids_existing_ids() {
    let items = vec![
        LibraryItem::Game(Game {
            leyen_id: "ly-1234".to_string(),
            ..Game::default()
        }),
        LibraryItem::Group(GameGroup {
            id: "group-1".to_string(),
            title: "Group 1".to_string(),
            defaults: GroupLaunchDefaults::default(),
            games: vec![Game {
                leyen_id: "ly-5678".to_string(),
                ..Game::default()
            }],
        }),
    ];

    let generated = generate_unique_leyen_id(&items);
    assert!(is_valid_leyen_id(&generated));
    assert_ne!(generated, "ly-1234");
    assert_ne!(generated, "ly-5678");
}

#[test]
fn effective_game_id_is_valid_unique_umu_id() {
    let game = Game {
        leyen_id: "ly-1234".to_string(),
        game_id: "shared.exe".to_string(),
        ..Game::default()
    };

    assert_eq!(effective_game_id(&game), "umu-ly1234");
}
