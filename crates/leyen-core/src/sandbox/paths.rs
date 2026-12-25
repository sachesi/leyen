use std::fs;
use std::path::{Component, Path, PathBuf};

use leyen_model::models::SandboxFolder;
use leyen_model::paths::{get_config_dir, get_data_dir};
use leyen_model::tr;

use super::{HostLayout, SandboxRequest, Share};

/// Folders that are never shared, whatever the settings say, resolved like the
/// folder they are compared with: `/home` is a symlink on some systems. It is on
/// the list in its own right, not only as the parent of `$HOME`: a daemon whose
/// home is elsewhere would otherwise hand a game everyone's home directory.
fn forbidden_folders() -> Vec<PathBuf> {
    let mut forbidden: Vec<PathBuf> = [
        "/", "/boot", "/dev", "/etc", "/home", "/nix", "/proc", "/root", "/run", "/sys", "/usr",
        "/var",
    ]
    .iter()
    .map(PathBuf::from)
    .collect();
    if let Ok(home) = std::env::var("HOME") {
        forbidden.push(PathBuf::from(home));
    }
    forbidden.extend(leyen_folders());
    forbidden
        .into_iter()
        .map(|path| fs::canonicalize(&path).unwrap_or(path))
        .collect()
}

/// Leyen's configuration and the launcher it installed: what Leyen runs next.
/// Nothing inside them is shared either.
fn leyen_folders() -> [PathBuf; 2] {
    [get_config_dir(), get_data_dir().join("core")]
}

/// Refuses a folder that is, or holds, one of [`forbidden_folders`]. The path is
/// resolved first, so a symlink cannot stand in for a folder refused by name.
pub fn check_folder(folder: &SandboxFolder) -> Result<Share, String> {
    let path = Path::new(folder.path.trim());
    if !path.is_absolute() {
        return Err(tr!("sandbox-path-not-absolute", path = &folder.path));
    }
    let resolved = fs::canonicalize(path).map_err(|e| {
        tr!(
            "sandbox-folder-cannot-use",
            path = &folder.path,
            error = e.to_string()
        )
    })?;
    if !resolved.is_dir() {
        return Err(tr!("sandbox-path-not-folder", path = &folder.path));
    }
    let inside_leyen = leyen_folders()
        .iter()
        .map(|path| fs::canonicalize(path).unwrap_or_else(|_| path.clone()))
        .any(|path| resolved.starts_with(path));
    for forbidden in forbidden_folders() {
        if forbidden == resolved || inside_leyen {
            return Err(tr!("sandbox-folder-protected", path = &folder.path));
        }
        if forbidden.starts_with(&resolved) {
            return Err(tr!(
                "sandbox-folder-holds-protected",
                path = &folder.path,
                protected = forbidden.display().to_string()
            ));
        }
    }
    Ok(Share {
        path: path.to_path_buf(),
        writable: folder.writable,
    })
}

/// Turns the folders of a launch into shares, and returns what had to be refused
/// so the caller can say so rather than silently drop it.
pub fn shares_from(folders: &[SandboxFolder]) -> (Vec<Share>, Vec<String>) {
    let mut shares = Vec::new();
    let mut refused = Vec::new();
    for folder in folders {
        match check_folder(folder) {
            Ok(share) => shares.push(share),
            Err(reason) => refused.push(reason),
        }
    }
    (shares, refused)
}

/// Validates a prefix path before creating any directories on disk: rejects
/// empty, relative, `..`, existing symlink/non-directory paths, and targets
/// resolving into or containing protected system/Leyen folders.
pub fn validate_prefix_path(raw: &str) -> Result<PathBuf, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(tr!("prefix-path-required"));
    }
    let path = Path::new(trimmed);
    if !path.is_absolute() {
        return Err(tr!("sandbox-path-not-absolute", path = raw));
    }
    if path.components().any(|c| matches!(c, Component::ParentDir)) {
        return Err(tr!("sandbox-folder-protected", path = raw));
    }
    if let Ok(meta) = fs::symlink_metadata(path)
        && (meta.file_type().is_symlink() || !meta.is_dir())
    {
        return Err(tr!("sandbox-path-not-folder", path = raw));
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
    let mut resolved = fs::canonicalize(ancestor).map_err(|e| {
        tr!(
            "sandbox-folder-cannot-use",
            path = raw,
            error = e.to_string()
        )
    })?;
    for segment in tail.into_iter().rev() {
        resolved.push(segment);
    }

    let system_forbidden = [
        "/boot", "/dev", "/etc", "/nix", "/proc", "/root", "/run", "/sys", "/usr",
    ];
    let inside_system = system_forbidden
        .iter()
        .map(|folder| fs::canonicalize(folder).unwrap_or_else(|_| PathBuf::from(folder)))
        .any(|folder| resolved.starts_with(folder));
    let inside_leyen = leyen_folders()
        .iter()
        .map(|folder| fs::canonicalize(folder).unwrap_or_else(|_| folder.clone()))
        .any(|folder| resolved.starts_with(folder));
    if inside_system || inside_leyen {
        return Err(tr!("sandbox-folder-protected", path = raw));
    }
    for forbidden in forbidden_folders() {
        if forbidden == resolved {
            return Err(tr!("sandbox-folder-protected", path = raw));
        }
        if forbidden.starts_with(&resolved) {
            return Err(tr!(
                "sandbox-folder-holds-protected",
                path = raw,
                protected = forbidden.display().to_string()
            ));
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
) -> Result<(), String> {
    let prefix = validate_prefix_path(&request.prefix_path)?;
    let failed = |directory: &Path, e: std::io::Error| {
        tr!(
            "sandbox-dir-prepare-failed",
            path = directory.display().to_string(),
            error = e.to_string()
        )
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
