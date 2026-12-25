//! Library + settings **writer** (daemon-owned) and the in-memory library cache.
//!
//! The daemon is the only process that persists `games.toml`. Pure parse/find/
//! mutate helpers live in `leyen-model::library`; this module adds the flocked,
//! atomic, cache-coherent write path and the daemon-authoritative field merge
//! used by the D-Bus `SaveLibrary`.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::Path;
use std::sync::{OnceLock, RwLock};
use std::time::Duration;

use leyen_model::library::{LibraryError, find_game_mut, flatten_games, iter_games};
use leyen_model::models::{GAMES_CONFIG_VERSION, GamesConfig, LibraryItem};
use leyen_model::paths::{FlockGuard, get_config_path};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error(transparent)]
    Library(#[from] LibraryError),
    #[error("Task failed: {0}")]
    Task(#[from] tokio::task::JoinError),
}

/// Refuses a games config written by a newer, not-yet-understood schema
/// version rather than silently accepting it (and later overwriting it with a
/// stripped-down current-version copy).
fn check_games_config_version(version: u32, path: &Path) -> Result<(), LibraryError> {
    if version > GAMES_CONFIG_VERSION {
        return Err(LibraryError::UnsupportedVersion {
            path: path.to_path_buf(),
            found: version,
            supported: GAMES_CONFIG_VERSION,
        });
    }
    Ok(())
}

fn config_lock_path() -> std::path::PathBuf {
    leyen_model::paths::get_config_dir().join(".games.lock")
}

/// Runs `f` on the library under the lock and writes it back when `f` reports a
/// change (`true` beside its result).
fn with_library_exclusive<F, T>(f: F) -> Option<T>
where
    F: FnOnce(&mut Vec<LibraryItem>) -> (T, bool),
{
    let _guard = match FlockGuard::lock(&config_lock_path(), Duration::from_secs(5)) {
        Ok(g) => g,
        Err(e) => {
            log::error!("Failed to acquire games config lock: {}", e);
            return None;
        }
    };

    let path = get_config_path();
    // Distinguish "file absent" (safe to default) from "present but unreadable /
    // unparseable" (must NOT overwrite — would erase the entire library).
    let mut items = match fs::read_to_string(&path) {
        Ok(data) => match toml::from_str::<GamesConfig>(&data) {
            Ok(config) => {
                if let Err(e) = check_games_config_version(config.version, &path) {
                    log::error!("Refusing to mutate games config: {e}");
                    return None;
                }
                config.items
            }
            Err(e) => {
                log::error!(
                    "Refusing to mutate games config: parse failed for '{}': {}",
                    path.display(),
                    e
                );
                return None;
            }
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
        Err(e) => {
            log::error!(
                "Refusing to mutate games config: read failed for '{}': {}",
                path.display(),
                e
            );
            return None;
        }
    };

    let (result, changed) = f(&mut items);
    if !changed {
        update_library_cache(&items);
        return Some(result);
    }

    let data = match toml::to_string_pretty(&GamesConfig {
        version: GAMES_CONFIG_VERSION,
        items: items.clone(),
    }) {
        Ok(data) => data,
        Err(e) => {
            log::error!("Failed to serialize games config: {e}");
            return None;
        }
    };
    if let Err(e) = leyen_model::paths::atomic_write(&path, &data) {
        log::error!("Failed to persist games config: {e}");
        return None;
    }

    // Keep the in-memory cache in lock-step with the on-disk library so the next
    // `load_library` sees this change without a disk read. Only after a
    // successful persist — a failed write must not leave cache and disk diverged.
    update_library_cache(&items);
    Some(result)
}

/// In-memory mirror of the library, kept in sync by every in-process write.
static LIBRARY_CACHE: OnceLock<RwLock<Option<Vec<LibraryItem>>>> = OnceLock::new();

fn library_cache() -> &'static RwLock<Option<Vec<LibraryItem>>> {
    LIBRARY_CACHE.get_or_init(|| RwLock::new(None))
}

fn update_library_cache(items: &[LibraryItem]) {
    if let Ok(mut cache) = library_cache().write() {
        *cache = Some(items.to_vec());
    }
}

pub async fn load_library() -> Result<Vec<LibraryItem>, ConfigError> {
    if let Some(items) = library_cache().read().ok().and_then(|guard| guard.clone()) {
        return Ok(items);
    }
    let items = tokio::task::spawn_blocking(leyen_model::library::read_library_from_disk).await??;
    update_library_cache(&items);
    Ok(items)
}

pub async fn save_library(items: Vec<LibraryItem>) {
    tokio::task::spawn_blocking(move || {
        with_library_exclusive(|lib| {
            *lib = items;
            ((), true)
        });
    })
    .await
    .ok();
}

/// Persists a client-submitted library while preserving daemon-authoritative
/// per-game fields (playtime + last-run), matched by `game.id`. This is the
/// `SaveLibrary` path: a client builds the new library from a possibly-stale
/// read, but the daemon's playtime accounting must never be clobbered.
/// Returns whether the library was actually persisted.
pub async fn save_library_merged(incoming: Vec<LibraryItem>) -> bool {
    tokio::task::spawn_blocking(move || {
        with_library_exclusive(|current| {
            *current = merge_authoritative_fields(incoming, current);
            ((), true)
        })
        .is_some()
    })
    .await
    .unwrap_or(false)
}

/// Overlays the daemon-authoritative per-game fields (playtime + last-run) from
/// `current` (the freshly-read on-disk library) onto a client-submitted
/// `incoming` library, matched by `game.id`. New games keep client values;
/// deleted games are dropped. This is what makes `SaveLibrary` race-free against
/// the daemon's own playtime accounting.
fn merge_authoritative_fields(
    mut incoming: Vec<LibraryItem>,
    current: &[LibraryItem],
) -> Vec<LibraryItem> {
    let authoritative: HashMap<&str, (u64, u64, u64, &str)> = iter_games(current)
        .map(|g| {
            (
                g.id.as_str(),
                (
                    g.playtime_seconds,
                    g.last_played_epoch_seconds,
                    g.last_run_duration_seconds,
                    g.last_run_status.as_str(),
                ),
            )
        })
        .collect();

    for item in &mut incoming {
        match item {
            LibraryItem::Game(game) => apply_authoritative(game, &authoritative),
            LibraryItem::Group(group) => {
                for game in &mut group.games {
                    apply_authoritative(game, &authoritative);
                }
            }
        }
    }
    incoming
}

fn apply_authoritative(
    game: &mut leyen_model::models::Game,
    authoritative: &HashMap<&str, (u64, u64, u64, &str)>,
) {
    if let Some(&(playtime, last_played, last_run_duration, last_run_status)) =
        authoritative.get(game.id.as_str())
    {
        game.playtime_seconds = playtime;
        game.last_played_epoch_seconds = last_played;
        game.last_run_duration_seconds = last_run_duration;
        game.last_run_status.clear();
        game.last_run_status.push_str(last_run_status);
    }
}

pub async fn load_games() -> Vec<leyen_model::models::Game> {
    flatten_games(&load_library().await.unwrap_or_default())
}

/// Read-only settings load (delegates to `leyen-model`, no write-back). Settings
/// are client-owned; the daemon must never persist them (would race the client).
pub async fn load_settings() -> leyen_model::models::GlobalSettings {
    tokio::task::spawn_blocking(leyen_model::settings::load_settings)
        .await
        .unwrap_or_default()
}

pub async fn add_game_playtime(game_id: &str, seconds: u64) -> Option<u64> {
    let game_id = game_id.to_string();
    tokio::task::spawn_blocking(move || {
        with_library_exclusive(|items| {
            let total = find_game_mut(items, &game_id).map(|game| {
                game.playtime_seconds += seconds;
                game.playtime_seconds
            });
            (total, total.is_some())
        })
    })
    .await
    .ok()
    .and_then(|v| v.flatten())
}

pub async fn record_game_launch_start(game_id: &str, epoch_seconds: u64) -> bool {
    let game_id = game_id.to_string();
    tokio::task::spawn_blocking(move || {
        with_library_exclusive(|items| {
            let found = find_game_mut(items, &game_id)
                .map(|game| game.last_played_epoch_seconds = epoch_seconds)
                .is_some();
            ((), found)
        })
        .is_some()
    })
    .await
    .unwrap_or(false)
}

pub async fn record_game_launch_result(game_id: &str, duration_seconds: u64, status: &str) -> bool {
    let game_id = game_id.to_string();
    let status = status.to_string();
    tokio::task::spawn_blocking(move || {
        with_library_exclusive(|items| {
            let found = find_game_mut(items, &game_id)
                .map(|game| {
                    game.last_run_duration_seconds = duration_seconds;
                    game.last_run_status = status;
                })
                .is_some();
            ((), found)
        })
        .is_some()
    })
    .await
    .unwrap_or(false)
}

#[cfg(test)]
mod tests;
