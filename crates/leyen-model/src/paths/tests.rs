use std::io;
use std::time::{Duration, Instant};

use super::FlockGuard;

#[test]
fn flock_guard_times_out_promptly_under_contention() {
    let dir = tempfile::tempdir().unwrap();
    let lock_path = dir.path().join(".test.lock");
    let _held = FlockGuard::lock(&lock_path, Duration::from_millis(200)).unwrap();

    let start = Instant::now();
    let err = FlockGuard::lock(&lock_path, Duration::from_millis(35))
        .err()
        .expect("contended lock must time out");
    let elapsed = start.elapsed();

    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    assert!(
        elapsed >= Duration::from_millis(30) && elapsed < Duration::from_millis(250),
        "timed out in unexpected duration: {elapsed:?}"
    );
}

#[test]
fn flock_guard_backs_off_and_acquires_when_holder_releases() {
    let dir = tempfile::tempdir().unwrap();
    let lock_path = dir.path().join(".test.lock");
    let held = FlockGuard::lock(&lock_path, Duration::from_millis(200)).unwrap();

    let releaser = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        drop(held);
    });

    let start = Instant::now();
    let acquired = FlockGuard::lock(&lock_path, Duration::from_secs(1));
    let elapsed = start.elapsed();
    releaser.join().unwrap();

    assert!(acquired.is_ok(), "lock must succeed once holder drops");
    assert!(
        elapsed < Duration::from_millis(400),
        "backoff took too long after holder released: {elapsed:?}"
    );
}

#[test]
fn flock_guard_blocks_second_holder_until_dropped() {
    let dir = tempfile::tempdir().expect("temp dir");
    let lock_path = dir.path().join(".test.lock");
    let first = FlockGuard::lock(&lock_path, Duration::from_millis(100)).expect("first lock");
    let err = FlockGuard::lock(&lock_path, Duration::from_millis(30))
        .err()
        .expect("second lock must time out while first is held");
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    drop(first);
    FlockGuard::lock(&lock_path, Duration::from_millis(100)).expect("lock must succeed after drop");
}
