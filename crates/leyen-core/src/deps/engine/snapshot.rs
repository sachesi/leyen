use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use leyen_model::deps::{InstalledDependency, PrefixDependencyState};
use log::info;

use crate::deps::DepError;
use crate::deps::recipes::get_dep_steps;

use super::registry::{dll_overrides, uninstall_entries};
use super::steps::{DepStepAction, StepChanges};

#[derive(Default)]
pub(super) struct PrefixSnapshot {
    pub(super) files: BTreeMap<String, FileFingerprint>,
    /// Files Proton put in the prefix and keeps up to date itself.
    pub(super) proton_files: HashSet<String>,
    /// What the registry and winetricks keep outside the files above.
    pub(super) dll_overrides: BTreeSet<String>,
    pub(super) winetricks_verbs: BTreeSet<String>,
    pub(super) uninstall_entries: BTreeSet<String>,
}

/// File signature: (len, mtime). May miss same-size+same-mtime in-place edits.
#[derive(Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub(super) struct FileFingerprint {
    pub(super) len: u64,
    pub(super) modified_epoch_seconds: u64,
}

pub(super) enum CleanupAction {
    RunUninstallers(Vec<String>),
    RemoveDllOverrides(Vec<String>),
    UnregisterDlls(Vec<String>),
    RemoveCreatedFiles(Vec<String>),
}

/// The verbs `$WINEPREFIX/winetricks.log` lists.
fn winetricks_verbs(prefix_path: &str) -> BTreeSet<String> {
    fs::read_to_string(Path::new(prefix_path).join("winetricks.log"))
        .unwrap_or_default()
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_string)
        .collect()
}

/// Drops `verb` from `$WINEPREFIX/winetricks.log`. umu consults that file
/// before running winetricks and refuses a verb it lists.
pub(super) fn forget_winetricks_verb(prefix_path: &str, verb: &str) -> Result<(), DepError> {
    let path = Path::new(prefix_path).join("winetricks.log");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(DepError::WinetricksLogRead(err)),
    };
    let kept: Vec<&str> = text.lines().filter(|line| line.trim() != verb).collect();
    if kept.len() == text.lines().count() {
        return Ok(());
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    leyen_model::paths::atomic_write(&path, &out).map_err(DepError::WinetricksLogWrite)
}

/// Whether `$WINEPREFIX/winetricks.log` lists `verb`.
pub(super) fn winetricks_logged(prefix_path: &str, verb: &str) -> bool {
    fs::read_to_string(Path::new(prefix_path).join("winetricks.log"))
        .is_ok_and(|text| text.lines().any(|line| line.trim() == verb))
}

pub(super) fn snapshot_prefix(prefix_path: &str) -> Result<PrefixSnapshot, DepError> {
    let root = Path::new(prefix_path);
    if !root.exists() {
        info!(
            "[dep] Prefix {} does not exist, empty snapshot",
            prefix_path
        );
        return Ok(PrefixSnapshot::default());
    }

    let mut snapshot = PrefixSnapshot {
        proton_files: proton_files(root),
        dll_overrides: dll_overrides(prefix_path),
        winetricks_verbs: winetricks_verbs(prefix_path),
        uninstall_entries: uninstall_entries(prefix_path).into_keys().collect(),
        ..PrefixSnapshot::default()
    };
    let mut relative = String::new();
    collect_snapshot(root, root, &mut relative, &mut snapshot)?;
    info!(
        "[dep] Snapshot: {} files in {}",
        snapshot.files.len(),
        prefix_path
    );
    Ok(snapshot)
}

/// What Proton owns in the prefix: the files its `tracked_files` lists, and its
/// own bookkeeping at the top. Proton rewrites some of them on every run, the
/// DXVK and VKD3D libraries among them, and puts them back on an upgrade.
fn proton_files(root: &Path) -> HashSet<String> {
    let mut files: HashSet<String> = fs::read_to_string(root.join("tracked_files"))
        .unwrap_or_default()
        .lines()
        .filter(|line| !line.is_empty() && !line.ends_with('/'))
        .map(str::to_string)
        .collect();
    files.extend(
        [
            "tracked_files",
            "version",
            "config_info",
            "pfx.lock",
            "creation_sync_guard",
        ]
        .map(str::to_string),
    );
    files
}

fn is_skipped_dir_name(name: &str) -> bool {
    name.eq_ignore_ascii_case("temp")
        || name.eq_ignore_ascii_case("tmp")
        || name.eq_ignore_ascii_case("cache")
        || name.eq_ignore_ascii_case("prefetch")
}

fn is_volatile_file_name(name: &str) -> bool {
    let bytes = name.as_bytes();
    let ends_with_ci = |suffix: &[u8]| {
        bytes.len() >= suffix.len()
            && bytes[bytes.len() - suffix.len()..].eq_ignore_ascii_case(suffix)
    };
    ends_with_ci(b".log")
        || ends_with_ci(b".tmp")
        || name.eq_ignore_ascii_case("system.reg")
        || name.eq_ignore_ascii_case("user.reg")
        || name.eq_ignore_ascii_case("userdef.reg")
        || name.eq_ignore_ascii_case(".update-timestamp")
}

fn collect_snapshot(
    root: &Path,
    current: &Path,
    relative: &mut String,
    snapshot: &mut PrefixSnapshot,
) -> Result<(), DepError> {
    let entries = fs::read_dir(current).map_err(|source| DepError::PrefixDirRead {
        path: current.to_path_buf(),
        source,
    })?;

    for entry in entries {
        let entry = entry.map_err(DepError::PrefixDirEntry)?;
        let file_name = entry.file_name();
        let name_str = file_name.to_str();

        // Skip dosdevices to avoid redundant scanning and infinite loops (symlink cycles)
        if file_name == "dosdevices" {
            continue;
        }
        if current == root && file_name == ".leyen" {
            continue;
        }
        if name_str.is_some_and(is_skipped_dir_name) {
            continue;
        }

        let path = entry.path();
        let file_type = match entry.file_type() {
            Ok(ft) => ft,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(source) => return Err(DepError::PrefixMetadata { path, source }),
        };

        // Never follow symlinks: umu/Proton prefixes contain self-loops (`pfx -> .`),
        // user-directory aliases, and links into `$HOME` that `remove_created_files`
        // refuses to traverse.
        if file_type.is_symlink() {
            continue;
        }

        let base_len = relative.len();
        if !relative.is_empty() {
            relative.push('/');
        }
        match name_str {
            Some(s) => relative.push_str(s),
            None => relative.push_str(&file_name.to_string_lossy()),
        }

        if file_type.is_dir() {
            collect_snapshot(root, &path, relative, snapshot)?;
        } else if file_type.is_file() && !name_str.is_some_and(is_volatile_file_name) {
            match entry.metadata() {
                Ok(metadata) => record_snapshot_file(name_str, &metadata, relative, snapshot),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(source) => return Err(DepError::PrefixMetadata { path, source }),
            }
        }
        relative.truncate(base_len);
    }

    Ok(())
}

fn record_snapshot_file(
    name_str: Option<&str>,
    metadata: &fs::Metadata,
    relative: &str,
    snapshot: &mut PrefixSnapshot,
) {
    if name_str.is_some_and(is_volatile_file_name) || relative.is_empty() {
        return;
    }
    snapshot.files.insert(
        relative.to_string(),
        FileFingerprint {
            len: metadata.len(),
            modified_epoch_seconds: metadata
                .modified()
                .ok()
                .and_then(|value| value.duration_since(UNIX_EPOCH).ok())
                .map(|value| value.as_secs())
                .unwrap_or(0),
        },
    );
}

pub(super) fn diff_snapshots(before: &PrefixSnapshot, after: &PrefixSnapshot) -> StepChanges {
    let mut changes = StepChanges::default();
    let mut before_iter = before.files.iter().peekable();
    let mut after_iter = after.files.iter().peekable();

    while let (Some(&(b_path, b_fp)), Some(&(a_path, a_fp))) =
        (before_iter.peek(), after_iter.peek())
    {
        match b_path.cmp(a_path) {
            std::cmp::Ordering::Equal => {
                if b_fp != a_fp {
                    let proton =
                        before.proton_files.contains(a_path) || after.proton_files.contains(a_path);
                    if !proton || b_fp.len != a_fp.len {
                        changes.touched_existing_files = true;
                    }
                }
                before_iter.next();
                after_iter.next();
            }
            std::cmp::Ordering::Less => {
                if !before.proton_files.contains(b_path) {
                    changes.touched_existing_files = true;
                }
                before_iter.next();
            }
            std::cmp::Ordering::Greater => {
                let proton =
                    before.proton_files.contains(a_path) || after.proton_files.contains(a_path);
                if !proton {
                    changes.created_files.push(a_path.clone());
                }
                after_iter.next();
            }
        }
    }

    for (b_path, _) in before_iter {
        if !before.proton_files.contains(b_path) {
            changes.touched_existing_files = true;
            break;
        }
    }
    for (a_path, _) in after_iter {
        let proton = before.proton_files.contains(a_path) || after.proton_files.contains(a_path);
        if !proton {
            changes.created_files.push(a_path.clone());
        }
    }

    // An override that was there before stays: it is not this component's.
    changes.dll_overrides = after
        .dll_overrides
        .difference(&before.dll_overrides)
        .cloned()
        .collect();
    changes.winetricks_verbs = after
        .winetricks_verbs
        .difference(&before.winetricks_verbs)
        .cloned()
        .collect();
    changes.uninstall_entries = after
        .uninstall_entries
        .difference(&before.uninstall_entries)
        .cloned()
        .collect();
    info!(
        "[dep] Diff: {} files created, touched_existing={}",
        changes.created_files.len(),
        changes.touched_existing_files
    );
    changes
}

/// The DLL overrides `verb` sets, as winetricks writes them: with a leading
/// `*`, and removed only under that name.
pub(super) fn winetricks_known_dll_overrides(verb: &str) -> Vec<String> {
    let dlls = match verb {
        "d3dx9" => (24..=43).map(|n| format!("d3dx9_{n}")).collect(),
        "d3dcompiler_42" | "d3dcompiler_43" | "d3dcompiler_46" | "d3dcompiler_47" | "d3dx11_42"
        | "d3dx11_43" | "dx8vb" | "amstream" | "devenum" | "dmband" | "dmcompos" | "dmime"
        | "dmloader" | "dmscript" | "dmstyle" | "dmsynth" | "dmusic" | "dmusic32" | "dsound"
        | "dswave" | "qasf" | "qcap" | "qdvd" | "qedit" | "quartz" => vec![verb.to_string()],
        _ => Vec::new(),
    };
    dlls.into_iter().map(|dll| format!("*{dll}")).collect()
}

/// The DLL overrides of `dep_id` that no other installed component set too:
/// removing one another needs would break that one (dotnet40 and dotnet48 both
/// set mscoree).
pub(super) fn overrides_to_remove(state: &PrefixDependencyState, dep_id: &str) -> Vec<String> {
    let Some(installed) = state.installed.get(dep_id) else {
        return Vec::new();
    };
    set_overrides(dep_id, installed)
        .into_iter()
        .filter(|dll| {
            !state
                .installed
                .iter()
                .any(|(id, other)| id != dep_id && set_overrides(id, other).contains(dll))
        })
        .collect()
}

/// The overrides `dep_id` set. A winetricks component recorded before its
/// verbs were recorded has its overrides named without winetricks' `*`, and
/// with verbs that set others' too, so they come from what its verbs set.
fn set_overrides(dep_id: &str, installed: &InstalledDependency) -> Vec<String> {
    let verbs = recipe_verbs(dep_id);
    if verbs.is_empty() || !installed.winetricks_verbs.is_empty() {
        return installed.dll_overrides.clone();
    }
    verbs
        .iter()
        .flat_map(|verb| winetricks_known_dll_overrides(verb))
        .collect()
}

/// The winetricks verbs the steps of `dep_id` run.
fn recipe_verbs(dep_id: &str) -> Vec<String> {
    get_dep_steps(dep_id)
        .into_iter()
        .filter_map(|step| match step.action {
            DepStepAction::RunWinetricks { verb } => Some(verb),
            _ => None,
        })
        .collect()
}

/// The verbs to drop from winetricks.log with `dep_id`: those its install
/// logged, and its own, unless another installed component has them too.
pub(super) fn verbs_to_forget(state: &PrefixDependencyState, dep_id: &str) -> Vec<String> {
    let verbs = |id: &str, installed: &InstalledDependency| -> BTreeSet<String> {
        let mut verbs: BTreeSet<String> = installed.winetricks_verbs.iter().cloned().collect();
        verbs.extend(recipe_verbs(id));
        verbs
    };
    let Some(installed) = state.installed.get(dep_id) else {
        return Vec::new();
    };
    verbs(dep_id, installed)
        .into_iter()
        .filter(|verb| {
            !state
                .installed
                .iter()
                .any(|(id, other)| id != dep_id && verbs(id, other).contains(verb))
        })
        .collect()
}

pub(super) fn build_cleanup_actions(
    installed: &InstalledDependency,
) -> Vec<(String, CleanupAction)> {
    let mut actions = Vec::new();

    // First, while the uninstallers it keeps among its files are still there.
    if !installed.uninstall_entries.is_empty() {
        actions.push((
            "Running the uninstallers…".to_string(),
            CleanupAction::RunUninstallers(installed.uninstall_entries.clone()),
        ));
    }

    if !installed.dll_overrides.is_empty() {
        actions.push((
            "Removing tracked DLL overrides…".to_string(),
            CleanupAction::RemoveDllOverrides(installed.dll_overrides.clone()),
        ));
    }

    if !installed.registered_dlls.is_empty() {
        actions.push((
            "Unregistering tracked DLLs…".to_string(),
            CleanupAction::UnregisterDlls(installed.registered_dlls.clone()),
        ));
    }

    if !installed.created_files.is_empty() {
        actions.push((
            format!("Removing {} tracked files…", installed.created_files.len()),
            CleanupAction::RemoveCreatedFiles(installed.created_files.clone()),
        ));
    }

    actions
}

pub(super) fn remove_created_files(prefix_path: &str, files: &[String]) -> Result<(), DepError> {
    let prefix_root = Path::new(prefix_path);
    let mut files = files.to_vec();
    files.sort_by_key(|path| std::cmp::Reverse(path.matches('/').count()));
    let mut verified_dirs: HashSet<PathBuf> = HashSet::new();

    for relative in &files {
        // Tracked paths come from a state file inside the prefix; anything but
        // plain relative components, or a folder on the way that is a link (Wine
        // links the user folders to the home directory), could reach outside it.
        if !Path::new(relative)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            || passes_through_link(prefix_root, relative, &mut verified_dirs)
        {
            return Err(DepError::PathEscapesPrefix(relative.clone()));
        }
        let path = prefix_root.join(relative);
        match fs::remove_file(&path) {
            Ok(()) => prune_empty_parent_dirs(prefix_root, &path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(DepError::RemoveTrackedFile { path, source });
            }
        }
    }

    Ok(())
}

/// Whether a folder between `prefix_root` and the file `relative` is a symlink.
fn passes_through_link(
    prefix_root: &Path,
    relative: &str,
    verified_dirs: &mut HashSet<PathBuf>,
) -> bool {
    let Some(parent) = Path::new(relative).parent() else {
        return false;
    };
    let full_parent = prefix_root.join(parent);
    if verified_dirs.contains(&full_parent) {
        return false;
    }
    let mut folder = prefix_root.to_path_buf();
    for component in parent.components() {
        folder.push(component);
        if verified_dirs.contains(&folder) {
            continue;
        }
        if fs::symlink_metadata(&folder).is_ok_and(|meta| meta.file_type().is_symlink()) {
            return true;
        }
        verified_dirs.insert(folder.clone());
    }
    false
}

fn prune_empty_parent_dirs(prefix_root: &Path, file_path: &Path) {
    let mut current = file_path.parent().map(PathBuf::from);
    while let Some(path) = current {
        if path == prefix_root {
            break;
        }

        match fs::remove_dir(&path) {
            Ok(()) => current = path.parent().map(PathBuf::from),
            Err(err) if err.kind() == std::io::ErrorKind::DirectoryNotEmpty => break,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                current = path.parent().map(PathBuf::from)
            }
            Err(_) => break,
        }
    }
}
