//! Managed-icon path/name helpers (pure). Icon *extraction* (PE/ICO/PNG decode)
//! lives in the GUI client, which is the only thing that writes these files; the
//! daemon and CLI only need to compute or check paths.

use std::path::PathBuf;

pub fn game_icon_path(game_id: &str) -> PathBuf {
    managed_icons_dir_path().join(format!("{}.png", game_icon_name(game_id)))
}

pub fn group_icon_path(group_id: &str) -> PathBuf {
    managed_icons_dir_path().join(format!("{}.png", group_icon_name(group_id)))
}

pub fn game_icon_name(game_id: &str) -> String {
    format!("{}.game-{}", crate::APP_ID, game_id)
}

pub fn group_icon_name(group_id: &str) -> String {
    format!("{}.group-{}", crate::APP_ID, group_id)
}

pub fn game_icon_file(game_id: &str) -> Option<PathBuf> {
    let path = game_icon_path(game_id);
    path.is_file().then_some(path)
}

pub fn group_icon_file(group_id: &str) -> Option<PathBuf> {
    let path = group_icon_path(group_id);
    path.is_file().then_some(path)
}

pub fn managed_icons_dir_path() -> PathBuf {
    let home = std::env::var("HOME").unwrap_or_else(|_| "/tmp".to_string());
    PathBuf::from(home).join(".local/share/icons/hicolor/256x256/apps")
}

#[cfg(test)]
mod tests;
