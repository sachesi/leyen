use std::future::Future;
use std::sync::atomic::Ordering;

use futures_util::{Stream, StreamExt};
use leyen_ipc::LeyenProxy;
use leyen_model::tr;

use super::{DaemonEvent, LIBRARY_VERSION};

pub(super) fn spawn_signal_forwarders(
    proxy: &LeyenProxy<'static>,
    evt_tx: async_channel::Sender<DaemonEvent>,
) {
    forward_signal(
        proxy,
        &evt_tx,
        "SessionsChanged",
        |proxy| async move { proxy.receive_sessions_changed().await },
        |sig| {
            sig.args()
                .ok()
                .map(|a| DaemonEvent::SessionsChanged(a.sessions))
        },
    );
    forward_signal(
        proxy,
        &evt_tx,
        "LogsAppended",
        |proxy| async move { proxy.receive_logs_appended().await },
        |sig| sig.args().ok().map(|_| DaemonEvent::LogsAppended),
    );
    forward_signal(
        proxy,
        &evt_tx,
        "DepProgress",
        |proxy| async move { proxy.receive_dep_progress().await },
        |sig| {
            sig.args().ok().map(|a| DaemonEvent::DepProgress {
                job_id: a.job_id.to_string(),
                msg: a.msg.to_string(),
            })
        },
    );
    forward_signal(
        proxy,
        &evt_tx,
        "DepFinished",
        |proxy| async move { proxy.receive_dep_finished().await },
        |sig| {
            sig.args().ok().map(|a| DaemonEvent::DepFinished {
                job_id: a.job_id.to_string(),
                success: a.success,
                message: a.message.to_string(),
            })
        },
    );
    forward_signal(
        proxy,
        &evt_tx,
        "RuntimeStatus",
        |proxy| async move { proxy.receive_runtime_status().await },
        |sig| {
            sig.args().ok().map(|a| DaemonEvent::RuntimeStatus {
                umu_ready: a.umu_ready,
                winetricks_ready: a.winetricks_ready,
            })
        },
    );
    forward_signal(
        proxy,
        &evt_tx,
        "PrefixProgramsChanged",
        |proxy| async move { proxy.receive_prefix_programs_changed().await },
        |sig| {
            sig.args()
                .ok()
                .map(|a| DaemonEvent::PrefixProgramsChanged(a.programs))
        },
    );
    forward_signal(
        proxy,
        &evt_tx,
        "LibraryChanged",
        |proxy| async move { proxy.receive_library_changed().await },
        |sig| {
            if let Ok(args) = sig.args() {
                LIBRARY_VERSION.store(args.version, Ordering::SeqCst);
            }
            Some(DaemonEvent::LibraryChanged)
        },
    );
}

fn forward_signal<Fut, S, F>(
    proxy: &LeyenProxy<'static>,
    evt_tx: &async_channel::Sender<DaemonEvent>,
    signal: &'static str,
    subscribe: impl FnOnce(LeyenProxy<'static>) -> Fut + Send + 'static,
    mut map: F,
) where
    Fut: Future<Output = zbus::Result<S>> + Send + 'static,
    S: Stream + Unpin + Send + 'static,
    S::Item: Send,
    F: FnMut(S::Item) -> Option<DaemonEvent> + Send + 'static,
{
    let proxy = proxy.clone();
    let tx = evt_tx.clone();
    tokio::spawn(async move {
        let Some(mut stream) = subscribed(signal, subscribe(proxy).await, &tx).await else {
            return;
        };
        while let Some(sig) = stream.next().await {
            if let Some(event) = map(sig) {
                let _ = tx.send(event).await;
            }
        }
    });
}

/// Unwraps a signal subscription, reporting a failure instead of silently
/// leaving that signal dead for the rest of the process.
async fn subscribed<S>(
    signal: &str,
    result: zbus::Result<S>,
    tx: &async_channel::Sender<DaemonEvent>,
) -> Option<S> {
    match result {
        Ok(stream) => Some(stream),
        Err(e) => {
            log::warn!("zbus thread: failed to subscribe to {signal}: {e}");
            let _ = tx
                .send(DaemonEvent::Error(tr!(
                    "daemon-signal-lost",
                    signal = signal
                )))
                .await;
            None
        }
    }
}
