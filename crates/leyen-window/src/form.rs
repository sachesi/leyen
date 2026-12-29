//! What the game and group forms and the preferences share: the Proton and
//! network choices, the prefix suggestion, the shared folders, the file chooser
//! and the managed icons.

use std::path::{Path, PathBuf};

use leyen_model::models::{GlobalSettings, NetworkAccess, SandboxFolder};
use leyen_model::tr;
use meridian_toolkit::files::{self, Asked};
use meridian_toolkit::prelude::*;

use crate::app::Message;
use crate::daemon::off_loop;
use crate::icons::{
    clear_game_icon, clear_group_icon, extract_game_icon, save_custom_game_icon,
    save_custom_group_icon,
};

/// The Proton versions a combo row offers: the values settings store, and the
/// names the row shows for them.
#[derive(Clone, Debug, Default)]
pub struct ProtonChoices {
    values: Vec<String>,
    pub names: Vec<String>,
}

impl ProtonChoices {
    pub fn new(settings: &GlobalSettings) -> Self {
        let values = settings.available_proton_versions.clone();
        let names = values
            .iter()
            .map(|value| {
                if value == "Default" {
                    tr!("proton-default")
                } else {
                    Path::new(value)
                        .file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| value.clone())
                }
            })
            .collect();
        Self { values, names }
    }

    /// The position of `value`, or of "Default" when it is not offered.
    pub fn position(&self, value: &str) -> usize {
        self.values
            .iter()
            .position(|candidate| candidate == value)
            .unwrap_or(0)
    }

    pub fn value(&self, position: usize) -> String {
        self.values
            .get(position)
            .cloned()
            .unwrap_or_else(|| "Default".to_string())
    }
}

/// What a "Network Access" control offers, in the order it shows them.
pub const NETWORK_CHOICES: [NetworkAccess; 3] = [
    NetworkAccess::Inherit,
    NetworkAccess::Allowed,
    NetworkAccess::Blocked,
];

pub fn network_names() -> Vec<String> {
    vec![
        tr!("network-default"),
        tr!("network-allowed"),
        tr!("network-blocked"),
    ]
}

pub fn network_position(access: NetworkAccess) -> usize {
    NETWORK_CHOICES
        .iter()
        .position(|choice| *choice == access)
        .unwrap_or(0)
}

/// A 3-way segmented row for per-game or per-group sandbox network access.
pub fn network_row(access: NetworkAccess, subtitle: String) -> View<Message> {
    let names = network_names();
    let toggles = names
        .into_iter()
        .enumerate()
        .map(|(at, name)| Toggle::text(name, Message::Edit(Edit::Network(at))));
    list_row(tr!("network-access"))
        .subtitle(subtitle)
        .in_form()
        .suffix(toggle_group(toggles, Some(network_position(access))))
        .into()
}

/// Whether a chosen Proton version is still installed. "Default" always is.
pub async fn proton_exists(proton: String) -> bool {
    if proton == "Default" {
        return true;
    }
    off_loop(move || PathBuf::from(proton).exists())
        .await
        .unwrap_or(false)
}

/// Keeps a prefix field in step with its "Custom Prefix" switch and the title:
/// switching it off remembers what was typed, switching it on brings that back or
/// suggests a folder named after the title, and a suggestion follows the title
/// until it is edited.
#[derive(Clone, Debug, Default)]
pub struct PrefixSuggestion {
    default_prefix: String,
    /// What the field held when the switch was last turned off.
    stored: String,
    /// The last folder suggested for the title.
    suggested: String,
}

impl PrefixSuggestion {
    pub fn new(default_prefix: &str, initial: &str) -> Self {
        Self {
            default_prefix: default_prefix.to_string(),
            stored: initial.to_string(),
            suggested: initial.to_string(),
        }
    }

    /// The field's text once the switch is `enabled` or not.
    pub fn toggled(&mut self, enabled: bool, prefix: &str, title: &str) -> String {
        if enabled {
            if self.stored.trim().is_empty() {
                self.suggested =
                    leyen_model::library::suggest_prefix_path(&self.default_prefix, title);
                self.suggested.clone()
            } else {
                self.stored.clone()
            }
        } else {
            self.stored = prefix.to_string();
            String::new()
        }
    }

    /// The field's text once the title is `title`.
    pub fn title_changed(&mut self, prefix: &str, title: &str) -> String {
        let suggestion = leyen_model::library::suggest_prefix_path(&self.default_prefix, title);
        let follows =
            prefix.trim().is_empty() || prefix == self.suggested || prefix == self.default_prefix;
        self.suggested = suggestion.clone();
        if follows {
            suggestion
        } else {
            prefix.to_string()
        }
    }
}

/// A change to a list of shared folders.
#[derive(Clone, Debug)]
pub enum FolderEdit {
    Add(String),
    Remove(usize),
    Writable(usize, bool),
}

pub fn edit_folders(folders: &mut Vec<SandboxFolder>, edit: FolderEdit) {
    match edit {
        FolderEdit::Add(path) => {
            let path = path.trim().to_string();
            if !path.is_empty() && !folders.iter().any(|folder| folder.path == path) {
                folders.push(SandboxFolder {
                    path,
                    writable: false,
                });
            }
        }
        FolderEdit::Remove(at) => {
            if at < folders.len() {
                folders.remove(at);
            }
        }
        FolderEdit::Writable(at, writable) => {
            if let Some(folder) = folders.get_mut(at) {
                folder.writable = writable;
            }
        }
    }
}

/// The "Extra Folders" row: each folder shared, whether the game may write to
/// it, and a row adding one.
pub fn folders_row(folders: &[SandboxFolder]) -> View<Message> {
    let subtitle = if folders.is_empty() {
        tr!("extra-folders-description")
    } else {
        let count = u32::try_from(folders.len()).unwrap_or(u32::MAX);
        tr!("folders-shared-count", count = count)
    };
    let mut rows: Vec<View<Message>> = folders
        .iter()
        .enumerate()
        .map(|(at, folder)| {
            let access = if folder.writable {
                tr!("writable")
            } else {
                tr!("read-only")
            };
            list_row(crate::format::display_path(&folder.path))
                .subtitle(access)
                .ellipsize()
                .suffix(
                    switch(folder.writable)
                        .on_press(Message::Folder(FolderEdit::Writable(at, !folder.writable)))
                        .tooltip(tr!("folder-writable-tooltip"))
                        .accessible_name(tr!("writable")),
                )
                .suffix(
                    icon_button("user-trash-symbolic", tr!("folder-remove-tooltip"))
                        .flat()
                        .on_press(Message::Folder(FolderEdit::Remove(at))),
                )
                .key(folder.path.clone())
                .into()
        })
        .collect();
    rows.push(
        list_row(tr!("add-folder"))
            .prefix(icon("list-add-symbolic", 16.0).opacity(meridian_toolkit::style::DIM))
            .on_press(Message::Browse(Field::SharedFolder))
            .into(),
    );
    expander_row(tr!("extra-folders"), rows)
        .subtitle(subtitle)
        .into()
}

/// A change typed or switched in the game or group form; each form takes the
/// ones it has fields for.
#[derive(Clone, Debug)]
pub enum Edit {
    Title(String),
    Executable(String),
    GameFolder(String),
    Group(usize),
    CustomIcon(bool),
    Icon(String),
    CustomPrefix(bool),
    Prefix(String),
    Proton(usize),
    CustomProton(bool),
    Args(String),
    Env(Env, bool),
    Network(usize),
}

/// The environment switches of a game and of the preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Env {
    MangoHud,
    Wayland,
    Wow64,
    Ntsync,
    Hdr,
    ProtonLog,
}

/// The flat button inside a field that asks for its file or folder.
pub fn browse(field: Field, name: String) -> Button<Message> {
    icon_button("folder-open-symbolic", name)
        .flat()
        .on_press(Message::Browse(field))
}

/// The fields a file chooser fills in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Field {
    Executable,
    GameFolder,
    Icon,
    Prefix,
    SharedFolder,
    Program,
}

impl Field {
    fn title(self) -> String {
        match self {
            Self::Executable => tr!("choose-executable"),
            Self::GameFolder => tr!("choose-game-folder"),
            Self::Icon => tr!("choose-icon"),
            Self::Prefix => tr!("choose-prefix-folder"),
            Self::SharedFolder => tr!("choose-shared-folder"),
            Self::Program => tr!("choose-program"),
        }
    }

    fn folder(self) -> bool {
        matches!(self, Self::GameFolder | Self::Prefix | Self::SharedFolder)
    }
}

const WINDOWS_PROGRAMS: &[&str] = &["*.exe", "*.msi", "*.bat", "*.cmd", "*.com"];
const IMAGES: &[&str] = &["*.png", "*.jpg", "*.jpeg", "*.ico"];

/// Asks for the file or folder `field` takes. `Ok(None)` when nothing was chosen.
pub async fn choose(field: Field) -> Result<Option<String>, String> {
    let mut asked = Asked::new(field.title()).folder(field.folder());
    match field {
        Field::Executable | Field::Program => {
            asked = asked.filter(
                tr!("filter-windows-programs"),
                WINDOWS_PROGRAMS.iter().copied(),
            );
        }
        Field::Icon => {
            asked = asked.filter(tr!("filter-supported-images"), IMAGES.iter().copied());
        }
        _ => {}
    }
    let chosen = files::open(asked).await.map_err(|err| {
        log::warn!("the file chooser failed: {err}");
        tr!("file-chooser-unavailable")
    })?;
    Ok(chosen
        .into_iter()
        .next()
        .map(|path| path.to_string_lossy().into_owned()))
}

/// Writes the game's managed icon, from the custom file or from the executable.
/// `Ok(Some(_))` is a notice for the user: the executable had no icon.
pub async fn apply_game_icon(
    game_id: String,
    exe_path: String,
    custom_icon: Option<String>,
) -> Result<Option<String>, String> {
    off_loop(move || match custom_icon {
        Some(icon_file) if icon_file.trim().is_empty() => Err(tr!("custom-icon-required")),
        Some(icon_file) => save_custom_game_icon(&game_id, &icon_file).map(|()| None),
        None => match extract_game_icon(&game_id, &exe_path) {
            Ok(()) => Ok(None),
            Err(_) => {
                clear_game_icon(&game_id);
                Ok(Some(tr!("no-icon-extracted")))
            }
        },
    })
    .await
    .unwrap_or_else(|| Err(tr!("internal-background-task-failed")))
}

/// Writes the group's managed icon from the custom file, or removes it.
pub async fn apply_group_icon(group_id: String, custom_icon: Option<String>) -> Result<(), String> {
    off_loop(move || match custom_icon {
        Some(icon_file) if icon_file.trim().is_empty() => Err(tr!("custom-icon-required")),
        Some(icon_file) => save_custom_group_icon(&group_id, &icon_file),
        None => {
            clear_group_icon(&group_id);
            Ok(())
        }
    })
    .await
    .unwrap_or_else(|| Err(tr!("internal-background-task-failed")))
}

/// A managed icon as it was before a save wrote a new one, put back when the save
/// does not go through: the icon of an edited game or group stays what it was, and a
/// new one leaves no file behind.
pub struct IconBackup {
    path: PathBuf,
    bytes: Option<Vec<u8>>,
}

impl IconBackup {
    pub async fn take(path: PathBuf) -> Self {
        let read = path.clone();
        let bytes = off_loop(move || std::fs::read(read).ok()).await.flatten();
        Self { path, bytes }
    }

    pub async fn restore(self) {
        let Self { path, bytes } = self;
        let restored = off_loop(move || match bytes {
            Some(bytes) => leyen_model::paths::atomic_write_bytes(&path, &bytes),
            None => match std::fs::remove_file(&path) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
                _ => Ok(()),
            },
        })
        .await;
        if let Some(Err(err)) = restored {
            log::warn!("Failed to put the previous icon back: {err}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suggested_prefix_follows_the_title_until_it_is_edited() {
        let mut suggestion = PrefixSuggestion::new("/prefixes/default", "");
        let prefix = suggestion.toggled(true, "", "Half Life");
        assert_eq!(prefix, "/prefixes/half-life");
        let prefix = suggestion.title_changed(&prefix, "Half-Life 2");
        assert_eq!(prefix, "/prefixes/half-life-2");
        assert_eq!(suggestion.title_changed("/mine", "Portal"), "/mine");
    }

    #[test]
    fn switching_the_prefix_off_and_on_brings_back_what_was_typed() {
        let mut suggestion = PrefixSuggestion::new("/prefixes", "");
        assert_eq!(suggestion.toggled(false, "/games/pfx", "Game"), "");
        assert_eq!(suggestion.toggled(true, "", "Game"), "/games/pfx");
    }

    #[test]
    fn a_folder_is_shared_once_and_starts_read_only() {
        let mut folders = Vec::new();
        edit_folders(&mut folders, FolderEdit::Add(" /mods ".to_string()));
        edit_folders(&mut folders, FolderEdit::Add("/mods".to_string()));
        assert_eq!(folders.len(), 1);
        assert!(!folders[0].writable);
        edit_folders(&mut folders, FolderEdit::Writable(0, true));
        assert!(folders[0].writable);
        edit_folders(&mut folders, FolderEdit::Remove(0));
        assert!(folders.is_empty());
    }

    #[test]
    fn an_icon_backup_puts_the_previous_icon_back() {
        let dir = tempfile::tempdir().unwrap();
        let edited = dir.path().join("edited.png");
        let added = dir.path().join("added.png");
        std::fs::write(&edited, b"old").unwrap();
        let mut looping = meridian_loop::Loop::new().unwrap();
        let done = std::rc::Rc::new(std::cell::Cell::new(false));
        let finished = done.clone();
        let (first, second) = (edited.clone(), added.clone());
        meridian_loop::spawn(async move {
            let backup = IconBackup::take(first.clone()).await;
            std::fs::write(&first, b"new").unwrap();
            backup.restore().await;
            let backup = IconBackup::take(second.clone()).await;
            std::fs::write(&second, b"new").unwrap();
            backup.restore().await;
            finished.set(true);
        });
        looping.turn_until(|| done.get());
        assert_eq!(std::fs::read(&edited).unwrap(), b"old");
        assert!(!added.exists());
    }

    #[test]
    fn zbus_block_on_does_not_trap_shared_bus_on_parked_tokio_runtime() {
        let inside_tokio = zbus::block_on(async { tokio::runtime::Handle::try_current().is_ok() });
        assert!(
            !inside_tokio,
            "zbus::block_on must not enter a single-threaded tokio runtime that parks the shared session bus after startup"
        );
    }
}
