use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use super::{
    BridgeChannels, CMD_CHANNEL_CAP, DaemonCommand, DaemonEvent, EVT_CHANNEL_CAP,
    MAX_CONCURRENT_COMMANDS, bridge_channels, call_with_tx, dispatch_commands,
};

#[test]
fn bridge_channels_are_bounded_and_backpressure_callers() {
    let BridgeChannels {
        cmd_tx,
        cmd_rx,
        evt_tx,
        evt_rx,
    } = bridge_channels();
    assert_eq!(cmd_tx.capacity(), Some(CMD_CHANNEL_CAP));
    assert_eq!(evt_tx.capacity(), Some(EVT_CHANNEL_CAP));
    const { assert!(MAX_CONCURRENT_COMMANDS > 0) };

    for _ in 0..CMD_CHANNEL_CAP {
        let (reply_tx, _reply_rx) = async_channel::bounded(1);
        cmd_tx
            .try_send(DaemonCommand::ClearLogs(reply_tx))
            .expect("command fits within bounded capacity");
    }
    let (extra_reply, _) = async_channel::bounded(1);
    assert!(matches!(
        cmd_tx.try_send(DaemonCommand::ClearLogs(extra_reply)),
        Err(async_channel::TrySendError::Full(_))
    ));

    for _ in 0..EVT_CHANNEL_CAP {
        evt_tx
            .try_send(DaemonEvent::LogsAppended)
            .expect("event fits within bounded capacity");
    }
    assert!(matches!(
        evt_tx.try_send(DaemonEvent::LogsAppended),
        Err(async_channel::TrySendError::Full(_))
    ));

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread tokio runtime");
    rt.block_on(async {
        let timed_out = tokio::time::timeout(
            Duration::from_millis(25),
            call_with_tx(&cmd_tx, DaemonCommand::ClearLogs),
        )
        .await;
        assert!(
            timed_out.is_err(),
            "call_with_tx must suspend instead of growing a full command queue"
        );

        let _ = cmd_rx.try_recv().expect("free one command slot");
        let responder = tokio::spawn(async move {
            while let Ok(cmd) = cmd_rx.recv().await {
                if let DaemonCommand::ClearLogs(reply) = cmd {
                    let _ = reply.send(Ok(())).await;
                }
            }
        });
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            call_with_tx(&cmd_tx, DaemonCommand::ClearLogs),
        )
        .await
        .expect("call completes once queue drains");
        assert!(matches!(result, Some(Ok(()))));
        drop(cmd_tx);
        responder.await.expect("responder exits");
    });

    drop(evt_rx);
}

#[test]
fn dispatch_commands_caps_concurrency_and_recovers_after_panic() {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("current-thread tokio runtime");
    rt.block_on(async {
        const LIMIT: usize = 3;
        const TOTAL: usize = 10;

        let (tx, rx) = async_channel::bounded::<tokio::sync::oneshot::Receiver<()>>(TOTAL);
        let (started_tx, mut started_rx) = tokio::sync::mpsc::unbounded_channel::<()>();
        let in_flight = Arc::new(AtomicUsize::new(0));
        let peak = Arc::new(AtomicUsize::new(0));
        let completed = Arc::new(AtomicUsize::new(0));

        let dispatcher = {
            let in_flight = Arc::clone(&in_flight);
            let peak = Arc::clone(&peak);
            let completed = Arc::clone(&completed);
            tokio::spawn(dispatch_commands(rx, LIMIT, move |gate| {
                let in_flight = Arc::clone(&in_flight);
                let peak = Arc::clone(&peak);
                let completed = Arc::clone(&completed);
                let started_tx = started_tx.clone();
                async move {
                    let active = in_flight.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(active, Ordering::SeqCst);
                    let _ = started_tx.send(());
                    let _ = gate.await;
                    in_flight.fetch_sub(1, Ordering::SeqCst);
                    completed.fetch_add(1, Ordering::SeqCst);
                }
            }))
        };

        let mut releases = Vec::with_capacity(TOTAL);
        for _ in 0..TOTAL {
            let (release_tx, release_rx) = tokio::sync::oneshot::channel();
            tx.send(release_rx).await.expect("enqueue gate");
            releases.push(release_tx);
        }
        drop(tx);

        for _ in 0..LIMIT {
            tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
                .await
                .expect("initial slot starts")
                .expect("started sender open");
        }
        for _ in 0..16 {
            tokio::task::yield_now().await;
        }
        assert!(
            started_rx.try_recv().is_err(),
            "dispatcher must not spawn more than {LIMIT} concurrent command tasks"
        );
        assert_eq!(in_flight.load(Ordering::SeqCst), LIMIT);
        assert_eq!(peak.load(Ordering::SeqCst), LIMIT);

        for release in releases {
            let _ = release.send(());
        }
        for _ in LIMIT..TOTAL {
            tokio::time::timeout(Duration::from_secs(1), started_rx.recv())
                .await
                .expect("remaining command starts")
                .expect("started sender open");
        }
        dispatcher
            .await
            .expect("dispatcher exits after channel closes");

        while completed.load(Ordering::SeqCst) < TOTAL {
            tokio::task::yield_now().await;
        }
        assert_eq!(peak.load(Ordering::SeqCst), LIMIT);
        assert_eq!(in_flight.load(Ordering::SeqCst), 0);

        // Verify a panicking task releases its semaphore permit so later tasks still run.
        let (ptx, prx) = async_channel::bounded::<bool>(2);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel::<()>();
        let done_slot = Arc::new(std::sync::Mutex::new(Some(done_tx)));
        let panic_dispatcher = {
            let done_slot = Arc::clone(&done_slot);
            tokio::spawn(dispatch_commands(prx, 1, move |should_panic| {
                let done_slot = Arc::clone(&done_slot);
                async move {
                    if should_panic {
                        panic!("simulated command handler panic");
                    }
                    if let Some(tx) = done_slot.lock().expect("lock").take() {
                        let _ = tx.send(());
                    }
                }
            }))
        };
        ptx.send(true).await.expect("send panicking command");
        ptx.send(false).await.expect("send follow-up command");
        drop(ptx);

        tokio::time::timeout(Duration::from_secs(1), done_rx)
            .await
            .expect("follow-up command runs after panic releases permit")
            .expect("done channel receives");
        panic_dispatcher.await.expect("panic dispatcher exits");
    });
}
