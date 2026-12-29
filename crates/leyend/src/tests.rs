use super::*;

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
