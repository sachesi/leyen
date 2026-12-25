use std::sync::atomic::Ordering;

use futures_util::StreamExt;
use leyen_ipc::LeyenProxy;
use leyen_model::tr;

use super::{DaemonEvent, LIBRARY_VERSION};

pub(super) fn spawn_signal_forwarders(
    proxy: &LeyenProxy<'static>,
    evt_tx: async_channel::Sender<DaemonEvent>,
) {
    // SessionsChanged
    {
        let proxy = proxy.clone();
        let tx = evt_tx.clone();
        tokio::spawn(async move {
            let Some(mut stream) = subscribed(
                "SessionsChanged",
                proxy.receive_sessions_changed().await,
                &tx,
            )
            .await
            else {
                return;
            };
            while let Some(sig) = stream.next().await {
                if let Ok(args) = sig.args() {
                    let _ = tx.send(DaemonEvent::SessionsChanged(args.sessions)).await;
                }
            }
        });
    }
    // LogsAppended
    {
        let proxy = proxy.clone();
        let tx = evt_tx.clone();
        tokio::spawn(async move {
            let Some(mut stream) =
                subscribed("LogsAppended", proxy.receive_logs_appended().await, &tx).await
            else {
                return;
            };
            while let Some(sig) = stream.next().await {
                if let Ok(args) = sig.args() {
                    let _ = tx.send(DaemonEvent::LogsAppended(args.total_offset)).await;
                }
            }
        });
    }
    // DepProgress
    {
        let proxy = proxy.clone();
        let tx = evt_tx.clone();
        tokio::spawn(async move {
            let Some(mut stream) =
                subscribed("DepProgress", proxy.receive_dep_progress().await, &tx).await
            else {
                return;
            };
            while let Some(sig) = stream.next().await {
                if let Ok(a) = sig.args() {
                    let _ = tx
                        .send(DaemonEvent::DepProgress {
                            job_id: a.job_id.to_string(),
                            prefix: a.prefix.to_string(),
                            dep_id: a.dep_id.to_string(),
                            phase: a.phase.to_string(),
                            fraction: a.fraction,
                            msg: a.msg.to_string(),
                        })
                        .await;
                }
            }
        });
    }
    // DepFinished
    {
        let proxy = proxy.clone();
        let tx = evt_tx.clone();
        tokio::spawn(async move {
            let Some(mut stream) =
                subscribed("DepFinished", proxy.receive_dep_finished().await, &tx).await
            else {
                return;
            };
            while let Some(sig) = stream.next().await {
                if let Ok(a) = sig.args() {
                    let _ = tx
                        .send(DaemonEvent::DepFinished {
                            job_id: a.job_id.to_string(),
                            success: a.success,
                            message: a.message.to_string(),
                        })
                        .await;
                }
            }
        });
    }
    // RuntimeStatus
    {
        let proxy = proxy.clone();
        let tx = evt_tx.clone();
        tokio::spawn(async move {
            let Some(mut stream) =
                subscribed("RuntimeStatus", proxy.receive_runtime_status().await, &tx).await
            else {
                return;
            };
            while let Some(sig) = stream.next().await {
                if let Ok(a) = sig.args() {
                    let _ = tx
                        .send(DaemonEvent::RuntimeStatus {
                            umu_ready: a.umu_ready,
                            winetricks_ready: a.winetricks_ready,
                        })
                        .await;
                }
            }
        });
    }
    // PrefixProgramsChanged
    {
        let proxy = proxy.clone();
        let tx = evt_tx.clone();
        tokio::spawn(async move {
            let Some(mut stream) = subscribed(
                "PrefixProgramsChanged",
                proxy.receive_prefix_programs_changed().await,
                &tx,
            )
            .await
            else {
                return;
            };
            while let Some(sig) = stream.next().await {
                if let Ok(args) = sig.args() {
                    let _ = tx
                        .send(DaemonEvent::PrefixProgramsChanged(args.programs))
                        .await;
                }
            }
        });
    }
    // LibraryChanged
    {
        let proxy = proxy.clone();
        let tx = evt_tx.clone();
        tokio::spawn(async move {
            let Some(mut stream) =
                subscribed("LibraryChanged", proxy.receive_library_changed().await, &tx).await
            else {
                return;
            };
            while let Some(sig) = stream.next().await {
                if let Ok(args) = sig.args() {
                    LIBRARY_VERSION.store(args.version, Ordering::SeqCst);
                }
                let _ = tx.send(DaemonEvent::LibraryChanged).await;
            }
        });
    }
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
