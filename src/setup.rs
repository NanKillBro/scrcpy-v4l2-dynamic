use crate::config::{Config, APP_NAME, BIN_NAME};
use anyhow::{bail, Context, Result};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::thread;
use std::time::Duration;

const MODULES_LOAD_PATH: &str = "/etc/modules-load.d/scrcpy-v4l2-dynamic.conf";
const MODPROBE_PATH: &str = "/etc/modprobe.d/scrcpy-v4l2-dynamic.conf";

pub struct SetupOptions {
    pub video_nr: Option<u32>,
    pub card_label: Option<String>,
    pub obs_compat: Option<bool>,
    pub config_path: PathBuf,
    pub dry_run: bool,
    pub yes: bool,
    pub no_systemd: bool,
    pub force_config: bool,
}

pub struct UninstallOptions {
    pub config_path: PathBuf,
    pub remove_config: bool,
    pub remove_system: bool,
    pub dry_run: bool,
    pub yes: bool,
}

pub fn run_setup(opts: SetupOptions) -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        bail!(
            "Do not run `{BIN_NAME} setup` as root (with sudo). Run it as your regular user; it will invoke sudo automatically only for the v4l2loopback kernel module steps."
        );
    }

    println!("==> Checking runtime dependencies...");
    check_binary("scrcpy")?;
    check_binary("adb")?;
    check_binary("ffmpeg")?;
    check_v4l2loopback_module()?;

    let mut cfg = if opts.config_path.exists() {
        Config::load(&opts.config_path)?
    } else {
        Config::default()
    };

    if let Some(nr) = opts.video_nr {
        cfg.device.video_nr = nr;
        cfg.device.video_device = format!("/dev/video{nr}");
    }
    if let Some(label) = opts.card_label {
        cfg.device.card_label = label;
    }

    let enable_obs_compat = match opts.obs_compat {
        Some(v) => v,
        None => detect_obs_installed(),
    };

    let clean_label = cfg.device.card_label.replace('"', "");
    let modules_content = "v4l2loopback\n";
    let (modprobe_content, required_devs, load_desc) = if enable_obs_compat {
        let obs_nr = cfg.device.video_nr + 1;
        let line = format!(
            "options v4l2loopback devices=2 video_nr={},{} card_label=\"{},OBS Virtual Camera\" exclusive_caps=1,1 max_buffers=2\n",
            cfg.device.video_nr, obs_nr, clean_label
        );
        let devs = vec![
            PathBuf::from(&cfg.device.video_device),
            PathBuf::from(format!("/dev/video{obs_nr}")),
        ];
        let desc = format!(
            "/dev/video{} ('{}') + /dev/video{} ('OBS Virtual Camera')",
            cfg.device.video_nr, clean_label, obs_nr
        );
        (line, devs, desc)
    } else {
        let line = format!(
            "options v4l2loopback video_nr={} card_label=\"{}\" exclusive_caps=1 max_buffers=2\n",
            cfg.device.video_nr, clean_label
        );
        let devs = vec![PathBuf::from(&cfg.device.video_device)];
        let desc = format!("/dev/video{} ('{}')", cfg.device.video_nr, clean_label);
        (line, devs, desc)
    };

    if enable_obs_compat {
        println!("  [ok] OBS Studio detected/enabled: reserving extra loopback device for OBS Virtual Camera");
    }

    // Check for pre-existing third-party v4l2loopback modprobe configs (e.g. OBS)
    let existing_conflicts = find_existing_v4l2loopback_configs();
    if !existing_conflicts.is_empty() {
        println!(
            "WARNING: Found existing v4l2loopback modprobe config(s): {}",
            existing_conflicts.join(", ")
        );
        println!("         Make sure their video_nr does not collide with /dev/video{}.", cfg.device.video_nr);
    }

    let unit_path = user_systemd_unit_path();
    let exe_path = env::current_exe().unwrap_or_else(|_| PathBuf::from(format!("/usr/bin/{BIN_NAME}")));
    let unit_content = render_systemd_unit(&exe_path, &opts.config_path);

    println!("\nPlanned actions:");
    println!("  1. [root] Write {MODULES_LOAD_PATH}");
    println!("  2. [root] Write {MODPROBE_PATH}");
    println!("  3. [root] Load v4l2loopback kernel module ({load_desc})");
    if !opts.config_path.exists() || opts.force_config {
        println!("  4. [user] Write config {}", opts.config_path.display());
    } else {
        println!("  4. [user] Keep existing config {}", opts.config_path.display());
    }
    if !opts.no_systemd {
        println!("  5. [user] Install & enable {}", unit_path.display());
    }

    if opts.dry_run {
        println!("\n--dry-run specified; no changes were made.");
        println!("\n--- {MODPROBE_PATH} ---\n{modprobe_content}");
        println!("--- {} ---\n{unit_content}", unit_path.display());
        return Ok(());
    }

    if !opts.yes && !confirm("Proceed with setup (will invoke sudo for v4l2loopback)? [y/N] ")? {
        println!("Aborted.");
        return Ok(());
    }

    // Write user config first
    if !opts.config_path.exists() || opts.force_config {
        if let Some(parent) = opts.config_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&opts.config_path, cfg.render_default_toml())
            .with_context(|| format!("failed to write {}", opts.config_path.display()))?;
        println!("Wrote {}", opts.config_path.display());
    }

    // Root setup via sudo
    sudo_write_file(MODULES_LOAD_PATH, modules_content)?;
    sudo_write_file(MODPROBE_PATH, &modprobe_content)?;

    let missing_dev = required_devs.iter().any(|p| !p.exists());
    if missing_dev {
        // `modprobe v4l2loopback` is a silent no-op if the module is already loaded
        // (for example, loaded earlier by OBS Studio on a different /dev/videoN).
        if Path::new("/sys/module/v4l2loopback").exists() {
            println!("v4l2loopback is already loaded without the requested device(s); reloading module...");
            let _ = Command::new("systemctl")
                .args(["--user", "stop", &format!("{APP_NAME}.service")])
                .status();
            let unload = Command::new("sudo")
                .args(["modprobe", "-r", "v4l2loopback"])
                .status()
                .context("failed to run sudo modprobe -r v4l2loopback")?;
            if !unload.success() {
                bail!(
                    "could not unload already-loaded v4l2loopback module (another app such as OBS Studio or a browser is likely using a virtual camera). Close apps using virtual cameras and re-run `{BIN_NAME} setup`, or reboot — boot persistence in {MODPROBE_PATH} has already been written."
                );
            }
        }

        let status = Command::new("sudo")
            .args(["modprobe", "v4l2loopback"])
            .status()
            .context("failed to run sudo modprobe v4l2loopback")?;
        if !status.success() {
            bail!(
                "modprobe v4l2loopback failed. Check `dmesg | grep v4l2loopback` and {MODPROBE_PATH}."
            );
        }

        // Wait briefly for udev to create device nodes and apply seat ACLs
        for _ in 0..40 {
            if required_devs.iter().all(|p| p.exists()) {
                break;
            }
            thread::sleep(Duration::from_millis(50));
        }

        let still_missing: Vec<String> = required_devs
            .iter()
            .filter(|p| !p.exists())
            .map(|p| p.display().to_string())
            .collect();
        if !still_missing.is_empty() {
            bail!(
                "v4l2loopback loaded, but expected device(s) did not appear: {}. Check `dmesg | grep v4l2loopback` and any conflicting files in /etc/modprobe.d/.",
                still_missing.join(", ")
            );
        }
        println!("Loaded v4l2loopback ({load_desc})");
    }

    if !opts.no_systemd {
        if let Some(parent) = unit_path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&unit_path, &unit_content)
            .with_context(|| format!("failed to write {}", unit_path.display()))?;
        println!("Installed {}", unit_path.display());

        let service = format!("{APP_NAME}.service");
        run_systemctl_user(&["daemon-reload"])?;
        let _ = Command::new("systemctl")
            .args(["--user", "reset-failed", &service])
            .status();
        run_systemctl_user(&["enable", &service])?;
        run_systemctl_user(&["restart", &service])?;

        thread::sleep(Duration::from_millis(300));
        let active = Command::new("systemctl")
            .args(["--user", "is-active", "--quiet", &service])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !active {
            bail!(
                "{service} failed to stay running after startup. Check logs with:\n  journalctl --user -u {APP_NAME} -n 20 --no-pager"
            );
        }
        println!("Enabled and started {service}");
    }

    println!("\nSetup complete! Check live status with: {BIN_NAME} status");
    Ok(())
}

pub fn run_uninstall(opts: UninstallOptions) -> Result<()> {
    if unsafe { libc::geteuid() } == 0 {
        bail!(
            "Do not run `{BIN_NAME} uninstall` as root (with sudo). Run it as your regular user; it will invoke sudo automatically if --remove-system is used."
        );
    }

    let unit_path = user_systemd_unit_path();
    println!("Planned uninstall actions:");
    println!("  1. [user] Stop, disable, and remove {}", unit_path.display());
    if opts.remove_system {
        println!("  2. [root] Remove {MODULES_LOAD_PATH} and {MODPROBE_PATH}");
    }
    if opts.remove_config {
        println!("  3. [user] Remove {}", opts.config_path.display());
    }

    if opts.dry_run {
        println!("\n--dry-run specified; no changes were made.");
        return Ok(());
    }

    if !opts.yes && !confirm("Proceed with uninstall? [y/N] ")? {
        println!("Aborted.");
        return Ok(());
    }

    let _ = run_systemctl_user(&["disable", "--now", &format!("{APP_NAME}.service")]);
    if unit_path.exists() {
        fs::remove_file(&unit_path)?;
        let _ = run_systemctl_user(&["daemon-reload"]);
        println!("Removed {}", unit_path.display());
    }

    if opts.remove_system {
        for p in [MODULES_LOAD_PATH, MODPROBE_PATH] {
            if Path::new(p).exists() {
                let status = Command::new("sudo").args(["rm", "-f", p]).status()?;
                if status.success() {
                    println!("Removed {p}");
                }
            }
        }
    }

    if opts.remove_config && opts.config_path.exists() {
        fs::remove_file(&opts.config_path)?;
        println!("Removed {}", opts.config_path.display());
    }

    println!("Uninstall complete.");
    Ok(())
}

fn check_binary(name: &str) -> Result<()> {
    let ok = Command::new("which")
        .arg(name)
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        bail!("Required dependency '{name}' not found in PATH. Please install it first.");
    }
    println!("  [ok] {name}");
    Ok(())
}

fn check_v4l2loopback_module() -> Result<()> {
    let ok = Command::new("modinfo")
        .arg("v4l2loopback")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !ok {
        bail!("Kernel module 'v4l2loopback' not found. Install v4l2loopback-dkms (or your distro's v4l2loopback package).");
    }
    println!("  [ok] v4l2loopback kernel module");
    Ok(())
}

fn detect_obs_installed() -> bool {
    if Command::new("which")
        .arg("obs")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
    {
        return true;
    }
    if Path::new("/usr/lib/obs-modules/core/linux-v4l2.so").exists()
        || Path::new("/usr/lib/obs-plugins/linux-v4l2.so").exists()
    {
        return true;
    }
    Command::new("flatpak")
        .args(["info", "com.obsproject.Studio"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn find_existing_v4l2loopback_configs() -> Vec<String> {
    let mut hits = Vec::new();
    for dir in ["/etc/modprobe.d", "/usr/lib/modprobe.d", "/run/modprobe.d"] {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("conf") {
                continue;
            }
            if path.to_string_lossy() == MODPROBE_PATH {
                continue;
            }
            if let Ok(text) = fs::read_to_string(&path) {
                if text.contains("v4l2loopback") {
                    hits.push(path.display().to_string());
                }
            }
        }
    }
    hits
}

fn sudo_write_file(dest: &str, content: &str) -> Result<()> {
    // Back up existing file if present before overwriting
    if Path::new(dest).exists() {
        let bak = format!("{dest}.bak");
        let _ = Command::new("sudo").args(["cp", "-a", dest, &bak]).status();
    }
    let mut child = Command::new("sudo")
        .args(["tee", dest])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("failed to invoke sudo tee {dest}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(content.as_bytes())?;
    }
    let status = child.wait()?;
    if !status.success() {
        bail!("failed writing {dest} via sudo");
    }
    println!("Wrote {dest}");
    Ok(())
}

fn user_systemd_unit_path() -> PathBuf {
    let base = env::var("XDG_CONFIG_HOME")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env::var("HOME").unwrap_or_else(|_| ".".to_string())).join(".config")
        });
    base.join("systemd")
        .join("user")
        .join(format!("{APP_NAME}.service"))
}

pub fn render_systemd_unit(bin_path: &Path, config_path: &Path) -> String {
    format!(
        r#"[Unit]
Description=Dynamic on-demand scrcpy V4L2 virtual camera daemon
After=default.target pipewire.service wireplumber.service

[Service]
Type=simple
ExecStart={bin} daemon --config {cfg}
ExecReload=/bin/kill -HUP $MAINPID
Restart=on-failure
RestartSec=2
Environment=RUST_LOG=info

[Install]
WantedBy=default.target
"#,
        bin = bin_path.display(),
        cfg = config_path.display()
    )
}

fn run_systemctl_user(args: &[&str]) -> Result<()> {
    let status = Command::new("systemctl")
        .arg("--user")
        .args(args)
        .status()
        .with_context(|| format!("failed to run systemctl --user {}", args.join(" ")))?;
    if !status.success() {
        bail!("systemctl --user {} failed", args.join(" "));
    }
    Ok(())
}

fn confirm(prompt: &str) -> Result<bool> {
    print!("{prompt}");
    io::stdout().flush()?;
    let mut input = String::new();
    io::stdin().read_line(&mut input)?;
    let ans = input.trim().to_ascii_lowercase();
    Ok(ans == "y" || ans == "yes")
}
