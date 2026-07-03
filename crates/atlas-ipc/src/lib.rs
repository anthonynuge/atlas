//! Atlas IPC: newline-delimited JSON-RPC 2.0 over a Windows named pipe
//! or a Unix domain socket. Shared by the daemon (async server) and all
//! clients (this crate ships a small blocking client so the CLI needs no
//! async runtime). Endpoints are derived from the data dir, so separate
//! data dirs (e.g. tests) get separate daemons. Loopback-only by design.

use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Protocol version; clients refuse to talk across major bumps.
pub const PROTO: u32 = 1;

#[derive(Debug, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub id: u64,
    pub method: String,
    #[serde(default)]
    pub params: Value,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    pub id: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RpcError {
    pub code: i64,
    pub message: String,
}

impl Response {
    pub fn ok(id: u64, result: Value) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: Some(result),
            error: None,
        }
    }
    pub fn err(id: u64, message: impl Into<String>) -> Self {
        Self {
            jsonrpc: "2.0".into(),
            id,
            result: None,
            error: Some(RpcError {
                code: -32000,
                message: message.into(),
            }),
        }
    }
}

// ---- typed params shared by daemon and clients ----

#[derive(Debug, Serialize, Deserialize)]
pub struct PathsParams {
    pub paths: Vec<std::path::PathBuf>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct UndoParams {
    #[serde(default = "one")]
    pub count: usize,
    #[serde(default)]
    pub force: bool,
}
fn one() -> usize {
    1
}

#[derive(Debug, Serialize, Deserialize)]
pub struct HistoryParams {
    #[serde(default = "twenty")]
    pub limit: usize,
}
fn twenty() -> usize {
    20
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RestoreParams {
    #[serde(default)]
    pub ids: Vec<String>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct EmptyParams {
    pub older_than_days: Option<u64>,
    /// Must be true; the daemon refuses otherwise (irreversible).
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct RenameParams {
    pub pattern: String,
    pub template: String,
    pub paths: Vec<std::path::PathBuf>,
    #[serde(default)]
    pub apply: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OrganizeParams {
    pub dir: std::path::PathBuf,
    /// "ext" | "date"
    pub by: String,
    #[serde(default)]
    pub apply: bool,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DupesParams {
    pub dirs: Vec<std::path::PathBuf>,
    #[serde(default = "one_u64")]
    pub min_size: u64,
    #[serde(default)]
    pub images: bool,
}
fn one_u64() -> u64 {
    1
}

#[derive(Debug, Serialize, Deserialize)]
pub struct MetaParams {
    pub path: std::path::PathBuf,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WatchAddParams {
    pub root: std::path::PathBuf,
    #[serde(default = "yes")]
    pub recursive: bool,
}
fn yes() -> bool {
    true
}

#[derive(Debug, Serialize, Deserialize)]
pub struct WatchRmParams {
    pub root: std::path::PathBuf,
}

// ---- endpoint naming ----

/// The IPC endpoint for a given data dir: a named pipe path on Windows,
/// a socket path on Unix. Distinct data dirs get distinct endpoints.
pub fn endpoint(data_dir: &Path) -> String {
    #[cfg(windows)]
    {
        let tag = blake3::hash(data_dir.to_string_lossy().to_lowercase().as_bytes());
        format!(r"\\.\pipe\atlas-{}", &tag.to_hex()[..12])
    }
    #[cfg(not(windows))]
    {
        data_dir.join("daemon.sock").to_string_lossy().into_owned()
    }
}

// ---- blocking client ----

#[cfg(windows)]
type Stream = std::fs::File;
#[cfg(not(windows))]
type Stream = std::os::unix::net::UnixStream;

/// Minimal synchronous client. One request in flight at a time.
pub struct Client {
    reader: BufReader<Stream>,
    writer: Stream,
    next_id: u64,
}

impl Client {
    /// Connect to the daemon for `data_dir`. Fails fast if it isn't running.
    pub fn connect(data_dir: &Path) -> std::io::Result<Self> {
        let endpoint = endpoint(data_dir);
        #[cfg(windows)]
        let stream = {
            // A busy pipe (server between accepts) rejects opens briefly; retry.
            let mut last;
            let mut attempt = 0;
            loop {
                match std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&endpoint)
                {
                    Ok(f) => break f,
                    Err(e) => {
                        last = e;
                        attempt += 1;
                        if attempt > 20 {
                            return Err(last);
                        }
                        std::thread::sleep(Duration::from_millis(25));
                    }
                }
            }
        };
        #[cfg(not(windows))]
        let stream = std::os::unix::net::UnixStream::connect(&endpoint)?;

        let writer = stream.try_clone()?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            next_id: 1,
        })
    }

    /// Send one request and wait for its response.
    pub fn call(&mut self, method: &str, params: Value) -> std::io::Result<Result<Value, String>> {
        let id = self.next_id;
        self.next_id += 1;
        let req = Request {
            jsonrpc: "2.0".into(),
            id,
            method: method.into(),
            params,
        };
        let mut line = serde_json::to_string(&req)?;
        line.push('\n');
        self.writer.write_all(line.as_bytes())?;
        self.writer.flush()?;

        let mut buf = String::new();
        self.reader.read_line(&mut buf)?;
        if buf.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "daemon closed the connection",
            ));
        }
        let resp: Response = serde_json::from_str(buf.trim())?;
        Ok(match (resp.result, resp.error) {
            (Some(v), _) => Ok(v),
            (None, Some(e)) => Err(e.message),
            (None, None) => Err("empty response".into()),
        })
    }
}
