use std::fmt;
use std::path::PathBuf;

use leyen_model::tr;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DaemonError {
    Unreachable,
    TimedOut,
    Daemon(String),
    Library(String),
    BackgroundTaskFailed,
}

impl fmt::Display for DaemonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreachable => f.write_str(&tr!("daemon-unreachable")),
            Self::TimedOut => f.write_str(&tr!("daemon-timed-out")),
            Self::Daemon(message) | Self::Library(message) => f.write_str(message),
            Self::BackgroundTaskFailed => f.write_str(&tr!("internal-background-task-failed")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum IconError {
    ExecutableRequired,
    CustomIconRequired,
    ReadFailed { path: PathBuf, error: String },
    SaveFailed { path: PathBuf, error: String },
    OpenFailed { path: PathBuf, error: String },
    MetadataFailed { path: PathBuf, error: String },
    ReadExeFailed { path: PathBuf, error: String },
    NoIconResource(PathBuf),
    EncodeFailed(String),
    WriteFailed(String),
}

impl fmt::Display for IconError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ExecutableRequired => {
                f.write_str("Executable path is required for icon extraction")
            }
            Self::CustomIconRequired => f.write_str(&tr!("custom-icon-required")),
            Self::ReadFailed { path, error } => f.write_str(&tr!(
                "icon-read-failed",
                path = path.display().to_string(),
                error = error
            )),
            Self::SaveFailed { path, error } => f.write_str(&tr!(
                "icon-save-failed",
                error = format!("{}: {error}", path.display())
            )),
            Self::OpenFailed { path, error } => {
                write!(f, "Failed to open '{}': {error}", path.display())
            }
            Self::MetadataFailed { path, error } => {
                write!(
                    f,
                    "Failed to get metadata for '{}': {error}",
                    path.display()
                )
            }
            Self::ReadExeFailed { path, error } => {
                write!(f, "Failed to read '{}': {error}", path.display())
            }
            Self::NoIconResource(path) => {
                write!(f, "No icon resource found in '{}'", path.display())
            }
            Self::EncodeFailed(error) | Self::WriteFailed(error) => f.write_str(error),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DesktopError {
    UnexpectedGameId(String),
    Io { path: PathBuf, error: String },
    BackgroundTaskFailed,
}

impl fmt::Display for DesktopError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnexpectedGameId(id) => write!(f, "unexpected game ID {id:?}"),
            Self::Io { path, error } => write!(f, "{}: {error}", path.display()),
            Self::BackgroundTaskFailed => f.write_str(&tr!("internal-background-task-failed")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WindowError {
    Daemon(#[from] DaemonError),
    Icon(#[from] IconError),
    Desktop(#[from] DesktopError),
    FileChooserUnavailable,
    BackgroundTaskFailed,
    CustomGamePrefixRequired,
    CustomGroupPrefixRequired,
    ProtonPathMissing,
    GameNotFound,
    GroupNotFound,
    MoveGameGroupFailed,
    AddGameGroupFailed,
    MenuEntryCreateFailed(String),
    MenuEntryRemoveFailed(String),
    CloseGamesBeforeDeps,
    PrefixDepsDamaged,
}

impl fmt::Display for WindowError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Daemon(err) => err.fmt(f),
            Self::Icon(err) => err.fmt(f),
            Self::Desktop(err) => err.fmt(f),
            Self::FileChooserUnavailable => f.write_str(&tr!("file-chooser-unavailable")),
            Self::BackgroundTaskFailed => f.write_str(&tr!("internal-background-task-failed")),
            Self::CustomGamePrefixRequired => f.write_str(&tr!("custom-game-prefix-required")),
            Self::CustomGroupPrefixRequired => f.write_str(&tr!("custom-group-prefix-required")),
            Self::ProtonPathMissing => f.write_str(&tr!("proton-path-missing")),
            Self::GameNotFound => f.write_str(&tr!("game-not-found")),
            Self::GroupNotFound => f.write_str(&tr!("group-not-found")),
            Self::MoveGameGroupFailed => f.write_str(&tr!("failed-move-game-group")),
            Self::AddGameGroupFailed => f.write_str(&tr!("failed-add-game-group")),
            Self::MenuEntryCreateFailed(error) => {
                f.write_str(&tr!("failed-create-menu-entry", error = error))
            }
            Self::MenuEntryRemoveFailed(error) => {
                f.write_str(&tr!("failed-remove-menu-entry", error = error))
            }
            Self::CloseGamesBeforeDeps => f.write_str(&tr!("close-games-before-deps")),
            Self::PrefixDepsDamaged => f.write_str(&tr!("prefix-deps-damaged")),
        }
    }
}
