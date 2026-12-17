use crate::adb;
use crate::config::{Config, NotificationMode};
use crate::detector::ConsumerDetector;
use crate::ipc::{DaemonStatus, IpcRequest, IpcResponse, IpcServer};
use crate::perf::apply_process_performance;
use crate::pipeline::{PipelineEvent, StreamSession};
use crate::slate::{SlateKind, SlateRenderer};
use crate::v4l2::V4l2Writer;
use anyhow::{Context, Result};
use log::{info, warn};
use signal_hook::consts::signal::{SIGHUP, SIGINT, SIGTERM};
use signal_hook::flag;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug)]
enum State {
    Standby,
    Debouncing {
        since: Instant,
    },
    Connecting {
        attempt: u32,
        next_try_at: Instant,
        switching: bool,
    },
    StartingStream {
        attempt: u32,
        target_label: String,
    },
    Streaming {
        target_label: String,
    },
    Cooldown {
        since: Instant,
        target_label: String,
    },
    Disconnected,
}

impl State {
    fn label(&self) -> &'static str {
        match self {
            State::Standby => "standby",
            State::Debouncing { .. } => "debouncing",
            State::Connecting { switching: true, .. } => "switching",
            State::Connecting { .. } => "connecting",
            State::StartingStream { .. } => "starting",
            State::Streaming { .. } => "streaming",
            State::Cooldown { .. } => "cooldown",
            State::Disconnected => "disconnected",
        }
    }
}

pub fn run(config_path: &Path) -> Result<()> {
    let mut cfg = Config::load(config_path)?;
    let started_at = Instant::now();

    let perf = apply_process_performance(cfg.performance.nice, &cfg.performance.cpu_affinity);

    let shutdown = Arc::new(AtomicBool::new(false));
    let reload_flag = Arc::new(AtomicBool::new(false));
    flag::register(SIGINT, Arc::clone(&shutdown))?;
    flag::register(SIGTERM, Arc::clone(&shutdown))?;
    flag::register(SIGHUP, Arc::clone(&reload_flag))?;

    let video_path = Path::new(&cfg.device.video_device).to_path_buf();
    let writer = Arc::new(Mutex::new(V4l2Writer::open(
        &video_path,
        cfg.device.width,
        cfg.device.height,
    )?));
    let mut detector =
        ConsumerDetector::new(&video_path, cfg.lifecycle.ignore_processes.clone())?;
    let mut slates = SlateRenderer::new(cfg.device.width, cfg.device.height, &cfg.ui);

    let sock_path = Config::socket_path();
    let ipc = IpcServer::bind(&sock_path)?;
    info!("IPC socket listening at {}", sock_path.display());

    let mut active_profile = cfg.default_profile.clone();
    let mut state = State::Standby;
    let mut session: Option<StreamSession> = None;
    let mut rx: Option<mpsc::Receiver<PipelineEvent>> = None;
    let frames_streamed = Arc::new(AtomicU64::new(0));
    let mut last_error: Option<String> = None;
    let mut current_slate: Vec<u8> = slates.render(
        SlateKind::Standby,
        &format!("PROFILE: {} - {}X{}", active_profile, cfg.device.width, cfg.device.height),
    );
    write_slate(&writer, &current_slate)?;
    let mut last_slate_push = Instant::now();
    let mut last_consumer_scan = Instant::now();
    let mut consumers = detector.active_consumers();

    info!(
        "Daemon ready on {} ({}x{}@{}), default profile '{}'",
        cfg.device.video_device, cfg.device.width, cfg.device.height, cfg.device.fps, active_profile
    );

    while !shutdown.load(Ordering::Relaxed) {
        // 1. Handle SIGHUP reload
        if reload_flag.swap(false, Ordering::Relaxed) {
            match reload_config(
                config_path,
                &mut cfg,
                &mut active_profile,
                &mut detector,
                &mut slates,
            ) {
                Ok(msg) => info!("{msg}"),
                Err(err) => warn!("Config reload failed: {err}"),
            }
        }

        // 2. Drain any pending IPC requests
        while let Some((req, stream)) = ipc.try_accept() {
            let resp = match req {
                IpcRequest::Status => {
                    consumers = detector.active_consumers();
                    let target = match &state {
                        State::StartingStream { target_label, .. }
                        | State::Streaming { target_label }
                        | State::Cooldown { target_label, .. } => Some(target_label.clone()),
                        _ => None,
                    };
                    IpcResponse::Status(DaemonStatus {
                        state: state.label().to_string(),
                        active_profile: active_profile.clone(),
                        available_profiles: cfg.profiles.keys().cloned().collect(),
                        video_device: cfg.device.video_device.clone(),
                        resolution: format!(
                            "{}x{}@{}",
                            cfg.device.width, cfg.device.height, cfg.device.fps
                        ),
                        readers: consumers
                            .iter()
                            .map(|c| format!("{} ({})", c.comm, c.pid))
                            .collect(),
                        phone_target: target,
                        nice: perf.nice_applied,
                        cpu_affinity: perf.affinity_applied.clone(),
                        uptime_secs: started_at.elapsed().as_secs(),
                        frames_streamed: frames_streamed.load(Ordering::Relaxed),
                        last_error: last_error.clone(),
                    })
                }
                IpcRequest::Switch { profile } => {
                    if !cfg.profiles.contains_key(&profile) {
                        IpcResponse::Error {
                            message: format!(
                                "unknown profile '{profile}' (available: {})",
                                cfg.profiles.keys().cloned().collect::<Vec<_>>().join(", ")
                            ),
                        }
                    } else {
                        active_profile = profile.clone();
                        info!("Switched active profile to '{active_profile}'");
                        if !matches!(state, State::Standby | State::Debouncing { .. }) {
                            stop_session(&mut session, &mut rx);
                            current_slate = slates.render(
                                SlateKind::Switching,
                                &format!("PROFILE: {active_profile}"),
                            );
                            let _ = write_slate(&writer, &current_slate);
                            last_slate_push = Instant::now();
                            state = State::Connecting {
                                attempt: 0,
                                next_try_at: Instant::now(),
                                switching: true,
                            };
                        } else {
                            current_slate = slates.render(
                                SlateKind::Standby,
                                &format!(
                                    "PROFILE: {} - {}X{}",
                                    active_profile, cfg.device.width, cfg.device.height
                                ),
                            );
                            let _ = write_slate(&writer, &current_slate);
                        }
                        IpcResponse::Ok {
                            message: format!("Active profile set to '{active_profile}'"),
                        }
                    }
                }
                IpcRequest::Reload => {
                    match reload_config(
                        config_path,
                        &mut cfg,
                        &mut active_profile,
                        &mut detector,
                        &mut slates,
                    ) {
                        Ok(msg) => {
                            if matches!(state, State::Streaming { .. } | State::StartingStream { .. }) {
                                stop_session(&mut session, &mut rx);
                                current_slate = slates.render(
                                    SlateKind::Switching,
                                    "RELOADING CONFIG...",
                                );
                                let _ = write_slate(&writer, &current_slate);
                                last_slate_push = Instant::now();
                                state = State::Connecting {
                                    attempt: 0,
                                    next_try_at: Instant::now(),
                                    switching: true,
                                };
                            }
                            IpcResponse::Ok { message: msg }
                        }
                        Err(err) => IpcResponse::Error {
                            message: format!("reload failed: {err}"),
                        },
                    }
                }
                IpcRequest::Retry => {
                    consumers = detector.active_consumers();
                    if consumers.is_empty() {
                        IpcResponse::Ok {
                            message: "No active camera apps; will connect automatically when an app opens the camera".to_string(),
                        }
                    } else {
                        stop_session(&mut session, &mut rx);
                        last_error = None;
                        state = State::Connecting {
                            attempt: 0,
                            next_try_at: Instant::now(),
                            switching: false,
                        };
                        IpcResponse::Ok {
                            message: "Triggered immediate reconnect".to_string(),
                        }
                    }
                }
            };
            IpcServer::reply(stream, &resp);
        }

        // 3. Check for pipeline lifecycle events (first frame or stream exit)
        let mut pipeline_ended: Option<String> = None;
        if let Some(receiver) = rx.as_ref() {
            loop {
                match receiver.try_recv() {
                    Ok(PipelineEvent::FirstFrame) => {
                        if let State::StartingStream { target_label, .. } = &state {
                            let label = target_label.clone();
                            info!("Streaming live camera ({label}, profile '{active_profile}')");
                            notify(
                                &cfg.ui,
                                false,
                                "Phone Camera Active",
                                &format!("Streaming {label} (profile: {active_profile})"),
                            );
                            last_error = None;
                            state = State::Streaming {
                                target_label: label,
                            };
                        }
                    }
                    Ok(PipelineEvent::Ended(reason)) => {
                        pipeline_ended = Some(reason);
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                    Err(mpsc::TryRecvError::Disconnected) => {
                        pipeline_ended = Some("Pipeline channel closed".to_string());
                        break;
                    }
                }
            }
        }

        if let Some(reason) = pipeline_ended {
            warn!("Camera stream ended: {reason}");
            stop_session(&mut session, &mut rx);
            last_error = Some(reason.clone());
            consumers = detector.active_consumers();
            if consumers.is_empty() {
                enter_standby(&mut state, &slates, &cfg, &active_profile, &mut current_slate, &writer);
            } else {
                let prev_attempt = match state {
                    State::StartingStream { attempt, .. } => attempt,
                    _ => 0,
                };
                handle_connect_failure(
                    &cfg,
                    prev_attempt,
                    &reason,
                    &slates,
                    &mut current_slate,
                    &writer,
                    &mut last_slate_push,
                    &mut state,
                );
            }
        }

        // 4. Rely on inotify for instant open/close; keep fallback /proc sweep infrequent to stay near-0% CPU.
        let periodic_interval = match state {
            State::Standby => Duration::from_secs(30),
            State::Debouncing { .. } => Duration::from_millis(100),
            State::Streaming { .. } | State::Cooldown { .. } => Duration::from_secs(2),
            _ => Duration::from_millis(500),
        };
        if last_consumer_scan.elapsed() >= periodic_interval {
            detector.drain_events();
            consumers = detector.active_consumers();
            last_consumer_scan = Instant::now();
        }

        let has_readers = !consumers.is_empty();

        // 5. Advance state machine
        match &state {
            State::Standby => {
                if has_readers {
                    info!(
                        "Camera opened by {:?}; debouncing {}ms",
                        consumers.iter().map(|c| c.comm.as_str()).collect::<Vec<_>>(),
                        cfg.lifecycle.start_debounce_ms
                    );
                    state = State::Debouncing {
                        since: Instant::now(),
                    };
                }
            }
            State::Debouncing { since } => {
                if !has_readers {
                    info!("Brief camera probe closed before debounce; staying in standby");
                    state = State::Standby;
                } else if since.elapsed() >= Duration::from_millis(cfg.lifecycle.start_debounce_ms) {
                    state = State::Connecting {
                        attempt: 0,
                        next_try_at: Instant::now(),
                        switching: false,
                    };
                }
            }
            State::Connecting {
                attempt,
                next_try_at,
                switching,
            } => {
                if !has_readers {
                    info!("Camera consumers closed while connecting; returning to standby");
                    enter_standby(&mut state, &slates, &cfg, &active_profile, &mut current_slate, &writer);
                } else if Instant::now() >= *next_try_at {
                    let next_attempt = attempt + 1;
                    let max_r = cfg.lifecycle.max_retries;
                    let kind = if *switching {
                        SlateKind::Switching
                    } else {
                        SlateKind::Connecting
                    };
                    let sub = if max_r > 0 {
                        format!("ATTEMPT {next_attempt}/{max_r} - PROFILE: {active_profile}")
                    } else {
                        format!("ATTEMPT {next_attempt} - PROFILE: {active_profile}")
                    };
                    current_slate = slates.render(kind, &sub);
                    let _ = write_slate(&writer, &current_slate);
                    last_slate_push = Instant::now();

                    match adb::resolve_target(&cfg.connection) {
                        Ok(target) => {
                            let target_label = match &target.model {
                                Some(m) => format!("{} ({}, {})", m, target.transport, target.serial),
                                None => format!("{} ({})", target.serial, target.transport),
                            };
                            info!("Resolved phone target: {target_label}");
                            let profile_cfg = cfg
                                .profile(&active_profile)
                                .cloned()
                                .unwrap_or_default();
                            let (tx, new_rx) = mpsc::sync_channel(4);
                            match StreamSession::start(
                                &cfg,
                                &profile_cfg,
                                &target.serial,
                                Arc::clone(&writer),
                                Arc::clone(&frames_streamed),
                                tx,
                            ) {
                                Ok(sess) => {
                                    session = Some(sess);
                                    rx = Some(new_rx);
                                    state = State::StartingStream {
                                        attempt: next_attempt,
                                        target_label,
                                    };
                                }
                                Err(err) => {
                                    let reason = err.to_string();
                                    warn!("Failed to start stream: {reason}");
                                    last_error = Some(reason.clone());
                                    handle_connect_failure(
                                        &cfg,
                                        next_attempt,
                                        &reason,
                                        &slates,
                                        &mut current_slate,
                                        &writer,
                                        &mut last_slate_push,
                                        &mut state,
                                    );
                                }
                            }
                        }
                        Err(err) => {
                            let reason = err.to_string();
                            warn!("ADB discovery attempt {next_attempt} failed: {reason}");
                            last_error = Some(reason.clone());
                            handle_connect_failure(
                                &cfg,
                                next_attempt,
                                &reason,
                                &slates,
                                &mut current_slate,
                                &writer,
                                &mut last_slate_push,
                                &mut state,
                            );
                        }
                    }
                }
            }
            State::StartingStream { .. } => {
                if !has_readers {
                    info!("Camera consumers closed before first frame; stopping scrcpy");
                    stop_session(&mut session, &mut rx);
                    enter_standby(&mut state, &slates, &cfg, &active_profile, &mut current_slate, &writer);
                }
            }
            State::Streaming { target_label } => {
                if !has_readers {
                    info!(
                        "All camera apps closed; holding stream warm for {}ms cooldown",
                        cfg.lifecycle.stop_cooldown_ms
                    );
                    state = State::Cooldown {
                        since: Instant::now(),
                        target_label: target_label.clone(),
                    };
                }
            }
            State::Cooldown { since, target_label } => {
                if has_readers {
                    info!("Camera reopened during cooldown; resuming instantly");
                    state = State::Streaming {
                        target_label: target_label.clone(),
                    };
                } else if since.elapsed() >= Duration::from_millis(cfg.lifecycle.stop_cooldown_ms) {
                    info!("Cooldown expired; stopping scrcpy and returning to standby");
                    stop_session(&mut session, &mut rx);
                    notify(&cfg.ui, false, "Phone Camera Standby", "Camera turned off");
                    enter_standby(&mut state, &slates, &cfg, &active_profile, &mut current_slate, &writer);
                }
            }
            State::Disconnected => {
                if !has_readers {
                    info!("Camera apps closed; resetting disconnected state to standby");
                    enter_standby(&mut state, &slates, &cfg, &active_profile, &mut current_slate, &writer);
                }
            }
        }

        // 6. Keep consumers fed with low-FPS (~2fps) status slate while waiting/disconnected
        if has_readers
            && matches!(
                state,
                State::Debouncing { .. }
                    | State::Connecting { .. }
                    | State::StartingStream { .. }
                    | State::Disconnected
            )
            && last_slate_push.elapsed() >= Duration::from_millis(500)
        {
            let _ = write_slate(&writer, &current_slate);
            last_slate_push = Instant::now();
        }

        // 7. Sleep cleanly on inotify + IPC socket (worker thread writes live frames directly)
        let wait_ms = match state {
            State::Standby => 2000,
            State::Streaming { .. } => 250,
            State::Cooldown { .. } | State::StartingStream { .. } => 100,
            _ => 50,
        };
        let (inotify_ready, _ipc_ready) = poll_daemon_fds(detector.inotify_fd(), ipc.raw_fd(), wait_ms);
        if inotify_ready {
            detector.drain_events();
            consumers = detector.active_consumers();
            last_consumer_scan = Instant::now();
        }
    }

    info!("Shutting down daemon cleanly...");
    stop_session(&mut session, &mut rx);
    let standby = slates.render(SlateKind::Standby, "DAEMON STOPPED");
    let _ = write_slate(&writer, &standby);
    Ok(())
}

fn write_slate(writer: &Arc<Mutex<V4l2Writer>>, frame: &[u8]) -> Result<()> {
    if let Ok(mut w) = writer.lock() {
        w.write_frame(frame)?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn handle_connect_failure(
    cfg: &Config,
    attempt: u32,
    reason: &str,
    slates: &SlateRenderer,
    current_slate: &mut Vec<u8>,
    writer: &Arc<Mutex<V4l2Writer>>,
    last_slate_push: &mut Instant,
    state: &mut State,
) {
    let max_r = cfg.lifecycle.max_retries;
    if max_r == 0 || attempt < max_r {
        let sub = if max_r > 0 {
            format!("RETRYING ({}/{max_r}): {}", attempt + 1, short_reason(reason))
        } else {
            format!("RETRYING: {}", short_reason(reason))
        };
        *current_slate = slates.render(SlateKind::Connecting, &sub);
        let _ = write_slate(writer, current_slate);
        *last_slate_push = Instant::now();
        *state = State::Connecting {
            attempt,
            next_try_at: Instant::now() + Duration::from_millis(cfg.lifecycle.retry_delay_ms),
            switching: false,
        };
    } else {
        warn!("Max retries ({max_r}) reached: {reason}");
        notify(&cfg.ui, true, "Phone Camera Disconnected", reason);
        let kind = if reason.to_ascii_lowercase().contains("unauthorized") {
            SlateKind::Error
        } else {
            SlateKind::Disconnected
        };
        *current_slate = slates.render(kind, &short_reason(reason));
        let _ = write_slate(writer, current_slate);
        *last_slate_push = Instant::now();
        *state = State::Disconnected;
    }
}

fn enter_standby(
    state: &mut State,
    slates: &SlateRenderer,
    cfg: &Config,
    active_profile: &str,
    current_slate: &mut Vec<u8>,
    writer: &Arc<Mutex<V4l2Writer>>,
) {
    *current_slate = slates.render(
        SlateKind::Standby,
        &format!(
            "PROFILE: {} - {}X{}",
            active_profile, cfg.device.width, cfg.device.height
        ),
    );
    let _ = write_slate(writer, current_slate);
    *state = State::Standby;
}

fn stop_session(
    session: &mut Option<StreamSession>,
    rx: &mut Option<mpsc::Receiver<PipelineEvent>>,
) {
    if let Some(s) = session.take() {
        s.stop();
    }
    *rx = None;
}

fn reload_config(
    path: &Path,
    cfg: &mut Config,
    active_profile: &mut String,
    detector: &mut ConsumerDetector,
    slates: &mut SlateRenderer,
) -> Result<String> {
    let new_cfg = Config::load(path).context("failed reloading config")?;
    let dim_changed =
        new_cfg.device.width != cfg.device.width || new_cfg.device.height != cfg.device.height;
    let dev_changed = new_cfg.device.video_device != cfg.device.video_device;

    detector.update_ignore_list(new_cfg.lifecycle.ignore_processes.clone());
    *slates = SlateRenderer::new(cfg.device.width, cfg.device.height, &new_cfg.ui);
    if !new_cfg.profiles.contains_key(active_profile) {
        *active_profile = new_cfg.default_profile.clone();
    }
    *cfg = new_cfg;

    if dim_changed || dev_changed {
        Ok("Config reloaded (note: device path/resolution changes require daemon restart)".to_string())
    } else {
        Ok("Config reloaded successfully".to_string())
    }
}

fn short_reason(reason: &str) -> String {
    let clean: String = reason
        .chars()
        .map(|c| if c.is_ascii_graphic() || c == ' ' { c } else { ' ' })
        .collect();
    if clean.len() > 48 {
        format!("{}...", &clean[..45])
    } else {
        clean
    }
}

fn notify(ui: &crate::config::UiConfig, is_error: bool, title: &str, body: &str) {
    let should_send = match ui.notifications {
        NotificationMode::Off => false,
        NotificationMode::Errors => is_error,
        NotificationMode::All => true,
    };
    if !should_send {
        return;
    }
    let urgency = if is_error { "normal" } else { "low" };
    let _ = Command::new("notify-send")
        .args(["-a", "scrcpy-v4l2-dynamic", "-u", urgency, title, body])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn poll_daemon_fds(
    inotify_fd: std::os::unix::io::RawFd,
    ipc_fd: std::os::unix::io::RawFd,
    timeout_ms: i32,
) -> (bool, bool) {
    let mut pfds = [
        libc::pollfd {
            fd: inotify_fd,
            events: libc::POLLIN,
            revents: 0,
        },
        libc::pollfd {
            fd: ipc_fd,
            events: libc::POLLIN,
            revents: 0,
        },
    ];
    // SAFETY: polling two valid open file descriptors for readability.
    let rc = unsafe { libc::poll(pfds.as_mut_ptr(), 2, timeout_ms) };
    if rc <= 0 {
        return (false, false);
    }
    (
        (pfds[0].revents & libc::POLLIN) != 0,
        (pfds[1].revents & libc::POLLIN) != 0,
    )
}
