use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use log::info;
use tokio::process::Command as AsyncCommand;

use crate::deps::DepError;
use crate::runtime::umu::get_umu_run_path;

use super::runner::{configure_umu_command_async, run_umu_command};

/// A program registered for removal under `HKLM\...\Uninstall`.
pub(super) struct UninstallEntry {
    pub(super) name: String,
    /// The command that removes it without asking, as Windows runs it.
    pub(super) quiet_command: Option<String>,
    /// Whether Windows Installer installed it, so `msiexec /x` removes it.
    pub(super) msi: bool,
}

/// The DLL overrides set in the prefix's registry, by name as Wine stores them.
pub(super) fn dll_overrides(prefix_path: &str) -> BTreeSet<String> {
    let Ok(file) = fs::File::open(Path::new(prefix_path).join("user.reg")) else {
        return BTreeSet::new();
    };
    let mut reader = BufReader::new(file);
    let mut line = String::new();
    let mut in_section = false;
    let mut names = BTreeSet::new();
    while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.starts_with('[') {
            in_section = trimmed.starts_with("[Software\\\\Wine\\\\DllOverrides]");
        } else if in_section
            && let Some((name, _)) = trimmed
                .strip_prefix('"')
                .and_then(|rest| rest.split_once("\"="))
        {
            names.insert(name.to_string());
        }
        line.clear();
    }
    names
}

pub(super) async fn remove_dll_overrides(
    prefix_path: &str,
    proton_path: &str,
    cache_dir: &str,
    dlls: &[String],
    cancel: Arc<AtomicBool>,
) -> Result<(), DepError> {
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
) -> Result<(), DepError> {
    if dlls.is_empty() {
        return Ok(());
    }
    tokio::fs::create_dir_all(cache_dir)
        .await
        .map_err(DepError::CacheDirCreate)?;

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
        .map_err(DepError::DllOverrideWrite)?;

    let mut cmd = AsyncCommand::new(get_umu_run_path());
    configure_umu_command_async(&mut cmd, prefix_path, proton_path);
    cmd.args(["regedit.exe", "/S"]);
    cmd.arg(reg_path.as_os_str());

    let what = if value.is_some() { "apply" } else { "remove" };
    let result = run_umu_command(cmd, "regedit /S".to_string(), cancel).await;
    let _ = tokio::fs::remove_file(&reg_path).await;
    let output = result.map_err(|e| DepError::DllOverrideApply {
        action: what,
        detail: e.to_string(),
    })?;
    if !output.status.success() {
        return Err(DepError::DllOverrideApply {
            action: what,
            detail: format!("regedit exited with status {}", output.status),
        });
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
) -> Result<(), DepError> {
    let registered = |prefix: String| async move {
        tokio::task::spawn_blocking(move || uninstall_entries(&prefix))
            .await
            .map_err(DepError::Task)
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
        Err(DepError::UninstallerFailed(left.join(", ")))
    }
}

/// The programs registered for removal in the prefix, by their key under
/// `HKEY_LOCAL_MACHINE`, from `system.reg`, which Wine writes once a prefix's
/// wineserver has exited.
pub(super) fn uninstall_entries(prefix_path: &str) -> BTreeMap<String, UninstallEntry> {
    const ESCAPED_PREFIXES: [&[u8]; 2] = [
        b"[Software\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\",
        b"[Software\\\\Wow6432Node\\\\Microsoft\\\\Windows\\\\CurrentVersion\\\\Uninstall\\\\",
    ];
    const SUFFIX: &str = "\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\";
    let Ok(file) = fs::File::open(Path::new(prefix_path).join("system.reg")) else {
        return BTreeMap::new();
    };
    let mut reader = BufReader::with_capacity(64 * 1024, file);
    let mut raw = Vec::new();
    let mut entries = BTreeMap::new();
    let mut current: Option<(String, UninstallEntry)> = None;
    while reader.read_until(b'\n', &mut raw).is_ok_and(|n| n > 0) {
        let mut slice = raw.as_slice();
        if let Some(stripped) = slice.strip_suffix(b"\n") {
            slice = stripped;
        }
        if let Some(stripped) = slice.strip_suffix(b"\r") {
            slice = stripped;
        }
        if slice.first() == Some(&b'[') {
            entries.extend(current.take());
            if ESCAPED_PREFIXES.iter().any(|p| slice.starts_with(p)) {
                let line = String::from_utf8_lossy(slice);
                if let Some((key, _)) = line[1..].split_once(']') {
                    let key = unescape_reg(key);
                    if let Some((view, name)) = key.split_once(SUFFIX)
                        && (view == "Software" || view == "Software\\Wow6432Node")
                        && !name.contains('\\')
                    {
                        let entry = UninstallEntry {
                            name: name.to_string(),
                            quiet_command: None,
                            msi: false,
                        };
                        current = Some((key, entry));
                    }
                }
            }
        } else if let Some((_, entry)) = current.as_mut() {
            if slice.starts_with(b"\"DisplayName\"=") {
                let line = String::from_utf8_lossy(slice);
                if let Some(value) = line.strip_prefix("\"DisplayName\"=") {
                    entry.name = reg_string(value);
                }
            } else if slice.starts_with(b"\"QuietUninstallString\"=") {
                let line = String::from_utf8_lossy(slice);
                if let Some(value) = line.strip_prefix("\"QuietUninstallString\"=") {
                    entry.quiet_command = Some(reg_string(value));
                }
            } else if slice == b"\"WindowsInstaller\"=dword:00000001" {
                entry.msi = true;
            }
        }
        raw.clear();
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
) -> Result<(), DepError> {
    for dll in dlls {
        let mut cmd = AsyncCommand::new(get_umu_run_path());
        configure_umu_command_async(&mut cmd, prefix_path, proton_path);
        cmd.args(["regsvr32.exe", "/u", "/s", dll]);

        let output = run_umu_command(cmd, format!("regsvr32 /u {}", dll), cancel.clone())
            .await
            .map_err(|e| DepError::UnregisterDllFailed {
                dll: dll.clone(),
                detail: e.to_string(),
            })?;
        if !output.status.success() {
            return Err(DepError::UnregisterDllFailed {
                dll: dll.clone(),
                detail: format!("regsvr32 exited with status {}", output.status),
            });
        }
    }

    Ok(())
}
