//! How durations, playtime and dates read in the library and the running games.

use leyen_model::tr;

pub fn now_epoch_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

/// Concise playtime label (`"41h 10m"`, `"15m"`, `"42s"`), or `None` when zero.
pub fn playtime(playtime_seconds: u64) -> Option<String> {
    if playtime_seconds == 0 {
        return None;
    }
    let hours = playtime_seconds / 3600;
    let minutes = (playtime_seconds % 3600) / 60;

    Some(if hours > 0 {
        tr!("duration-hours-minutes", hours = hours, minutes = minutes)
    } else if minutes > 0 {
        tr!("duration-minutes", minutes = minutes)
    } else {
        tr!("duration-seconds", seconds = playtime_seconds)
    })
}

pub fn duration_brief(total_seconds: u64) -> String {
    let hours = total_seconds / 3600;
    let minutes = (total_seconds % 3600) / 60;
    let seconds = total_seconds % 60;

    if hours > 0 {
        tr!("duration-hours-minutes", hours = hours, minutes = minutes)
    } else if minutes > 0 {
        tr!(
            "duration-minutes-seconds",
            minutes = minutes,
            seconds = seconds
        )
    } else {
        tr!("duration-seconds", seconds = seconds)
    }
}

/// "Running for …", counted from `started_at` to now.
pub fn running_for(started_at_epoch_seconds: u64) -> String {
    let elapsed = now_epoch_seconds().saturating_sub(started_at_epoch_seconds);
    tr!("running-for", duration = duration_brief(elapsed))
}

/// Relative last-played text (`"Played 2d ago"`), or `None` when never played.
pub fn last_played(epoch_seconds: u64) -> Option<String> {
    if epoch_seconds == 0 {
        return None;
    }

    let delta = now_epoch_seconds().saturating_sub(epoch_seconds);
    if delta < 60 {
        return Some(tr!("played-just-now"));
    }
    let ago = if delta < 3600 {
        tr!("ago-minutes", minutes = delta / 60)
    } else if delta < 86_400 {
        tr!("ago-hours", hours = delta / 3600)
    } else {
        tr!("ago-days", days = delta / 86_400)
    };

    Some(tr!("played-ago", ago = ago))
}

/// Replaces a leading `$HOME` prefix with `~` for display-only path labels.
pub fn display_path(path: &str) -> String {
    let home = std::env::var("HOME").ok();
    abbreviate_home(path, home.as_deref())
}

fn abbreviate_home(path: &str, home: Option<&str>) -> String {
    let Some(home) = home
        .map(|h| h.trim_end_matches('/'))
        .filter(|h| !h.is_empty())
    else {
        return path.to_owned();
    };
    if path == home {
        "~".to_owned()
    } else if let Some(rest) = path.strip_prefix(home).and_then(|s| s.strip_prefix('/')) {
        format!("~/{rest}")
    } else {
        path.to_owned()
    }
}

#[cfg(test)]
mod tests {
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
}
