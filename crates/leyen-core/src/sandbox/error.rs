use std::fmt;
use std::path::PathBuf;

use leyen_model::tr;

#[derive(Debug, Clone, thiserror::Error)]
pub enum SandboxError {
    BubblewrapRequired,
    NsenterRequired,
    BubblewrapStartFailed(String),
    CreateFailed(String),
    PrepareFailed(String),
    PrefixPathRequired,
    PathNotAbsolute(String),
    PathNotFolder(String),
    FolderCannotUse { path: String, error: String },
    FolderProtected(String),
    FolderHoldsProtected { path: String, protected: String },
    DirPrepareFailed { path: PathBuf, error: String },
    PidnsFailed,
}

impl SandboxError {
    pub(super) fn prepare(error: impl fmt::Display) -> Self {
        Self::PrepareFailed(error.to_string())
    }
}

impl fmt::Display for SandboxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let message = match self {
            Self::BubblewrapRequired => tr!("sandbox-bubblewrap-required"),
            Self::NsenterRequired => tr!("sandbox-nsenter-required"),
            Self::BubblewrapStartFailed(error) => {
                tr!("sandbox-bubblewrap-start-failed", error = error)
            }
            Self::CreateFailed(reason) => tr!("sandbox-create-failed", reason = reason),
            Self::PrepareFailed(error) => tr!("sandbox-prepare-failed", error = error),
            Self::PrefixPathRequired => tr!("prefix-path-required"),
            Self::PathNotAbsolute(path) => tr!("sandbox-path-not-absolute", path = path),
            Self::PathNotFolder(path) => tr!("sandbox-path-not-folder", path = path),
            Self::FolderCannotUse { path, error } => {
                tr!("sandbox-folder-cannot-use", path = path, error = error)
            }
            Self::FolderProtected(path) => tr!("sandbox-folder-protected", path = path),
            Self::FolderHoldsProtected { path, protected } => {
                tr!(
                    "sandbox-folder-holds-protected",
                    path = path,
                    protected = protected
                )
            }
            Self::DirPrepareFailed { path, error } => tr!(
                "sandbox-dir-prepare-failed",
                path = path.display().to_string(),
                error = error
            ),
            Self::PidnsFailed => tr!("sandbox-pidns-failed"),
        };
        f.write_str(&message)
    }
}
