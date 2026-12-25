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

#[tokio::test]
async fn idle_exit_parks_while_busy_and_fires_once_at_deadline() {
    use std::sync::atomic::{AtomicBool, AtomicUsize};

    let notify = Arc::new(tokio::sync::Notify::new());
    let shutdown = Arc::new(tokio::sync::Notify::new());
    let busy = Arc::new(AtomicBool::new(true));
    let checks = Arc::new(AtomicUsize::new(0));
    let last_activity = Arc::new(Mutex::new(Instant::now()));

    let handle = {
        let notify = notify.clone();
        let shutdown = shutdown.clone();
        let busy = busy.clone();
        let checks = checks.clone();
        let last_activity = last_activity.clone();
        tokio::spawn(async move {
            relays::run_idle_exit_loop(
                Duration::from_millis(80),
                &notify,
                &shutdown,
                || {
                    checks.fetch_add(1, Ordering::SeqCst);
                    busy.load(Ordering::SeqCst)
                },
                || {
                    last_activity
                        .lock()
                        .map(|t| t.elapsed())
                        .unwrap_or_default()
                },
            )
            .await;
        })
    };

    tokio::time::sleep(Duration::from_millis(160)).await;
    assert_eq!(
        checks.load(Ordering::SeqCst),
        1,
        "idle-exit must park while busy with zero periodic wakeups"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(20), shutdown.notified())
            .await
            .is_err()
    );

    if let Ok(mut ts) = last_activity.lock() {
        *ts = Instant::now();
    }
    busy.store(false, Ordering::SeqCst);
    notify.notify_one();

    tokio::time::timeout(Duration::from_secs(1), shutdown.notified())
        .await
        .expect("idle-exit must fire shutdown once idle timeout elapses");
    let _ = handle.await;
    assert!(
        checks.load(Ordering::SeqCst) <= 3,
        "expected no periodic polling before deadline, got {} checks",
        checks.load(Ordering::SeqCst)
    );
}

#[tokio::test]
async fn sessions_relay_coalesces_burst_to_latest_and_notifies_idle() {
    let cache: LibraryIdCache = Arc::new(tokio::sync::RwLock::new(Some(HashMap::from([(
        "g1".to_string(),
        "ly-0001".to_string(),
    )]))));
    let idle = Arc::new(tokio::sync::Notify::new());
    let (tx, rx) = tokio::sync::watch::channel(Vec::new());
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(8);

    // Burst 50 snapshots before the relay polls: watch keeps only the latest.
    for pid in 1..=50_u32 {
        tx.send(vec![leyen_core::launch::RunningGameSnapshot {
            game_id: "g1".to_string(),
            pid,
            started_at_epoch_seconds: 100,
            elapsed_seconds: u64::from(pid),
            tracked_pid_count: 1,
        }])
        .unwrap();
    }

    let handle = {
        let idle = idle.clone();
        tokio::spawn(async move {
            relays::run_sessions_relay(rx, cache, &idle, |mapped| {
                let out_tx = out_tx.clone();
                async move {
                    let _ = out_tx.send(mapped).await;
                }
            })
            .await;
        })
    };

    let first = tokio::time::timeout(Duration::from_secs(1), out_rx.recv())
        .await
        .expect("timed out waiting for coalesced session snapshot")
        .expect("relay closed early");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].pid, 50);

    // Sending an identical snapshot is deduplicated.
    tx.send(vec![leyen_core::launch::RunningGameSnapshot {
        game_id: "g1".to_string(),
        pid: 50,
        started_at_epoch_seconds: 100,
        elapsed_seconds: 50,
        tracked_pid_count: 1,
    }])
    .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(40), out_rx.recv())
            .await
            .is_err()
    );

    // Clearing sessions emits empty and wakes idle_notify.
    let idle_wait = idle.notified();
    tokio::pin!(idle_wait);
    idle_wait.as_mut().enable();
    tx.send(Vec::new()).unwrap();
    let cleared = tokio::time::timeout(Duration::from_secs(1), out_rx.recv())
        .await
        .expect("timed out waiting for cleared sessions")
        .expect("relay closed early");
    assert!(cleared.is_empty());
    tokio::time::timeout(Duration::from_secs(1), idle_wait)
        .await
        .expect("idle notify should fire when sessions become empty");

    drop(tx);
    handle.await.unwrap();
}

#[tokio::test]
async fn programs_relay_coalesces_burst_to_latest_and_notifies_idle() {
    let idle = Arc::new(tokio::sync::Notify::new());
    let (tx, rx) = tokio::sync::watch::channel(Vec::new());
    let (out_tx, mut out_rx) = tokio::sync::mpsc::channel(8);

    // Burst 50 program snapshots before the relay polls: watch keeps only the latest.
    for idx in 1..=50_u32 {
        tx.send(vec![leyen_core::launch::PrefixProgram {
            unit: format!("unit-{idx}"),
            prefix: "/tmp/prefix".to_string(),
            label: format!("tool-{idx}"),
        }])
        .unwrap();
    }

    let handle = {
        let idle = idle.clone();
        tokio::spawn(async move {
            relays::run_programs_relay(rx, &idle, |mapped| {
                let out_tx = out_tx.clone();
                async move {
                    let _ = out_tx.send(mapped).await;
                }
            })
            .await;
        })
    };

    let first = tokio::time::timeout(Duration::from_secs(1), out_rx.recv())
        .await
        .expect("timed out waiting for coalesced programs snapshot")
        .expect("relay closed early");
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].unit, "unit-50");

    let idle_wait = idle.notified();
    tokio::pin!(idle_wait);
    idle_wait.as_mut().enable();
    tx.send(Vec::new()).unwrap();
    let cleared = tokio::time::timeout(Duration::from_secs(1), out_rx.recv())
        .await
        .expect("timed out waiting for cleared programs")
        .expect("relay closed early");
    assert!(cleared.is_empty());
    tokio::time::timeout(Duration::from_secs(1), idle_wait)
        .await
        .expect("idle notify should fire when programs become empty");

    drop(tx);
    handle.await.unwrap();
}

#[tokio::test]
async fn dep_progress_relay_serializes_and_coalesces_bursts_in_order() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let (tx, rx) = tokio::sync::watch::channel(None);
    let callback = relays::dep_progress_callback(tx);
    let gate = Arc::new(tokio::sync::Notify::new());
    let started = Arc::new(tokio::sync::Notify::new());
    let in_flight = Arc::new(AtomicUsize::new(0));
    let max_in_flight = Arc::new(AtomicUsize::new(0));
    let emitted = Arc::new(Mutex::new(Vec::<relays::DepProgressUpdate>::new()));

    let handle = {
        let gate = gate.clone();
        let started = started.clone();
        let in_flight = in_flight.clone();
        let max_in_flight = max_in_flight.clone();
        let emitted = emitted.clone();
        tokio::spawn(async move {
            relays::run_dep_progress_relay(rx, move |update| {
                let gate = gate.clone();
                let started = started.clone();
                let in_flight = in_flight.clone();
                let max_in_flight = max_in_flight.clone();
                let emitted = emitted.clone();
                async move {
                    let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    max_in_flight.fetch_max(active, Ordering::SeqCst);
                    if update.msg == "step-1" {
                        started.notify_one();
                        gate.notified().await;
                    }
                    emitted.lock().unwrap().push(update);
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                }
            })
            .await;
        })
    };

    callback(1, 50, "step-1".to_string());
    tokio::time::timeout(Duration::from_secs(1), started.notified())
        .await
        .expect("first progress update should start emitting");

    // Burst 49 updates while step-1 is in flight: watch coalesces to step-50.
    for step in 2..=50_usize {
        callback(step, 50, format!("step-{step}"));
    }
    drop(callback);
    gate.notify_one();

    tokio::time::timeout(Duration::from_secs(1), handle)
        .await
        .expect("relay should finish after callback drops")
        .unwrap();

    assert_eq!(max_in_flight.load(Ordering::SeqCst), 1);
    let log = emitted.lock().unwrap();
    assert_eq!(log.len(), 2);
    assert_eq!(log[0].msg, "step-1");
    assert_eq!(log[1].msg, "step-50");
    assert!((log[1].fraction - 1.0).abs() < f64::EPSILON);
}

#[tokio::test]
async fn dep_job_lifecycle_drains_final_progress_before_finished() {
    #[derive(Debug, PartialEq)]
    enum Event {
        Progress(String),
        Finished(bool),
    }

    let (tx, rx) = tokio::sync::watch::channel(None);
    let callback = relays::dep_progress_callback(tx);
    let gate = Arc::new(tokio::sync::Notify::new());
    let first_started = Arc::new(tokio::sync::Notify::new());
    let job_done = Arc::new(tokio::sync::Notify::new());
    let events = Arc::new(Mutex::new(Vec::<Event>::new()));

    let lifecycle = {
        let gate = gate.clone();
        let first_started = first_started.clone();
        let job_done = job_done.clone();
        let events = events.clone();
        tokio::spawn(async move {
            let first_started_job = first_started.clone();
            let job = async move {
                callback(1, 3, "download".to_string());
                first_started_job.notified().await;
                callback(2, 3, "extract".to_string());
                callback(3, 3, "register".to_string());
                drop(callback);
                job_done.notify_one();
                true
            };
            let events_progress = events.clone();
            let events_finished = events.clone();
            relays::run_dep_job_lifecycle(
                rx,
                job,
                move |update| {
                    let gate = gate.clone();
                    let first_started = first_started.clone();
                    let events = events_progress.clone();
                    async move {
                        if update.msg == "download" {
                            first_started.notify_one();
                            gate.notified().await;
                        }
                        events.lock().unwrap().push(Event::Progress(update.msg));
                    }
                },
                move |ok| async move {
                    events_finished.lock().unwrap().push(Event::Finished(ok));
                },
            )
            .await;
        })
    };

    tokio::time::timeout(Duration::from_secs(1), job_done.notified())
        .await
        .expect("job should finish and drop progress sender while first emit is gated");
    gate.notify_one();
    tokio::time::timeout(Duration::from_secs(1), lifecycle)
        .await
        .expect("lifecycle should finish")
        .unwrap();

    let recorded = events.lock().unwrap();
    assert_eq!(
        *recorded,
        vec![
            Event::Progress("download".to_string()),
            Event::Progress("register".to_string()),
            Event::Finished(true),
        ]
    );
}
