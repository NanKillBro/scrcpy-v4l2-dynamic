use crate::config::{CameraProfile, Config, FitMode};
use crate::v4l2::V4l2Writer;
use anyhow::{bail, Context, Result};
use log::{debug, error, info, warn};
use std::ffi::CString;
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

static FIFO_SEQ: AtomicU64 = AtomicU64::new(1);
const PIPE_BUF_BYTES: libc::c_int = 1024 * 1024; // 1 MiB Linux pipe buffer to minimize read() syscalls

pub enum PipelineEvent {
    FirstFrame,
    Ended(String),
}

pub struct StreamSession {
    stop_flag: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl StreamSession {
    pub fn start(
        cfg: &Config,
        profile: &CameraProfile,
        serial: &str,
        writer: Arc<Mutex<V4l2Writer>>,
        frames_counter: Arc<AtomicU64>,
        tx: mpsc::SyncSender<PipelineEvent>,
    ) -> Result<Self> {
        let stop_flag = Arc::new(AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_flag);
        let cfg = cfg.clone();
        let profile = profile.clone();
        let serial = serial.to_string();

        let worker = thread::Builder::new()
            .name("scrcpy-pipeline".to_string())
            .spawn(move || {
                let reason = match run_pipeline(
                    &cfg,
                    &profile,
                    &serial,
                    &stop_clone,
                    &writer,
                    &frames_counter,
                    &tx,
                ) {
                    Ok(()) => "Stream stopped".to_string(),
                    Err(err) => err.to_string(),
                };
                let _ = tx.try_send(PipelineEvent::Ended(reason));
            })
            .context("failed to spawn pipeline worker thread")?;

        Ok(Self {
            stop_flag,
            worker: Some(worker),
        })
    }

    pub fn stop(mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for StreamSession {
    fn drop(&mut self) {
        self.stop_flag.store(true, Ordering::SeqCst);
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

struct TempFifo {
    path: PathBuf,
}

impl TempFifo {
    fn create() -> Result<Self> {
        let seq = FIFO_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = Config::runtime_dir().join(format!(
            "scrcpy-v4l2-stream-{}-{seq}.mkv",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);
        let c_path = CString::new(path.to_string_lossy().as_bytes())
            .context("FIFO path contains interior NUL")?;
        // SAFETY: mkfifo with valid NUL-terminated path and owner-only 0600 mode.
        let rc = unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) };
        if rc != 0 {
            bail!(
                "mkfifo({}) failed: {}",
                path.display(),
                std::io::Error::last_os_error()
            );
        }
        Ok(Self { path })
    }
}

impl Drop for TempFifo {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

fn run_pipeline(
    cfg: &Config,
    profile: &CameraProfile,
    serial: &str,
    stop: &AtomicBool,
    writer: &Arc<Mutex<V4l2Writer>>,
    frames_counter: &Arc<AtomicU64>,
    tx: &mpsc::SyncSender<PipelineEvent>,
) -> Result<()> {
    let fifo = TempFifo::create()?;
    let scrcpy_args = build_scrcpy_args(profile, serial, &fifo.path);
    debug!(
        "Launching scrcpy: {} {}",
        cfg.connection.scrcpy_path,
        scrcpy_args.join(" ")
    );

    // Open FIFO read-end non-blocking BEFORE spawning scrcpy so scrcpy never blocks on open().
    let fifo_file = open_fifo_nonblocking(&fifo.path)?;

    let mut scrcpy = Command::new(&cfg.connection.scrcpy_path)
        .args(&scrcpy_args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn `{}`", cfg.connection.scrcpy_path))?;

    // Wait for first byte from scrcpy (MKV header) while watching for stop_flag or early exit.
    let deadline = Instant::now() + Duration::from_secs(12);
    loop {
        if stop.load(Ordering::Relaxed) {
            terminate_child(&mut scrcpy);
            return Ok(());
        }
        if let Some(status) = scrcpy.try_wait()? {
            let err_msg = read_stderr_tail(&mut scrcpy);
            terminate_child(&mut scrcpy);
            bail!(
                "scrcpy exited early ({status}){}",
                if err_msg.is_empty() {
                    String::new()
                } else {
                    format!(": {err_msg}")
                }
            );
        }
        if Instant::now() >= deadline {
            terminate_child(&mut scrcpy);
            bail!("Timed out waiting for phone camera stream");
        }

        let mut pfd = libc::pollfd {
            fd: fifo_file.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: polling open FIFO fd for up to 50ms.
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc > 0 && (pfd.revents & libc::POLLIN) != 0 {
            break;
        }
    }

    clear_nonblocking(&fifo_file)?;

    let ffmpeg_args = build_ffmpeg_args(cfg, profile);
    debug!(
        "Launching ffmpeg: {} {}",
        cfg.connection.ffmpeg_path,
        ffmpeg_args.join(" ")
    );

    let mut ffmpeg = Command::new(&cfg.connection.ffmpeg_path)
        .args(&ffmpeg_args)
        .stdin(Stdio::from(fifo_file))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("failed to spawn `{}`", cfg.connection.ffmpeg_path))?;

    let mut stdout = ffmpeg
        .stdout
        .take()
        .context("ffmpeg stdout pipe missing")?;

    let stdout_fd = stdout.as_raw_fd();
    // Best-effort enlarge kernel pipe buffer to 1 MiB to cut read/poll syscall overhead ~16x.
    // SAFETY: valid pipe descriptor; failure (e.g. pipe-max-size limit) is safely ignored.
    unsafe {
        libc::fcntl(stdout_fd, libc::F_SETPIPE_SZ, PIPE_BUF_BYTES);
    }

    let frame_size = (cfg.device.width as usize) * (cfg.device.height as usize) * 3 / 2;
    let mut local_frames: u64 = 0;
    let mut buf = vec![0u8; frame_size];
    let mut filled = 0usize;

    let result: Result<()> = loop {
        if stop.load(Ordering::Relaxed) {
            break Ok(());
        }

        let mut pfd = libc::pollfd {
            fd: stdout_fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: polling open pipe fd from ffmpeg child stdout.
        let rc = unsafe { libc::poll(&mut pfd, 1, 50) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == ErrorKind::Interrupted {
                continue;
            }
            break Err(err.into());
        }
        if rc == 0 {
            if scrcpy.try_wait()?.is_some() && ffmpeg.try_wait()?.is_some() {
                break Err(anyhow::anyhow!("Phone camera disconnected"));
            }
            continue;
        }

        match stdout.read(&mut buf[filled..]) {
            Ok(0) => {
                if stop.load(Ordering::Relaxed) {
                    break Ok(());
                }
                let ff_err = read_stderr_tail(&mut ffmpeg);
                let sc_err = read_stderr_tail(&mut scrcpy);
                let detail = if !sc_err.is_empty() {
                    sc_err
                } else if !ff_err.is_empty() {
                    ff_err
                } else {
                    "Phone stream ended".to_string()
                };
                break Err(anyhow::anyhow!("{detail}"));
            }
            Ok(n) => {
                filled += n;
                if filled == frame_size {
                    filled = 0;
                    if stop.load(Ordering::Relaxed) {
                        break Ok(());
                    }
                    if let Ok(mut w) = writer.lock() {
                        if let Err(err) = w.write_frame(&buf) {
                            error!("V4L2 write error: {err}");
                        } else {
                            local_frames += 1;
                            frames_counter.fetch_add(1, Ordering::Relaxed);
                            if local_frames == 1 {
                                info!("First live camera frame decoded from {serial}");
                                let _ = tx.try_send(PipelineEvent::FirstFrame);
                            }
                        }
                    }
                }
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) => break Err(e.into()),
        }
    };

    drop(stdout);
    terminate_child(&mut scrcpy);
    terminate_child(&mut ffmpeg);
    result
}

pub fn build_scrcpy_args(profile: &CameraProfile, serial: &str, fifo_path: &Path) -> Vec<String> {
    let mut args = vec![
        "--serial".to_string(),
        serial.to_string(),
        "--video-source=camera".to_string(),
        "--no-audio".to_string(),
        "--no-window".to_string(),
        format!("--record={}", fifo_path.display()),
        "--record-format=mkv".to_string(),
        format!("--video-codec={}", profile.video_codec),
    ];

    if let Some(id) = profile.camera_id.as_deref().filter(|s| !s.is_empty()) {
        args.push(format!("--camera-id={id}"));
    } else if let Some(facing) = profile.facing.as_deref().filter(|s| !s.is_empty()) {
        args.push(format!("--camera-facing={facing}"));
    }

    if let Some(size) = profile.camera_size.as_deref().filter(|s| !s.is_empty()) {
        args.push(format!("--camera-size={size}"));
    }
    if let Some(fps) = profile.camera_fps {
        args.push(format!("--camera-fps={fps}"));
    }
    if let Some(rot) = profile.orientation {
        if rot != 0 {
            args.push(format!("--capture-orientation={rot}"));
        }
    }
    if profile.torch {
        args.push("--camera-torch".to_string());
    }
    if let Some(br) = profile.bit_rate.as_deref().filter(|s| !s.is_empty()) {
        args.push(format!("--video-bit-rate={br}"));
    }
    args.extend(profile.extra_scrcpy_args.iter().cloned());
    args
}

pub fn build_ffmpeg_args(cfg: &Config, profile: &CameraProfile) -> Vec<String> {
    let w = cfg.device.width;
    let h = cfg.device.height;

    let mut args = vec![
        "-nostdin".to_string(),
        "-hide_banner".to_string(),
        "-loglevel".to_string(),
        "error".to_string(),
        "-flags".to_string(),
        "low_delay".to_string(),
        "-probesize".to_string(),
        "65536".to_string(),
        "-analyzeduration".to_string(),
        "100000".to_string(),
    ];

    if let Some(hw) = cfg.performance.hwaccel.as_deref().filter(|s| !s.is_empty()) {
        args.push("-hwaccel".to_string());
        args.push(hw.to_string());
        let dev = cfg
            .performance
            .hwaccel_device
            .as_deref()
            .filter(|s| !s.is_empty())
            .or_else(|| {
                if hw.eq_ignore_ascii_case("vaapi") && Path::new("/dev/dri/renderD128").exists() {
                    Some("/dev/dri/renderD128")
                } else {
                    None
                }
            });
        if let Some(dev_path) = dev {
            args.push("-hwaccel_device".to_string());
            args.push(dev_path.to_string());
        }
    }

    args.extend([
        "-f".to_string(),
        "matroska".to_string(),
        "-i".to_string(),
        "pipe:0".to_string(),
    ]);

    // Fast path: skip scale/pad filter entirely when requested camera_size already matches output
    // dimensions and orientation does not swap width/height (~27% less FFmpeg CPU at 1080p).
    let expected_size = format!("{w}x{h}");
    let exact_size_match = profile.camera_size.as_deref() == Some(expected_size.as_str())
        && !matches!(profile.orientation, Some(90 | 270));

    let mut filters = Vec::new();
    if !exact_size_match {
        match cfg.device.fit_mode {
            FitMode::Contain => {
                filters.push(format!(
                    "scale={w}:{h}:force_original_aspect_ratio=decrease,pad={w}:{h}:(ow-iw)/2:(oh-ih)/2:color=black"
                ));
            }
            FitMode::Cover => {
                filters.push(format!(
                    "scale={w}:{h}:force_original_aspect_ratio=increase,crop={w}:{h}"
                ));
            }
            FitMode::Stretch => {
                filters.push(format!("scale={w}:{h}"));
            }
        }
    }
    if profile.mirror {
        filters.push("hflip".to_string());
    }

    if !filters.is_empty() {
        args.push("-vf".to_string());
        args.push(filters.join(","));
    }

    args.extend([
        "-fps_mode".to_string(),
        "passthrough".to_string(),
        "-f".to_string(),
        "rawvideo".to_string(),
        "-pix_fmt".to_string(),
        "yuv420p".to_string(),
        "pipe:1".to_string(),
    ]);

    args
}

fn open_fifo_nonblocking(path: &Path) -> Result<File> {
    let c_path = CString::new(path.to_string_lossy().as_bytes())
        .context("FIFO path contains interior NUL")?;
    // SAFETY: opening existing FIFO read-only non-blocking with CLOEXEC.
    let fd =
        unsafe { libc::open(c_path.as_ptr(), libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC) };
    if fd < 0 {
        bail!(
            "failed to open FIFO {}: {}",
            path.display(),
            std::io::Error::last_os_error()
        );
    }
    // SAFETY: fd is a freshly opened valid descriptor owned exclusively by this File.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn clear_nonblocking(file: &File) -> Result<()> {
    let fd = file.as_raw_fd();
    // SAFETY: standard F_GETFL / F_SETFL clearing O_NONBLOCK before handing FD to ffmpeg.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            bail!("fcntl(F_GETFL) failed: {}", std::io::Error::last_os_error());
        }
        if libc::fcntl(fd, libc::F_SETFL, flags & !libc::O_NONBLOCK) < 0 {
            bail!("fcntl(F_SETFL) failed: {}", std::io::Error::last_os_error());
        }
    }
    Ok(())
}

fn terminate_child(child: &mut Child) {
    if let Ok(Some(_)) = child.try_wait() {
        return;
    }
    let pid = child.id() as libc::pid_t;
    // SAFETY: sending SIGTERM to our own child process.
    unsafe {
        libc::kill(pid, libc::SIGTERM);
    }
    let deadline = Instant::now() + Duration::from_millis(800);
    while Instant::now() < deadline {
        if let Ok(Some(_)) = child.try_wait() {
            return;
        }
        thread::sleep(Duration::from_millis(25));
    }
    warn!("Child process {pid} did not exit on SIGTERM; sending SIGKILL");
    let _ = child.kill();
    let _ = child.wait();
}

fn read_stderr_tail(child: &mut Child) -> String {
    let Some(mut stderr) = child.stderr.take() else {
        return String::new();
    };
    let mut s = String::new();
    let _ = stderr.read_to_string(&mut s);
    s.lines()
        .rev()
        .find(|l| !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_expected_scrcpy_and_ffmpeg_args() {
        let cfg = Config::default();
        let back = cfg.profile("back").unwrap();
        let front = cfg.profile("front").unwrap();
        let sc = build_scrcpy_args(front, "ABC123", Path::new("/tmp/test.mkv"));
        assert!(sc.contains(&"--video-source=camera".to_string()));
        assert!(sc.contains(&"--no-audio".to_string()));
        assert!(sc.contains(&"--no-window".to_string()));
        assert!(sc.contains(&"--camera-facing=front".to_string()));
        assert!(sc.contains(&"--record-format=mkv".to_string()));

        // Back matches 1280x720 with mirror=false -> omits -vf entirely
        let ff_back = build_ffmpeg_args(&cfg, back);
        assert!(!ff_back.contains(&"-vf".to_string()));
        assert!(!ff_back.contains(&"nobuffer".to_string()));

        // Front matches 1280x720 with mirror=true -> only hflip, no scale/pad
        let ff_front = build_ffmpeg_args(&cfg, front);
        assert!(ff_front.contains(&"-vf".to_string()));
        assert!(ff_front.contains(&"hflip".to_string()));
        assert!(!ff_front.iter().any(|a| a.contains("scale=")));
    }
}
