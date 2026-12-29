use super::{
    DROPPED_LOG_LINES, LOG_ERRORS, LOG_OPERATIONS, LOG_WARNINGS, LeyenLogger, LogEntry, batch_skip,
    recv_next_entry, send_log_line,
};
use crossbeam_channel::bounded;
use log::{Level, Log, MetadataBuilder};
use std::sync::atomic::Ordering;

fn entry(line: &str) -> LogEntry {
    LogEntry {
        timestamp: String::new(),
        line: line.to_string(),
        game_id: None,
    }
}

#[test]
fn send_log_line_drops_when_full_then_marks_on_recovery() {
    // Writer stalled/absent: nothing drains the channel.
    let (tx, rx) = bounded::<LogEntry>(2);
    DROPPED_LOG_LINES.store(0, Ordering::Relaxed);

    send_log_line(&tx, entry("a"));
    send_log_line(&tx, entry("b"));
    assert_eq!(DROPPED_LOG_LINES.load(Ordering::Relaxed), 0);

    // Channel full: these must not block and must be dropped + counted.
    send_log_line(&tx, entry("c"));
    send_log_line(&tx, entry("d"));
    assert_eq!(DROPPED_LOG_LINES.load(Ordering::Relaxed), 2);

    // Writer catches up, freeing room for the next send and its marker.
    rx.recv().unwrap();
    rx.recv().unwrap();
    send_log_line(&tx, entry("e"));
    assert_eq!(DROPPED_LOG_LINES.load(Ordering::Relaxed), 0);

    assert_eq!(rx.recv().unwrap().line, "e");
    let marker = rx.recv().unwrap();
    assert!(marker.line.contains("2 log lines dropped"));
    assert!(rx.try_recv().is_err());
}

#[test]
fn batch_skip_offset_math() {
    // total=100, 1000-cap not hit so len=100, ring covers offsets [0,100).
    assert_eq!(batch_skip(100, 100, 0), 0); // from the start → skip none
    assert_eq!(batch_skip(100, 100, 60), 60); // caught up to 60 → skip 60
    assert_eq!(batch_skip(100, 100, 100), 100); // already current → empty batch
    assert_eq!(batch_skip(100, 100, 200), 100); // ahead (shouldn't happen) → empty

    // Ring rotated: 5000 produced, only last 1000 retained → ring_start=4000.
    assert_eq!(batch_skip(5000, 1000, 4000), 0); // oldest retained
    assert_eq!(batch_skip(5000, 1000, 4500), 500);
    assert_eq!(batch_skip(5000, 1000, 100), 0); // far behind → resync from oldest
    assert_eq!(batch_skip(5000, 1000, 5000), 1000); // current → empty
}

#[test]
fn recv_next_entry_flushes_pending_lines_then_parks_until_next_entry() {
    let (tx, rx) = bounded::<LogEntry>(2);
    let mut file = None;
    let mut pending = 3;

    let sender = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(150));
        tx.send(entry("after-quiescence")).unwrap();
    });

    let got = recv_next_entry(&rx, &mut file, &mut pending).unwrap();
    assert_eq!(got.line, "after-quiescence");
    assert_eq!(pending, 0);
    sender.join().unwrap();

    assert!(recv_next_entry(&rx, &mut file, &mut pending).is_none());
}

#[test]
fn logger_filters_foreign_crate_targets() {
    LOG_ERRORS.store(true, Ordering::Relaxed);
    LOG_WARNINGS.store(true, Ordering::Relaxed);
    LOG_OPERATIONS.store(true, Ordering::Relaxed);

    let meta = |target, level| MetadataBuilder::new().target(target).level(level).build();
    assert!(LeyenLogger.enabled(&meta("game:abc", Level::Info)));
    assert!(LeyenLogger.enabled(&meta("leyend::relays", Level::Info)));
    assert!(LeyenLogger.enabled(&meta("leyen_core::launch", Level::Debug)));
    assert!(!LeyenLogger.enabled(&meta("zbus::connection::socket", Level::Trace)));
    assert!(!LeyenLogger.enabled(&meta("zbus::connection", Level::Error)));
    assert!(!LeyenLogger.enabled(&meta("tokio::runtime", Level::Warn)));
}
