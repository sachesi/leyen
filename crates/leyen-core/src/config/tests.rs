use super::*;
use leyen_model::models::Game;

#[test]
fn refuses_newer_schema_version() {
    let path = Path::new("games.toml");
    let err = check_games_config_version(GAMES_CONFIG_VERSION + 1, path).unwrap_err();
    assert!(err.to_string().contains("newer version of leyen"), "{err}");

    check_games_config_version(GAMES_CONFIG_VERSION, path).unwrap();
}

fn game(id: &str, playtime: u64) -> Game {
    Game {
        id: id.to_string(),
        playtime_seconds: playtime,
        ..Game::default()
    }
}

#[test]
fn save_library_preserves_authoritative_playtime() {
    // On disk the daemon recorded 500s of playtime for g1.
    let current = vec![LibraryItem::Game(game("g1", 500))];
    // The client submits an edit built from a stale read (playtime 0) plus a
    // brand-new game g2.
    let mut edited = game("g1", 0);
    edited.title = "Renamed".to_string();
    let incoming = vec![LibraryItem::Game(edited), LibraryItem::Game(game("g2", 0))];

    let merged = merge_authoritative_fields(incoming, &current);
    let games = flatten_games(&merged);

    let g1 = games.iter().find(|g| g.id == "g1").unwrap();
    // Authoritative playtime preserved; client's structural edit (title) kept.
    assert_eq!(g1.playtime_seconds, 500);
    assert_eq!(g1.title, "Renamed");
    // New game keeps its client values.
    assert_eq!(
        games
            .iter()
            .find(|g| g.id == "g2")
            .unwrap()
            .playtime_seconds,
        0
    );
}

#[test]
fn bench_library_merge_and_id_generation() {
    use leyen_model::library::generate_unique_leyen_id;
    use leyen_model::models::GameGroup;
    use std::time::Instant;

    let mut current = Vec::new();
    for g in 0..50 {
        let mut group = GameGroup {
            id: format!("group-{g}"),
            title: format!("Series {g}"),
            ..GameGroup::default()
        };
        for i in 0..15 {
            let idx = g * 15 + i;
            let mut item = game(&format!("id-{idx}"), idx as u64 * 10);
            item.leyen_id = format!("ly-{idx:04}");
            item.title = format!("Game Title {idx}");
            item.exe_path = format!("/mnt/games/series-{g}/game-{idx}/bin/game.exe");
            item.prefix_path = format!("/home/player/.local/share/leyen/prefixes/game-{idx}");
            group.games.push(item);
        }
        current.push(LibraryItem::Group(group));
    }
    for i in 750..1000 {
        let mut item = game(&format!("id-{i}"), i as u64 * 10);
        item.leyen_id = format!("ly-{i:04}");
        item.title = format!("Standalone Game {i}");
        current.push(LibraryItem::Game(item));
    }

    let t0 = Instant::now();
    for _ in 0..200 {
        let merged = merge_authoritative_fields(current.clone(), &current);
        assert_eq!(merged.len(), current.len());
    }
    let merge_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t1 = Instant::now();
    for _ in 0..200 {
        let id = generate_unique_leyen_id(&current);
        assert!(id.starts_with("ly-"));
    }
    let idgen_ms = t1.elapsed().as_secs_f64() * 1000.0;

    eprintln!(
        "BENCH_LEYEN_LIBRARY: merge_1k_x200={merge_ms:.3}ms unique_id_1k_x200={idgen_ms:.3}ms"
    );
}
