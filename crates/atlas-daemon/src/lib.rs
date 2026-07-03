//! atlasd: async IPC server + watch folders feeding the incremental
//! file index. All request handling funnels through atlas-core, so
//! daemon-driven mutations journal (and undo) exactly like CLI ones.
//!
//! Exposed as a library so integration tests can run a real daemon
//! in-process against a temp data dir.

mod dispatch;
mod watcher;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use anyhow::{Context, Result};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::sync::watch as shutdown_channel;

use atlas_core::{db, AtlasPaths};

pub struct DaemonState {
    pub paths: AtlasPaths,
    pub conn: Mutex<rusqlite::Connection>,
    pub started: Instant,
    pub watcher: Mutex<Option<watcher::WatchSet>>,
    pub shutdown: shutdown_channel::Sender<bool>,
}

/// Run the daemon until a `shutdown` request arrives.
pub async fn run(paths: AtlasPaths) -> Result<()> {
    let conn = db::open(&paths)?;
    let (shutdown_tx, mut shutdown_rx) = shutdown_channel::channel(false);
    let state = Arc::new(DaemonState {
        conn: Mutex::new(conn),
        started: Instant::now(),
        watcher: Mutex::new(None),
        shutdown: shutdown_tx,
        paths,
    });

    watcher::reload(&state).context("starting watchers")?;

    let endpoint = atlas_ipc::endpoint(&state.paths.data_dir);
    eprintln!("atlasd listening on {endpoint}");

    #[cfg(windows)]
    {
        use tokio::net::windows::named_pipe::ServerOptions;
        let mut server = ServerOptions::new()
            .first_pipe_instance(true)
            .create(&endpoint)
            .context("creating named pipe (is another atlasd running?)")?;
        loop {
            tokio::select! {
                accepted = server.connect() => {
                    accepted?;
                    let conn_stream = server;
                    server = ServerOptions::new().create(&endpoint)?;
                    tokio::spawn(handle_connection(conn_stream, state.clone()));
                }
                _ = shutdown_rx.changed() => break,
            }
        }
    }
    #[cfg(not(windows))]
    {
        let _ = std::fs::remove_file(&endpoint);
        let listener = tokio::net::UnixListener::bind(&endpoint)
            .context("binding unix socket (is another atlasd running?)")?;
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let (stream, _) = accepted?;
                    tokio::spawn(handle_connection(stream, state.clone()));
                }
                _ = shutdown_rx.changed() => break,
            }
        }
        let _ = std::fs::remove_file(&endpoint);
    }

    eprintln!("atlasd shutting down");
    Ok(())
}

async fn handle_connection<S>(stream: S, state: Arc<DaemonState>)
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let (read_half, mut write_half) = tokio::io::split(stream);
    let mut lines = BufReader::new(read_half).lines();
    while let Ok(Some(line)) = lines.next_line().await {
        if line.trim().is_empty() {
            continue;
        }
        let response = match serde_json::from_str::<atlas_ipc::Request>(&line) {
            Ok(req) => {
                let id = req.id;
                match dispatch::dispatch(state.clone(), req.method, req.params).await {
                    Ok(result) => atlas_ipc::Response::ok(id, result),
                    Err(message) => atlas_ipc::Response::err(id, message),
                }
            }
            Err(e) => atlas_ipc::Response::err(0, format!("bad request: {e}")),
        };
        let Ok(mut payload) = serde_json::to_string(&response) else {
            break;
        };
        payload.push('\n');
        if write_half.write_all(payload.as_bytes()).await.is_err() {
            break;
        }
    }
}
