use super::*;

fn game(id: &str, title: &str) -> Game {
    Game {
        id: id.to_string(),
        title: title.to_string(),
        ..Game::default()
    }
}

fn shelf() -> Shelf {
    Shelf {
        items: vec![
            LibraryItem::Game(game("b", "beta")),
            LibraryItem::Group(GameGroup {
                id: "g".to_string(),
                title: "Valve".to_string(),
                games: vec![game("h", "Half-Life"), game("p", "Portal")],
                ..GameGroup::default()
            }),
            LibraryItem::Game(game("a", "Alpha")),
        ],
        icons: HashSet::new(),
    }
}

fn titles(found: &[(&Game, Option<&str>)]) -> Vec<String> {
    found.iter().map(|(game, _)| game.title.clone()).collect()
}

#[test]
fn running_games_are_separated_from_idle_games() {
    let shelf = shelf();
    assert_eq!(
        shelf
            .idle_games(&Running::new())
            .iter()
            .map(|g| g.title.as_str())
            .collect::<Vec<_>>(),
        ["Alpha", "beta"]
    );
    let mut running = Running::new();
    running.insert(
        "b".to_string(),
        RunningGameSnapshot {
            game_id: "b".to_string(),
            leyen_id: String::new(),
            pid: 1,
            started_at_epoch_seconds: 0,
            tracked_pid_count: 1,
        },
    );
    assert_eq!(titles(&shelf.running_games(&running)), ["beta"]);
    assert_eq!(
        shelf
            .idle_games(&running)
            .iter()
            .map(|g| g.title.as_str())
            .collect::<Vec<_>>(),
        ["Alpha"]
    );
}

#[test]
fn a_search_finds_games_inside_groups_and_by_the_group_title() {
    let shelf = shelf();
    let found = shelf.search_games("portal", &Running::new());
    assert_eq!(titles(&found), ["Portal"]);
    assert_eq!(found[0].1, Some("Valve"));
    assert_eq!(
        titles(&shelf.search_games("VALVE", &Running::new())),
        ["Half-Life", "Portal"]
    );
    assert!(shelf.search_games("nothing", &Running::new()).is_empty());
}
