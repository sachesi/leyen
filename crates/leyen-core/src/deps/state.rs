//! Per-prefix dependency state — the **write** side (daemon-only).
//!
//! Types and read accessors live in `leyen-model`; this module owns the flocked
//! upsert/remove and atomic persistence.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use leyen_model::deps::{
    DEP_STATE_VERSION, InstalledDependency, PrefixDependencyState, get_prefix_deps_dir,
    get_prefix_deps_state_path, merge_unique_strings, read_prefix_dep_state_checked,
};
use leyen_model::paths::FlockGuard;

fn prefix_deps_lock_path(prefix_path: &str) -> PathBuf {
    get_prefix_deps_dir(prefix_path).join(".state.lock")
}

pub fn save_prefix_dep_state(
    prefix_path: &str,
    state: &PrefixDependencyState,
) -> Result<(), String> {
    let path = get_prefix_deps_state_path(prefix_path);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("Failed to create dependency state directory: {err}"))?;
    }
    let state = &PrefixDependencyState {
        version: DEP_STATE_VERSION,
        ..state.clone()
    };
    let content = toml::to_string_pretty(state)
        .map_err(|err| format!("Failed to serialize dependency state: {err}"))?;

    // Shared helper: temp file + fsync + rename + parent-dir fsync, so the
    // rename itself is durable against a crash.
    leyen_model::paths::atomic_write(&path, &content).map_err(|err| {
        format!(
            "Failed to write dependency state '{}': {err}",
            path.display()
        )
    })
}

pub fn upsert_installed_dep(
    prefix_path: &str,
    dep_id: &str,
    dependencies: &[&str],
    delta: &InstalledDependency,
) -> Result<(), String> {
    let _guard = FlockGuard::lock(&prefix_deps_lock_path(prefix_path), Duration::from_secs(5))
        .map_err(|err| format!("Failed to acquire dependency state lock: {err}"))?;
    let mut state = read_prefix_dep_state_checked(prefix_path)?;
    let entry = state.installed.entry(dep_id.to_string()).or_default();

    entry.installed_at_epoch_seconds = current_epoch_seconds();
    entry.dependencies = unique_sorted_strings(
        dependencies
            .iter()
            .map(|dependency| dependency.to_string())
            .collect(),
    );
    entry.created_files = merge_unique_strings(&entry.created_files, &delta.created_files);
    entry.touched_existing_files |= delta.touched_existing_files;
    entry.dll_overrides = merge_unique_strings(&entry.dll_overrides, &delta.dll_overrides);
    entry.registered_dlls = merge_unique_strings(&entry.registered_dlls, &delta.registered_dlls);
    entry.winetricks_verbs = merge_unique_strings(&entry.winetricks_verbs, &delta.winetricks_verbs);
    entry.uninstall_entries =
        merge_unique_strings(&entry.uninstall_entries, &delta.uninstall_entries);

    save_prefix_dep_state(prefix_path, &state)
}

pub fn remove_installed_dep(
    prefix_path: &str,
    dep_id: &str,
) -> Result<Option<InstalledDependency>, String> {
    let _guard = FlockGuard::lock(&prefix_deps_lock_path(prefix_path), Duration::from_secs(5))
        .map_err(|err| format!("Failed to acquire dependency state lock: {err}"))?;
    let mut state = read_prefix_dep_state_checked(prefix_path)?;
    let removed = state.installed.remove(dep_id);
    save_prefix_dep_state(prefix_path, &state)?;
    Ok(removed)
}

fn current_epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn unique_sorted_strings(values: Vec<String>) -> Vec<String> {
    values
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

#[cfg(test)]
mod tests;
