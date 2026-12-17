use anyhow::{bail, Context, Result};
use std::ffi::CString;
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::os::unix::io::RawFd;
use std::path::Path;

#[derive(Debug, Clone)]
pub struct ConsumerInfo {
    pub pid: u32,
    pub comm: String,
}

pub struct ConsumerDetector {
    target_rdev: u64,
    inotify_fd: RawFd,
    self_pid: u32,
    ignore_processes: Vec<String>,
}

impl ConsumerDetector {
    pub fn new(device_path: &Path, ignore_processes: Vec<String>) -> Result<Self> {
        let meta = fs::metadata(device_path)
            .with_context(|| format!("failed to stat {}", device_path.display()))?;
        let target_rdev = meta.rdev();

        // SAFETY: standard Linux inotify_init1 syscall with non-blocking + CLOEXEC flags.
        let inotify_fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if inotify_fd < 0 {
            bail!(
                "inotify_init1 failed: {}",
                std::io::Error::last_os_error()
            );
        }

        let c_path = CString::new(device_path.to_string_lossy().as_bytes())
            .context("device path contains interior NUL")?;
        let mask = libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE;
        // SAFETY: valid inotify_fd and NUL-terminated path string.
        let wd = unsafe { libc::inotify_add_watch(inotify_fd, c_path.as_ptr(), mask) };
        if wd < 0 {
            let err = std::io::Error::last_os_error();
            unsafe { libc::close(inotify_fd) };
            bail!(
                "inotify_add_watch failed on {}: {err}",
                device_path.display()
            );
        }

        Ok(Self {
            target_rdev,
            inotify_fd,
            self_pid: std::process::id(),
            ignore_processes,
        })
    }

    pub fn update_ignore_list(&mut self, ignore_processes: Vec<String>) {
        self.ignore_processes = ignore_processes;
    }

    pub fn drain_events(&self) {
        let mut buf = [0u8; 4096];
        loop {
            // SAFETY: non-blocking read into stack buffer from open inotify_fd.
            let n = unsafe {
                libc::read(
                    self.inotify_fd,
                    buf.as_mut_ptr() as *mut libc::c_void,
                    buf.len(),
                )
            };
            if n <= 0 {
                break;
            }
        }
    }

    /// Scans `/proc/<pid>/fd` for external processes currently holding `/dev/videoN` open.
    pub fn active_consumers(&self) -> Vec<ConsumerInfo> {
        let mut found = Vec::new();
        let Ok(proc_entries) = fs::read_dir("/proc") else {
            return found;
        };

        for entry in proc_entries.flatten() {
            let fname = entry.file_name();
            let Some(pid_str) = fname.to_str() else { continue };
            let Ok(pid) = pid_str.parse::<u32>() else { continue };
            if pid == self.self_pid {
                continue;
            }

            let fd_dir = entry.path().join("fd");
            let Ok(fds) = fs::read_dir(&fd_dir) else { continue };

            let mut matched = false;
            for fd_entry in fds.flatten() {
                // Fast-path: check symlink target before issuing stat(), skipping sockets/pipes/regular files.
                let Ok(target) = fs::read_link(fd_entry.path()) else {
                    continue;
                };
                let target_s = target.to_string_lossy();
                if !target_s.starts_with("/dev/video") && !target_s.starts_with("/dev/v4l") {
                    continue;
                }
                if let Ok(meta) = fs::metadata(fd_entry.path()) {
                    if meta.rdev() == self.target_rdev && (meta.mode() & libc::S_IFMT) == libc::S_IFCHR {
                        matched = true;
                        break;
                    }
                }
            }

            if matched {
                let comm = fs::read_to_string(entry.path().join("comm"))
                    .map(|s| s.trim().to_string())
                    .unwrap_or_else(|_| format!("pid-{pid}"));
                if self.ignore_processes.iter().any(|ig| ig == &comm) {
                    continue;
                }
                found.push(ConsumerInfo { pid, comm });
            }
        }

        found
    }

    pub fn inotify_fd(&self) -> RawFd {
        self.inotify_fd
    }
}

impl Drop for ConsumerDetector {
    fn drop(&mut self) {
        // SAFETY: closes owned inotify descriptor once on drop.
        unsafe {
            libc::close(self.inotify_fd);
        }
    }
}
