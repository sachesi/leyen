use std::borrow::Cow;
use std::collections::{HashMap, HashSet};
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use crate::daemon::off_loop;
use crate::error::DesktopError;
use leyen_model::icons::game_icon_file;
use leyen_model::library::{effective_game_id, is_leyen_id};
use leyen_model::models::{Game, GameGroup};

pub fn desktop_entry_exists(leyen_id: &str) -> bool {
    !desktop_entry_paths_for_leyen_id(leyen_id).is_empty()
}

pub async fn create_game_desktop_entry(
    game: Game,
    group: Option<GameGroup>,
) -> Result<PathBuf, DesktopError> {
    off_loop(move || {
        let existing = desktop_entry_paths_for_leyen_id(&game.leyen_id);
        write_game_desktop_entry(&game, group.as_ref(), &existing)
    })
    .await
    .unwrap_or(Err(DesktopError::BackgroundTaskFailed))
}

pub async fn update_game_desktop_entry_if_present(
    game: Game,
    group: Option<GameGroup>,
) -> Result<bool, DesktopError> {
    off_loop(move || {
        let existing = desktop_entry_paths_for_leyen_id(&game.leyen_id);
        if existing.is_empty() {
            return Ok(false);
        }
        write_game_desktop_entry(&game, group.as_ref(), &existing).map(|_| true)
    })
    .await
    .unwrap_or(Err(DesktopError::BackgroundTaskFailed))
}

/// Rewrites the menu entries of the group's games that have one, reading the
/// applications folder once for all of them.
pub async fn update_group_desktop_entries_if_present(
    group: GameGroup,
) -> Result<usize, DesktopError> {
    off_loop(move || {
        let mut owned = owned_desktop_entries();
        let mut updated = 0usize;
        for game in &group.games {
            if let Some(existing) = owned.remove(game.leyen_id.trim()) {
                write_game_desktop_entry(game, Some(&group), &existing)?;
                updated += 1;
            }
        }
        Ok(updated)
    })
    .await
    .unwrap_or(Err(DesktopError::BackgroundTaskFailed))
}

/// Writes the game's menu entry and removes any other file that was its entry.
fn write_game_desktop_entry(
    game: &Game,
    group: Option<&GameGroup>,
    existing: &[PathBuf],
) -> Result<PathBuf, DesktopError> {
    // The id goes into the Exec line as it is; one edited by hand in the library
    // could otherwise add lines of its own to the entry.
    if !is_leyen_id(&game.leyen_id) {
        return Err(DesktopError::UnexpectedGameId(game.leyen_id.clone()));
    }
    let path = desired_desktop_entry_path(game, group);
    ensure_applications_dir()?;
    // `existing` may come from one read for a whole group, before earlier games
    // were written: remove a file only while it is still this game's entry.
    for old in existing {
        if *old != path
            && fs::read_to_string(old).is_ok_and(|c| content_owns_leyen_id(&c, &game.leyen_id))
        {
            fs::remove_file(old).map_err(|err| DesktopError::Io {
                path: old.clone(),
                error: err.to_string(),
            })?;
        }
    }
    let icon = desktop_icon(game);
    leyen_model::paths::atomic_write(&path, &render_game_desktop_entry(game, group, &icon))
        .map_err(|err| DesktopError::Io {
            path: path.clone(),
            error: err.to_string(),
        })?;
    Ok(path)
}

pub async fn remove_game_desktop_entry(leyen_id: String) -> Result<bool, DesktopError> {
    off_loop(move || {
        let paths = desktop_entry_paths_for_leyen_id(&leyen_id);
        let had_desktop_file = !paths.is_empty();

        for path in paths {
            fs::remove_file(&path).map_err(|err| DesktopError::Io {
                path,
                error: err.to_string(),
            })?;
        }
        Ok(had_desktop_file)
    })
    .await
    .unwrap_or(Err(DesktopError::BackgroundTaskFailed))
}

/// Removes the menu entries of all these games, reading the applications folder
/// once. Keeps going past a file that cannot be removed and reports the last one.
pub async fn remove_game_desktop_entries(leyen_ids: Vec<String>) -> Result<(), DesktopError> {
    off_loop(move || {
        let mut owned = owned_desktop_entries();
        let mut result = Ok(());
        for path in leyen_ids
            .iter()
            .filter_map(|id| owned.remove(id.trim()))
            .flatten()
        {
            if let Err(err) = fs::remove_file(&path) {
                result = Err(DesktopError::Io {
                    path,
                    error: err.to_string(),
                });
            }
        }
        result
    })
    .await
    .unwrap_or(Err(DesktopError::BackgroundTaskFailed))
}

fn render_game_desktop_entry(game: &Game, group: Option<&GameGroup>, icon: &str) -> String {
    // A backslash starts an escape in a desktop entry value.
    let display_name = display_name(game, group).replace('\\', "\\\\");
    let comment_name = &display_name;
    let startup_wm_class = startup_wm_class(game);
    let leyen_id = shlex::try_quote(&game.leyen_id).unwrap_or(Cow::Borrowed(&game.leyen_id));

    format!(
        "[Desktop Entry]\nVersion=1.0\nType=Application\nName={display_name}\nComment=Launch {comment_name} with Leyen\nExec=leyen run {leyen_id}\nIcon={icon}\nTerminal=false\nCategories=Game;\nStartupNotify=true\nStartupWMClass={startup_wm_class}\n"
    )
}

fn display_name(game: &Game, group: Option<&GameGroup>) -> String {
    let game_title = sanitize_desktop_value(&game.title);
    match group {
        Some(group) => format!("{}: {}", sanitize_desktop_value(&group.title), game_title),
        None => game_title,
    }
}

fn startup_wm_class(game: &Game) -> String {
    format!(
        "steam_app_{}",
        effective_game_id(game).trim_start_matches("umu-")
    )
}

fn desktop_icon(game: &Game) -> String {
    game_icon_file(&game.id)
        .map(|path| path.to_string_lossy().to_string())
        .unwrap_or_else(|| leyen_model::APP_ID.to_string())
}

fn desired_desktop_entry_path(game: &Game, group: Option<&GameGroup>) -> PathBuf {
    let dir = applications_dir_path();
    let plain_name = desktop_entry_file_name(game, group);
    desired_desktop_entry_path_in(&dir, &plain_name, &game.leyen_id)
}

fn desired_desktop_entry_path_in(dir: &Path, plain_name: &str, leyen_id: &str) -> PathBuf {
    let existing_content = fs::read_to_string(dir.join(plain_name)).ok();
    let candidate = disambiguate_file_name(plain_name, leyen_id, existing_content.as_deref());
    if candidate == plain_name {
        return dir.join(candidate);
    }
    let stem = candidate.strip_suffix(".desktop").unwrap_or(&candidate);
    let mut name = candidate.clone();
    let mut n = 2u32;
    loop {
        let path = dir.join(&name);
        match fs::read_to_string(&path) {
            Ok(content) if !content_owns_leyen_id(&content, leyen_id) => {
                name = format!("{stem}-{n}.desktop");
                n = n.saturating_add(1);
            }
            _ => return path,
        }
    }
}

fn disambiguate_file_name(
    plain_name: &str,
    leyen_id: &str,
    existing_content: Option<&str>,
) -> String {
    match existing_content {
        Some(content) if !content_owns_leyen_id(content, leyen_id) => {
            let stem = plain_name.strip_suffix(".desktop").unwrap_or(plain_name);
            let suffix: String = leyen_id.chars().take(8).collect();
            format!("{stem}-{suffix}.desktop")
        }
        _ => plain_name.to_string(),
    }
}

fn desktop_entry_file_name(game: &Game, group: Option<&GameGroup>) -> String {
    format!(
        "{}.desktop",
        sanitize_desktop_file_name(&display_name(game, group))
    )
}

fn ensure_applications_dir() -> Result<PathBuf, DesktopError> {
    let path = applications_dir_path();
    fs::create_dir_all(&path).map_err(|err| DesktopError::Io {
        path: path.clone(),
        error: err.to_string(),
    })?;
    Ok(path)
}

fn applications_dir_path() -> PathBuf {
    directories::BaseDirs::new()
        .map(|base| base.data_dir().join("applications"))
        .unwrap_or_else(|| PathBuf::from(".local/share/applications"))
}

fn desktop_entry_paths_for_leyen_id(leyen_id: &str) -> Vec<PathBuf> {
    owned_desktop_entries()
        .remove(leyen_id.trim())
        .unwrap_or_default()
}

/// Every menu entry Leyen wrote, whichever game it launches.
pub fn owned_desktop_entry_paths() -> Vec<PathBuf> {
    owned_desktop_entries().into_values().flatten().collect()
}

/// The menu entries Leyen wrote, by the Leyen ID their `Exec=leyen run` line
/// launches, from one pass over the applications folder.
fn owned_desktop_entries() -> HashMap<String, Vec<PathBuf>> {
    owned_desktop_entries_in(&applications_dir_path())
}

fn owned_desktop_entries_in(dir: &Path) -> HashMap<String, Vec<PathBuf>> {
    let mut owned: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return owned;
    };
    for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
        let is_desktop = path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("desktop"));
        if !is_desktop {
            continue;
        }
        let Ok(file) = File::open(&path) else {
            continue;
        };
        let mut reader = BufReader::new(file);
        let mut line = String::new();
        let mut ids: HashSet<String> = HashSet::new();
        while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
            let trimmed = line.trim();
            if let Some(id) = trimmed.strip_prefix("Exec=leyen run ") {
                ids.insert(id.to_string());
                break;
            }
            if trimmed.starts_with("Exec=") {
                break;
            }
            line.clear();
        }
        for id in ids {
            owned.entry(id).or_default().push(path.clone());
        }
    }
    owned
}

fn content_owns_leyen_id(content: &str, leyen_id: &str) -> bool {
    let exec_line = format!("Exec=leyen run {}", leyen_id.trim());
    content.lines().any(|line| line.trim() == exec_line)
}

fn sanitize_desktop_value(value: &str) -> String {
    let sanitized = value.split_whitespace().collect::<Vec<_>>().join(" ");
    if sanitized.is_empty() {
        "Leyen".to_string()
    } else {
        sanitized
    }
}

fn sanitize_desktop_file_name(value: &str) -> String {
    let sanitized = value
        .chars()
        .map(|ch| match ch {
            '/' | '\0' => '-',
            '\n' | '\r' | '\t' => ' ',
            ch if ch.is_control() => ' ',
            ch => ch,
        })
        .collect::<String>();
    sanitize_desktop_value(&sanitized)
}

#[cfg(test)]
mod tests;
