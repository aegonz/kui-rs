use std::path::PathBuf;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::UnixListener;
use tokio::sync::{mpsc, oneshot};

use super::command::{DevtoolsCommand, DevtoolsResponse};

/// One in-flight devtools request: command + a reply channel.
pub type DevtoolsRequest = (DevtoolsCommand, oneshot::Sender<DevtoolsResponse>);
/// Sender held by the socket server; receiver lives in the `WindowTask`.
pub type DevtoolsRequestTx = mpsc::UnboundedSender<DevtoolsRequest>;
/// Receiver polled inside the `WindowTask` select loop.
pub type DevtoolsRequestRx = mpsc::UnboundedReceiver<DevtoolsRequest>;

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
