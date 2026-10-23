use std::path::PathBuf;
use std::sync::Arc;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot};

use super::command::{DevtoolsCommand, DevtoolsResponse};
use crate::app::wake::{WakeReason, WakeSlot};

/// One in-flight devtools request: command + a reply channel.
pub type DevtoolsRequest = (DevtoolsCommand, oneshot::Sender<DevtoolsResponse>);
/// Sender held by the socket server. Each send queues the request for the
/// window's UI thread and wakes it (`WakeReason::DEVTOOLS`).
#[derive(Clone)]
pub struct DevtoolsRequestTx {
    tx: mpsc::UnboundedSender<DevtoolsRequest>,
    wake: Arc<WakeSlot>,
}

impl std::fmt::Debug for DevtoolsRequestTx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevtoolsRequestTx").finish_non_exhaustive()
    }
}

/// The window's loop has ended; the request was dropped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DevtoolsClosed;

impl DevtoolsRequestTx {
    /// Queue `request` for the window and wake its UI thread.
    ///
    /// # Errors
    ///
    /// [`DevtoolsClosed`] when the window's loop has ended.
    pub fn send(&self, request: DevtoolsRequest) -> Result<(), DevtoolsClosed> {
        self.tx.send(request).map_err(|_| DevtoolsClosed)?;
        self.wake.signal(WakeReason::DEVTOOLS);
        Ok(())
    }
}

/// Receiver drained on the window's UI thread when `DEVTOOLS` is pending.
pub type DevtoolsRequestRx = mpsc::UnboundedReceiver<DevtoolsRequest>;

/// A request channel for one window whose sends wake `wake`.
pub(crate) fn request_channel(wake: Arc<WakeSlot>) -> (DevtoolsRequestTx, DevtoolsRequestRx) {
    let (tx, rx) = mpsc::unbounded_channel();
    (DevtoolsRequestTx { tx, wake }, rx)
}

/// Spawn the devtools socket server. Returns the bound socket path. Each line
/// on a connection is one JSON `DevtoolsCommand`; the reply is one JSON
/// `DevtoolsResponse` line.
pub fn serve(tx: DevtoolsRequestTx, path: Option<PathBuf>) -> std::io::Result<PathBuf> {
    let path = path.unwrap_or_else(default_socket_path);
    let _ = std::fs::remove_file(&path); // clear a stale socket
    let listener = UnixListener::bind(&path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    }
    let accept_path = path.clone();
    tokio::spawn(async move {
        loop {
            match listener.accept().await {
                Ok((stream, _)) => {
                    let tx = tx.clone();
                    tokio::spawn(handle_conn(stream, tx));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "devtools accept failed");
                    break;
                }
            }
        }
        let _ = std::fs::remove_file(&accept_path);
    });
    Ok(path)
}

fn default_socket_path() -> PathBuf {
    let dir = std::env::var_os("TMPDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    dir.join(format!("kui-devtools-{}.sock", std::process::id()))
}

async fn handle_conn(stream: tokio::net::UnixStream, tx: DevtoolsRequestTx) {
    let (read, mut write) = stream.into_split();
    let mut lines = BufReader::new(read).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<DevtoolsCommand>(&line) {
            Ok(cmd) => {
                let (reply_tx, reply_rx) = oneshot::channel();
                if tx.send((cmd, reply_tx)).is_err() {
                    DevtoolsResponse::Error {
                        message: "window task gone".into(),
                    }
                } else {
                    reply_rx.await.unwrap_or(DevtoolsResponse::Error {
                        message: "no reply".into(),
                    })
                }
            }
            Err(e) => DevtoolsResponse::Error {
                message: format!("bad command: {e}"),
            },
        };
        let mut buf = serde_json::to_vec(&response).unwrap_or_default();
        buf.push(b'\n');
        if write.write_all(&buf).await.is_err() {
            break;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use tokio::sync::oneshot;

    use super::*;
    use crate::app::wake::{WakeReason, WakeSlot};

    #[test]
    fn a_devtools_request_signals_devtools() {
        let wake = WakeSlot::new();
        let (tx, mut rx) = request_channel(Arc::clone(&wake));
        let (reply, _response) = oneshot::channel();
        tx.send((DevtoolsCommand::Tree, reply)).expect("queued");
        assert!(wake.take_channels().contains(WakeReason::DEVTOOLS));
        assert!(rx.try_recv().is_ok());
    }

    #[test]
    fn a_send_after_the_window_ended_reports_closed() {
        let wake = WakeSlot::new();
        let (tx, rx) = request_channel(Arc::clone(&wake));
        drop(rx);
        let (reply, _response) = oneshot::channel();
        assert_eq!(tx.send((DevtoolsCommand::Tree, reply)), Err(DevtoolsClosed));
        assert!(
            wake.take_channels().is_empty(),
            "a refused request wakes nobody"
        );
    }
}
