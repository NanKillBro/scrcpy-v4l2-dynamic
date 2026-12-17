use crate::config::Config;
use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum IpcRequest {
    Status,
    Switch { profile: String },
    Reload,
    Retry,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DaemonStatus {
    pub state: String,
    pub active_profile: String,
    pub available_profiles: Vec<String>,
    pub video_device: String,
    pub resolution: String,
    pub readers: Vec<String>,
    pub phone_target: Option<String>,
    pub nice: Option<i32>,
    pub cpu_affinity: String,
    pub uptime_secs: u64,
    pub frames_streamed: u64,
    pub last_error: Option<String>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum IpcResponse {
    Ok { message: String },
    Status(DaemonStatus),
    Error { message: String },
}

pub struct IpcServer {
    path: PathBuf,
    listener: UnixListener,
}

impl IpcServer {
    pub fn bind(path: &Path) -> Result<Self> {
        if path.exists() {
            // Check if another daemon is already listening on this socket
            if UnixStream::connect(path).is_ok() {
                bail!(
                    "another daemon is already running (socket {} is active)",
                    path.display()
                );
            }
            let _ = fs::remove_file(path);
        }
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let listener = UnixListener::bind(path)
            .with_context(|| format!("failed to bind IPC socket {}", path.display()))?;
        listener.set_nonblocking(true)?;
        Ok(Self {
            path: path.to_path_buf(),
            listener,
        })
    }

    pub fn try_accept(&self) -> Option<(IpcRequest, UnixStream)> {
        let (stream, _) = self.listener.accept().ok()?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let mut reader = BufReader::new(stream.try_clone().ok()?);
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let req: IpcRequest = serde_json::from_str(line.trim()).ok()?;
        Some((req, stream))
    }

    pub fn reply(mut stream: UnixStream, resp: &IpcResponse) {
        if let Ok(mut json) = serde_json::to_string(resp) {
            json.push('\n');
            let _ = stream.write_all(json.as_bytes());
            let _ = stream.flush();
        }
    }

    pub fn raw_fd(&self) -> std::os::unix::io::RawFd {
        use std::os::unix::io::AsRawFd;
        self.listener.as_raw_fd()
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

pub fn send_request(req: &IpcRequest) -> Result<IpcResponse> {
    let sock = Config::socket_path();
    let mut stream = UnixStream::connect(&sock).with_context(|| {
        format!(
            "cannot connect to daemon socket {} — is the daemon running? (`systemctl --user status scrcpy-v4l2-dynamic`)",
            sock.display()
        )
    })?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut payload = serde_json::to_string(req)?;
    payload.push('\n');
    stream.write_all(payload.as_bytes())?;
    stream.flush()?;

    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line)?;
    let resp: IpcResponse =
        serde_json::from_str(line.trim()).context("invalid JSON response from daemon")?;
    Ok(resp)
}
