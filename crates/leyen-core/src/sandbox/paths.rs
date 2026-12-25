use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use leyen_model::models::SandboxFolder;
use leyen_model::paths::{get_config_dir, get_data_dir};

use super::{HostLayout, SandboxError, SandboxRequest, Share};

fn static_forbidden_roots() -> &'static [PathBuf] {
    static ROOTS: OnceLock<Vec<PathBuf>> = OnceLock::new();
    ROOTS.get_or_init(|| {
        [
            "/", "/boot", "/dev", "/etc", "/home", "/nix", "/proc", "/root", "/run", "/sys",
            "/usr", "/var",
        ]
        .iter()
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))
        .collect()
    })
}

fn static_system_forbidden() -> &'static [PathBuf] {
    static SYSTEM: OnceLock<Vec<PathBuf>> = OnceLock::new();
    SYSTEM.get_or_init(|| {
        [
            "/boot", "/dev", "/etc", "/nix", "/proc", "/root", "/run", "/sys", "/usr",
        ]
        .iter()
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| PathBuf::from(path)))
        .collect()
    })
}

struct DynamicForbidden {
    home: Option<PathBuf>,
    leyen: [PathBuf; 2],
}

impl DynamicForbidden {
    fn resolve() -> Self {
        let home = std::env::var("HOME")
            .ok()
            .map(|p| fs::canonicalize(&p).unwrap_or_else(|_| PathBuf::from(p)));
        let leyen = [get_config_dir(), get_data_dir().join("core")]
            .map(|p| fs::canonicalize(&p).unwrap_or(p));
        Self { home, leyen }
    }

    fn iter_all(&self) -> impl Iterator<Item = &PathBuf> {
        static_forbidden_roots()
            .iter()
            .chain(self.home.iter())
            .chain(self.leyen.iter())
    }
}

/// Refuses a folder that is, or holds, one of the forbidden system, home, or
/// Leyen folders. The path is resolved first, so a symlink cannot stand in for
/// a folder refused by name.
pub fn check_folder(folder: &SandboxFolder) -> Result<Share, SandboxError> {
    let dynamic = DynamicForbidden::resolve();
    check_folder_with(folder, &dynamic)
}

fn check_folder_with(
    folder: &SandboxFolder,
    dynamic: &DynamicForbidden,
) -> Result<Share, SandboxError> {
    let path = Path::new(folder.path.trim());
    if !path.is_absolute() {
        return Err(SandboxError::PathNotAbsolute(folder.path.clone()));
    }
    let resolved = fs::canonicalize(path).map_err(|e| SandboxError::FolderCannotUse {
        path: folder.path.clone(),
        error: e.to_string(),
    })?;
    if !resolved.is_dir() {
        return Err(SandboxError::PathNotFolder(folder.path.clone()));
    }
    if dynamic.leyen.iter().any(|p| resolved.starts_with(p)) {
        return Err(SandboxError::FolderProtected(folder.path.clone()));
    }
    for forbidden in dynamic.iter_all() {
        if *forbidden == resolved {
            return Err(SandboxError::FolderProtected(folder.path.clone()));
        }
        if forbidden.starts_with(&resolved) {
            return Err(SandboxError::FolderHoldsProtected {
                path: folder.path.clone(),
                protected: forbidden.display().to_string(),
            });
        }
    }
    Ok(Share {
        path: path.to_path_buf(),
        writable: folder.writable,
    })
}

/// Turns the folders of a launch into shares, and returns what had to be refused
/// so the caller can say so rather than silently drop it.
pub fn shares_from(folders: &[SandboxFolder]) -> (Vec<Share>, Vec<SandboxError>) {
    let mut shares = Vec::new();
    let mut refused = Vec::new();
    if folders.is_empty() {
        return (shares, refused);
    }
    let dynamic = DynamicForbidden::resolve();
    for folder in folders {
        match check_folder_with(folder, &dynamic) {
            Ok(share) => shares.push(share),
            Err(reason) => refused.push(reason),
        }
    }
    (shares, refused)
}

/// Validates a prefix path before creating any directories on disk: rejects
/// empty, relative, `..`, existing symlink/non-directory paths, and targets
/// resolving into or containing protected system/Leyen folders.
pub fn validate_prefix_path(raw: &str) -> Result<PathBuf, SandboxError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(SandboxError::PrefixPathRequired);
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(SandboxError::PathNotAbsolute(raw.to_string()));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(SandboxError::FolderProtected(raw.to_string()));
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(SandboxError::PathNotFolder(raw.to_string()));
    }

    let mut ancestor = path;
    let mut tail = Vec::new();
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            break;
        };
        tail.push(name.to_os_string());
        let Some(parent) = ancestor.parent() else {
            break;
        };
        ancestor = parent;
    }
    let mut resolved = fs::canonicalize(ancestor).map_err(|e| SandboxError::FolderCannotUse {
        path: raw.to_string(),
        error: e.to_string(),
    })?;
    for segment in tail.into_iter().rev() {
        resolved.push(segment);
    }

    let dynamic = DynamicForbidden::resolve();
    let inside_system = static_system_forbidden()
        .iter()
        .any(|folder| resolved.starts_with(folder));
    let inside_leyen = dynamic
        .leyen
        .iter()
        .any(|folder| resolved.starts_with(folder));
    if inside_system || inside_leyen {
        return Err(SandboxError::FolderProtected(raw.to_string()));
    }
    for forbidden in dynamic.iter_all() {
        if *forbidden == resolved {
            return Err(SandboxError::FolderProtected(raw.to_string()));
        }
        if forbidden.starts_with(&resolved) {
            return Err(SandboxError::FolderHoldsProtected {
                path: raw.to_string(),
                protected: forbidden.display().to_string(),
            });
        }
    }
    Ok(path.to_path_buf())
}

/// `bwrap` refuses a bind whose source is missing. The prefix too: a dependency
/// install that starts with `createprefix` runs in one that does not exist yet.
/// umu's folders are bound only if they exist, and without them what it downloads
/// goes with the sandbox's home directory.
pub(super) fn prepare_directories(
    request: &SandboxRequest,
    host: &HostLayout,
) -> Result<(), SandboxError> {
    let prefix = validate_prefix_path(&request.prefix_path)?;
    let failed = |directory: &Path, e: std::io::Error| SandboxError::DirPrepareFailed {
        path: directory.to_path_buf(),
        error: e.to_string(),
    };
    fs::create_dir_all(&prefix).map_err(|e| failed(&prefix, e))?;
    // Bound read-write like the game's own folder, so held to the same rule.
    check_folder(&SandboxFolder {
        path: request.prefix_path.clone(),
        writable: true,
    })?;
    // A link here, left by a program from before the folder was read-only in its
    // sandbox, is refused rather than followed.
    let leyen = prefix.join(".leyen");
    for directory in [leyen.clone(), leyen.join("cache")] {
        match fs::symlink_metadata(&directory) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(failed(&directory, std::io::ErrorKind::NotADirectory.into())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                fs::create_dir(&directory).map_err(|e| failed(&directory, e))?;
            }
            Err(e) => return Err(failed(&directory, e)),
        }
    }
    // Without one a game still runs, only umu fetches again what it would keep.
    for directory in &host.umu_writable {
        if let Err(e) = fs::create_dir_all(directory) {
            log::warn!("{}", failed(directory, e));
        }
    }
    Ok(())
}
