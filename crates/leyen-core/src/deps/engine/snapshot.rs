use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::time::UNIX_EPOCH;

use leyen_model::deps::{InstalledDependency, PrefixDependencyState};
use log::info;
use tokio::process::Command as AsyncCommand;

use crate::deps::recipes::get_dep_steps;
use crate::runtime::umu::get_umu_run_path;

use super::runner::{configure_umu_command_async, join_err, run_umu_command};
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

/// A program registered for removal under `HKLM\...\Uninstall`.
pub(super) struct UninstallEntry {
    pub(super) name: String,
    /// The command that removes it without asking, as Windows runs it.
    pub(super) quiet_command: Option<String>,
    /// Whether Windows Installer installed it, so `msiexec /x` removes it.
    pub(super) msi: bool,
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

/// The DLL overrides set in the prefix's registry, by name as Wine stores them.
pub(super) fn dll_overrides(prefix_path: &str) -> BTreeSet<String> {
    let text = fs::read_to_string(Path::new(prefix_path).join("user.reg")).unwrap_or_default();
    let mut in_section = false;
    let mut names = BTreeSet::new();
    for line in text.lines() {
        if line.starts_with('[') {
            in_section = line.starts_with("[Software\\\\Wine\\\\DllOverrides]");
        } else if in_section
            && let Some((name, _)) = line
                .strip_prefix('"')
                .and_then(|rest| rest.split_once("\"="))
        {
            names.insert(name.to_string());
        }
    }
    names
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
pub(super) fn forget_winetricks_verb(prefix_path: &str, verb: &str) -> Result<(), String> {
    let path = Path::new(prefix_path).join("winetricks.log");
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(err) => return Err(format!("Failed to read winetricks.log: {err}")),
    };
    let kept: Vec<&str> = text.lines().filter(|line| line.trim() != verb).collect();
    if kept.len() == text.lines().count() {
        return Ok(());
    }
    let mut out = kept.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    leyen_model::paths::atomic_write(&path, &out)
        .map_err(|err| format!("Failed to update winetricks.log: {err}"))
}

/// Whether `$WINEPREFIX/winetricks.log` lists `verb`.
pub(super) fn winetricks_logged(prefix_path: &str, verb: &str) -> bool {
    fs::read_to_string(Path::new(prefix_path).join("winetricks.log"))
        .is_ok_and(|text| text.lines().any(|line| line.trim() == verb))
}

pub(super) fn snapshot_prefix(prefix_path: &str) -> Result<PrefixSnapshot, String> {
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
    collect_snapshot(root, root, &mut snapshot)?;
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

fn collect_snapshot(
    root: &Path,
    current: &Path,
    snapshot: &mut PrefixSnapshot,
) -> Result<(), String> {
    let entries = fs::read_dir(current).map_err(|err| {
        format!(
            "Failed to read prefix directory '{}': {}",
            current.display(),
            err
        )
    })?;

    for entry in entries {
        let entry =
            entry.map_err(|err| format!("Failed to read prefix directory entry: {}", err))?;
        let path = entry.path();

        // Skip dosdevices to avoid redundant scanning and infinite loops (symlink cycles)
        if path.file_name().is_some_and(|n| n == "dosdevices") {
            continue;
        }

        // The sandbox's own directory in the prefix: caches, nothing a
        // dependency installs.
        if current == root && path.file_name().is_some_and(|n| n == ".leyen") {
            continue;
        }

        // Skip temp/cache directories irrelevant to dependency state
        if path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
            let lower = n.to_ascii_lowercase();
            matches!(lower.as_str(), "temp" | "tmp" | "cache" | "prefetch")
        }) {
            continue;
        }

        // Wine may still be tearing down temp files while we scan: an entry
        // that vanished between `read_dir` and `stat` is simply not there.
        let metadata = match entry.metadata() {
            Ok(metadata) => metadata,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(format!(
                    "Failed to read metadata for '{}': {}",
                    path.display(),
                    err
                ));
            }
        };

        if metadata.is_dir() {
            collect_snapshot(root, &path, snapshot)?;
            continue;
        }

        if !metadata.is_file() {
            continue;
        }

        // Skip volatile bookkeeping that changes on every Wine run and is not
        // meaningful dependency state (registry hives are tracked via overrides).
        if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".log")
                || lower.ends_with(".tmp")
                || matches!(
                    lower.as_str(),
                    "system.reg" | "user.reg" | "userdef.reg" | ".update-timestamp"
                )
            {
                continue;
            }
        }

        if let Some(relative) = path_to_prefix_relative(root, &path) {
            snapshot.files.insert(
                relative,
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
    }

    Ok(())
}

pub(super) fn diff_snapshots(before: &PrefixSnapshot, after: &PrefixSnapshot) -> StepChanges {
    let mut changes = StepChanges::default();

    for (path, fingerprint) in &after.files {
        let proton = before.proton_files.contains(path) || after.proton_files.contains(path);
        match before.files.get(path) {
            // Removing one of Proton's files would break the prefix.
            None if proton => {}
            None => changes.created_files.push(path.clone()),
            // Proton copies its files again with every run; a component that
            // replaced one changed its size.
            Some(previous) if proton && previous.len == fingerprint.len => {}
            Some(previous) if previous != fingerprint => changes.touched_existing_files = true,
            _ => {}
        }
    }

    if before
        .files
        .keys()
        .any(|path| !after.files.contains_key(path) && !before.proton_files.contains(path))
    {
        changes.touched_existing_files = true;
    }

    changes.created_files.sort();
    changes.created_files.dedup();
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

fn path_to_prefix_relative(prefix_root: &Path, path: &Path) -> Option<String> {
    path.strip_prefix(prefix_root)
        .ok()
        .map(|relative| {
            relative
                .components()
                .map(|component| component.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/")
        })
        .filter(|relative| !relative.is_empty())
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

pub(super) async fn remove_dll_overrides(
    prefix_path: &str,
    proton_path: &str,
    cache_dir: &str,
    dlls: &[String],
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    write_dll_overrides(prefix_path, proton_path, cache_dir, dlls, None, cancel).await
}

/// Sets (`Some(value)`) or deletes (`None`) `HKCU\Software\Wine\DllOverrides`
/// entries for `dlls` through `regedit /S`.
pub(super) async fn write_dll_overrides(
    prefix_path: &str,
    proton_path: &str,
    cache_dir: &str,
    dlls: &[String],
    value: Option<&str>,
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    if dlls.is_empty() {
        return Ok(());
    }
    tokio::fs::create_dir_all(cache_dir)
        .await
        .map_err(|err| format!("Failed to create dependency cache directory: {err}"))?;

    let reg_lines = dlls
        .iter()
        .map(|dll| match value {
            Some(value) => format!("\"{}\"=\"{}\"", dll, value),
            None => format!("\"{}\"=-", dll),
        })
        .collect::<Vec<_>>();
    let reg_content = format!(
        "Windows Registry Editor Version 5.00\r\n\r\n\
         [HKEY_CURRENT_USER\\Software\\Wine\\DllOverrides]\r\n\
         {}\r\n",
        reg_lines.join("\r\n")
    );

    // Unique per invocation: cache_dir is one global directory shared by every
    // prefix, so a fixed name here would let concurrent uninstalls for
    // different prefixes overwrite each other's file before regedit reads it.
    let reg_path = Path::new(cache_dir).join(format!(
        "dependency_overrides.{}.{}.reg",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    tokio::fs::write(&reg_path, reg_content)
        .await
        .map_err(|err| format!("Failed to write DLL override file: {err}"))?;

    let mut cmd = AsyncCommand::new(get_umu_run_path());
    configure_umu_command_async(&mut cmd, prefix_path, proton_path);
    cmd.args(["regedit.exe", "/S"]);
    cmd.arg(reg_path.as_os_str());

    let what = if value.is_some() { "apply" } else { "remove" };
    let result = run_umu_command(cmd, "regedit /S".to_string(), cancel).await;
    let _ = tokio::fs::remove_file(&reg_path).await;
    let output = result.map_err(|e| format!("Failed to {what} DLL overrides: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "Failed to {what} DLL overrides: regedit exited with status {}",
            output.status
        ));
    }
    Ok(())
}

/// Removes the programs registered under `entries` the way Windows would: a
/// program with a quiet uninstall command through it, which for an installer
/// bundle also removes the Windows Installer packages it brought, and the rest
/// of Windows Installer's own with `msiexec /x`. Deleting their files alone
/// leaves them registered, and their installer then refuses to put them back.
pub(super) async fn run_uninstallers(
    prefix_path: &str,
    proton_path: &str,
    entries: &[String],
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    let registered = |prefix: String| async move {
        tokio::task::spawn_blocking(move || uninstall_entries(&prefix))
            .await
            .map_err(join_err)
    };
    for quiet in [true, false] {
        let present = registered(prefix_path.to_string()).await?;
        for key in entries {
            let Some(entry) = present.get(key) else {
                continue;
            };
            let mut cmd = AsyncCommand::new(get_umu_run_path());
            configure_umu_command_async(&mut cmd, prefix_path, proton_path);
            match (quiet, &entry.quiet_command) {
                (true, Some(command)) => {
                    let Some((program, args)) = windows_command(prefix_path, command) else {
                        continue;
                    };
                    cmd.arg(program);
                    cmd.args(args);
                }
                (false, _) if entry.msi => {
                    let Some(code) = key.rsplit('\\').next() else {
                        continue;
                    };
                    cmd.args(["msiexec.exe", "/x", code, "/qn"]);
                }
                _ => continue,
            }
            info!("[dep] Uninstalling '{}'", entry.name);
            run_umu_command(cmd, format!("uninstall {}", entry.name), cancel.clone()).await?;
        }
    }
    // Their exit status says little through umu-run; what is still registered
    // says whether they went.
    let present = registered(prefix_path.to_string()).await?;
    let left: Vec<&str> = entries
        .iter()
        .filter_map(|key| present.get(key))
        .map(|entry| entry.name.as_str())
        .collect();
    if left.is_empty() {
        Ok(())
    } else {
        Err(format!("Could not uninstall {}", left.join(", ")))
    }
}

/// The programs registered for removal in the prefix, by their key under
/// `HKEY_LOCAL_MACHINE`, from `system.reg`, which Wine writes once a prefix's
/// wineserver has exited.
pub(super) fn uninstall_entries(prefix_path: &str) -> BTreeMap<String, UninstallEntry> {
    const SUFFIX: &str = "\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\";
    let text = fs::read(Path::new(prefix_path).join("system.reg"))
        .map(|bytes| String::from_utf8_lossy(&bytes).into_owned())
        .unwrap_or_default();
    let mut entries = BTreeMap::new();
    let mut current: Option<(String, UninstallEntry)> = None;
    for line in text.lines() {
        if let Some(header) = line.strip_prefix('[') {
            entries.extend(current.take());
            let Some((key, _)) = header.split_once(']') else {
                continue;
            };
            let key = unescape_reg(key);
            let Some((view, name)) = key.split_once(SUFFIX) else {
                continue;
            };
            if (view == "Software" || view == "Software\\Wow6432Node") && !name.contains('\\') {
                let entry = UninstallEntry {
                    name: name.to_string(),
                    quiet_command: None,
                    msi: false,
                };
                current = Some((key.clone(), entry));
            }
        } else if let Some((_, entry)) = current.as_mut() {
            if let Some(value) = line.strip_prefix("\"DisplayName\"=") {
                entry.name = reg_string(value);
            } else if let Some(value) = line.strip_prefix("\"QuietUninstallString\"=") {
                entry.quiet_command = Some(reg_string(value));
            } else if line == "\"WindowsInstaller\"=dword:00000001" {
                entry.msi = true;
            }
        }
    }
    entries.extend(current);
    entries
}

/// For a component recorded before its uninstall entries were: the programs
/// whose quiet uninstaller is one of its files, an installer bundle in the
/// package cache, which removes the packages it installed with it.
pub(super) fn bundles_among(prefix_path: &str, created_files: &[String]) -> Vec<String> {
    let root = Path::new(prefix_path);
    let files: HashSet<PathBuf> = created_files.iter().map(|file| root.join(file)).collect();
    uninstall_entries(prefix_path)
        .into_iter()
        .filter(|(_, entry)| {
            entry
                .quiet_command
                .as_deref()
                .and_then(|command| windows_command(prefix_path, command))
                .is_some_and(|(program, _)| files.contains(&program))
        })
        .map(|(key, _)| key)
        .collect()
}

/// A string value as `system.reg` writes it: quoted, escaped, and after a
/// `str(n):` type tag when it is not a plain string.
fn reg_string(value: &str) -> String {
    let value = value
        .strip_prefix("str(")
        .and_then(|rest| rest.split_once("):"))
        .map_or(value, |(_, rest)| rest);
    unescape_reg(value.trim_matches('"'))
}

fn unescape_reg(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            if let Some(next) = chars.next() {
                out.push(next);
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// A Windows command line on drive C: of the prefix, as the program's path in
/// the prefix and its arguments.
pub(super) fn windows_command(prefix_path: &str, command: &str) -> Option<(PathBuf, Vec<String>)> {
    let command = command.trim();
    let (program, args) = match command.strip_prefix('"') {
        Some(rest) => rest.split_once('"')?,
        None => command.split_once(' ').unwrap_or((command, "")),
    };
    let relative = program
        .strip_prefix("C:\\")
        .or_else(|| program.strip_prefix("c:\\"))?;
    let path = Path::new(prefix_path)
        .join("drive_c")
        .join(relative.replace('\\', "/"));
    Some((path, args.split_whitespace().map(str::to_string).collect()))
}

pub(super) async fn unregister_dlls(
    prefix_path: &str,
    proton_path: &str,
    dlls: &[String],
    cancel: Arc<AtomicBool>,
) -> Result<(), String> {
    for dll in dlls {
        let mut cmd = AsyncCommand::new(get_umu_run_path());
        configure_umu_command_async(&mut cmd, prefix_path, proton_path);
        cmd.args(["regsvr32.exe", "/u", "/s", dll]);

        let output = run_umu_command(cmd, format!("regsvr32 /u {}", dll), cancel.clone())
            .await
            .map_err(|e| format!("Failed to unregister '{}': {}", dll, e))?;
        if !output.status.success() {
            return Err(format!(
                "Failed to unregister '{}': regsvr32 exited with status {}",
                dll, output.status
            ));
        }
    }

    Ok(())
}

pub(super) fn remove_created_files(prefix_path: &str, files: &[String]) -> Result<(), String> {
    let prefix_root = Path::new(prefix_path);
    let mut files = files.to_vec();
    files.sort_by_key(|path| std::cmp::Reverse(path.matches('/').count()));

    for relative in &files {
        // Tracked paths come from a state file inside the prefix; anything but
        // plain relative components, or a folder on the way that is a link (Wine
        // links the user folders to the home directory), could reach outside it.
        if !Path::new(relative)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
            || passes_through_link(prefix_root, relative)
        {
            return Err(format!(
                "Refusing to remove tracked file '{}': path escapes the prefix",
                relative
            ));
        }
        let path = prefix_root.join(relative);
        match fs::remove_file(&path) {
            Ok(()) => prune_empty_parent_dirs(prefix_root, &path),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(format!(
                    "Failed to remove tracked file '{}': {}",
                    path.display(),
                    err
                ));
            }
        }
    }

    Ok(())
}

/// Whether a folder between `prefix_root` and the file `relative` is a symlink.
fn passes_through_link(prefix_root: &Path, relative: &str) -> bool {
    let mut folder = prefix_root.to_path_buf();
    let Some(parent) = Path::new(relative).parent() else {
        return false;
    };
    parent.components().any(|component| {
        folder.push(component);
        fs::symlink_metadata(&folder).is_ok_and(|meta| meta.file_type().is_symlink())
    })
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
