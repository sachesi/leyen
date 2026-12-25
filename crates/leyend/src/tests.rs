use super::*;
use leyen_model::models::{Game, GameGroup, LibraryItem};

#[test]
fn manager_on_tokio_enters_runtime_from_non_tokio_thread() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(1)
        .enable_all()
        .build()
        .expect("tokio runtime");
    let (_, recovered) = tokio::sync::watch::channel(true);
    let manager = Manager {
        rt: rt.handle().clone(),
        conn: Arc::new(OnceLock::new()),
        dep_jobs: Arc::new(Mutex::new(HashMap::new())),
        last_activity: Arc::new(Mutex::new(Instant::now())),
        library_version: Arc::new(AtomicU64::new(1)),
        save_lock: Arc::new(tokio::sync::Mutex::new(())),
        library_ids: Arc::new(tokio::sync::RwLock::new(None)),
        recovered,
    };

    let answer = std::thread::spawn(move || {
        zbus::block_on(
            manager.on_tokio(async { tokio::task::spawn_blocking(|| 42u32).await.expect("join") }),
        )
    })
    .join()
    .expect("thread finished without missing-reactor panic");
    assert_eq!(answer, 42);
}

#[test]
fn validate_library_payload_size_accepts_up_to_cap_and_rejects_oversize() {
    assert!(validate_library_payload_size(0).is_ok());
    assert!(validate_library_payload_size(MAX_LIBRARY_PAYLOAD_BYTES).is_ok());
    assert!(validate_library_payload_size(MAX_LIBRARY_PAYLOAD_BYTES + 1).is_err());
}

#[test]
fn library_id_map_flattens_standalone_and_grouped_games() {
    let items = vec![
        LibraryItem::Game(Game {
            id: "u1".to_string(),
            leyen_id: "ly-1111".to_string(),
            ..Game::default()
        }),
        LibraryItem::Group(GameGroup {
            id: "g1".to_string(),
            games: vec![Game {
                id: "u2".to_string(),
                leyen_id: "ly-2222".to_string(),
                ..Game::default()
            }],
            ..GameGroup::default()
        }),
    ];
    let map = library_id_map(&items);
    assert_eq!(map.get("u1").map(String::as_str), Some("ly-1111"));
    assert_eq!(map.get("u2").map(String::as_str), Some("ly-2222"));
    assert_eq!(map.len(), 2);
}

#[tokio::test]
async fn map_snapshots_uses_cached_ids_and_skips_io_when_empty() {
    let cache: LibraryIdCache = Arc::new(tokio::sync::RwLock::new(Some(HashMap::from([(
        "u1".to_string(),
        "ly-9999".to_string(),
    )]))));
    assert!(map_snapshots(Vec::new(), &cache).await.is_empty());

    let mapped = map_snapshots(
        vec![leyen_core::launch::RunningGameSnapshot {
            game_id: "u1".to_string(),
            pid: 42,
            started_at_epoch_seconds: 100,
            elapsed_seconds: 0,
            tracked_pid_count: 3,
        }],
        &cache,
    )
    .await;
    assert_eq!(mapped.len(), 1);
    assert_eq!(mapped[0].leyen_id, "ly-9999");
    assert_eq!(mapped[0].pid, 42);
}
