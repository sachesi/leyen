use super::{abbreviate_home, duration_brief, last_played, playtime};

#[test]
fn durations_use_the_largest_units_that_fit() {
    assert_eq!(duration_brief(42), "42s");
    assert_eq!(duration_brief(125), "2m 5s");
    assert_eq!(duration_brief(3 * 3600 + 7 * 60 + 9), "3h 7m");
}

#[test]
fn playtime_drops_to_seconds_only_under_a_minute() {
    assert_eq!(playtime(0), None);
    assert_eq!(playtime(59).as_deref(), Some("59s"));
    assert_eq!(playtime(61).as_deref(), Some("1m"));
    assert_eq!(playtime(3660).as_deref(), Some("1h 1m"));
}

#[test]
fn last_played_omits_never_played_games() {
    assert_eq!(last_played(0), None);
}

#[test]
fn abbreviate_home_replaces_only_exact_home_prefix() {
    assert_eq!(abbreviate_home("/home/alex", Some("/home/alex")), "~");
    assert_eq!(
        abbreviate_home("/home/alex/.local/share/leyen", Some("/home/alex/")),
        "~/.local/share/leyen"
    );
    assert_eq!(
        abbreviate_home("/home/alexander/games", Some("/home/alex")),
        "/home/alexander/games"
    );
    assert_eq!(
        abbreviate_home("/opt/games", Some("/home/alex")),
        "/opt/games"
    );
}
