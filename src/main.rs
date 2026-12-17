mod adb;
mod config;
mod daemon;
mod detector;
mod ipc;
mod perf;
mod pipeline;
mod setup;
mod slate;
mod v4l2;

use anyhow::{bail, Result};
use clap::{Parser, Subcommand};
use config::Config;
use ipc::{IpcRequest, IpcResponse};
use std::fs;
use std::path::PathBuf;
use std::process::Command;

#[derive(Parser)]
#[command(
    name = "scrcpy-v4l2",
    version,
    about = "Dynamic on-demand Android phone virtual camera daemon for Linux (scrcpy + v4l2loopback)"
)]
struct Cli {
    /// Path to config.toml (defaults to $XDG_CONFIG_HOME/scrcpy-v4l2-dynamic/config.toml)
    #[arg(long, global = true)]
    config: Option<PathBuf>,

    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Run the persistent V4L2 virtual camera daemon
    Daemon,

    /// One-time setup: configure v4l2loopback persistence, default config, and systemd user service
    Setup {
        /// Virtual video device number (e.g. 10 -> /dev/video10)
        #[arg(long)]
        video_nr: Option<u32>,
        /// Virtual camera display name shown in apps
        #[arg(long)]
        card_label: Option<String>,
        /// Reserve an extra v4l2loopback device for OBS Virtual Camera (auto-detected by default)
        #[arg(long, conflicts_with = "no_obs_compat")]
        obs_compat: bool,
        /// Do not reserve an extra v4l2loopback device for OBS Virtual Camera
        #[arg(long, conflicts_with = "obs_compat")]
        no_obs_compat: bool,
        /// Preview actions without modifying the system
        #[arg(long)]
        dry_run: bool,
        /// Skip interactive confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
        /// Do not install or enable the systemd --user service
        #[arg(long)]
        no_systemd: bool,
        /// Overwrite existing config.toml with defaults
        #[arg(long)]
        force_config: bool,
    },

    /// Remove systemd service (and optionally system modprobe files and config)
    Uninstall {
        /// Also remove /etc/modules-load.d and /etc/modprobe.d entries (uses sudo)
        #[arg(long)]
        remove_system: bool,
        /// Also remove user config.toml
        #[arg(long)]
        remove_config: bool,
        /// Preview actions without modifying the system
        #[arg(long)]
        dry_run: bool,
        /// Skip confirmation prompt
        #[arg(short = 'y', long)]
        yes: bool,
    },

    /// Query live status from the running daemon
    Status {
        /// Output raw JSON
        #[arg(long)]
        json: bool,
    },

    /// Hot-switch active camera profile (e.g. `back`, `front`) without dropping connected apps
    Switch {
        /// Profile name defined under [profiles.<name>] in config.toml
        profile: String,
    },

    /// Reload config.toml on the running daemon
    Reload,

    /// Reset retry counter and reconnect immediately if an app is currently reading the camera
    Retry,

    /// List cameras available on the connected Android phone via scrcpy
    ListCameras,

    /// Inspect or initialize config.toml
    Config {
        /// Print resolved config file path
        #[arg(long)]
        path: bool,
        /// Create default config.toml if missing
        #[arg(long)]
        init: bool,
        /// Print current effective configuration
        #[arg(long)]
        show: bool,
    },
}

fn main() -> Result<()> {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info"))
        .format_timestamp_secs()
        .init();

    let cli = Cli::parse();
    let config_path = cli.config.unwrap_or_else(Config::default_config_path);

    match cli.command {
        Commands::Daemon => daemon::run(&config_path),

        Commands::Setup {
            video_nr,
            card_label,
            obs_compat,
            no_obs_compat,
            dry_run,
            yes,
            no_systemd,
            force_config,
        } => setup::run_setup(setup::SetupOptions {
            video_nr,
            card_label,
            obs_compat: if obs_compat {
                Some(true)
            } else if no_obs_compat {
                Some(false)
            } else {
                None
            },
            config_path,
            dry_run,
            yes,
            no_systemd,
            force_config,
        }),

        Commands::Uninstall {
            remove_system,
            remove_config,
            dry_run,
            yes,
        } => setup::run_uninstall(setup::UninstallOptions {
            config_path,
            remove_config,
            remove_system,
            dry_run,
            yes,
        }),

        Commands::Status { json } => {
            let resp = ipc::send_request(&IpcRequest::Status)?;
            match resp {
                IpcResponse::Status(s) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&s)?);
                    } else {
                        println!("State:          {}", s.state);
                        println!("Device:         {} ({})", s.video_device, s.resolution);
                        println!(
                            "Active profile: {} (available: {})",
                            s.active_profile,
                            s.available_profiles.join(", ")
                        );
                        println!(
                            "Phone target:   {}",
                            s.phone_target.as_deref().unwrap_or("none")
                        );
                        println!(
                            "Active apps:    {}",
                            if s.readers.is_empty() {
                                "none".to_string()
                            } else {
                                s.readers.join(", ")
                            }
                        );
                        println!(
                            "Performance:    nice={}, affinity={}",
                            s.nice
                                .map(|n| n.to_string())
                                .unwrap_or_else(|| "default".to_string()),
                            s.cpu_affinity
                        );
                        println!(
                            "Uptime/Frames:  {}s / {} frames",
                            s.uptime_secs, s.frames_streamed
                        );
                        if let Some(err) = s.last_error {
                            println!("Last error:     {err}");
                        }
                    }
                    Ok(())
                }
                IpcResponse::Error { message } => bail!("{message}"),
                IpcResponse::Ok { message } => {
                    println!("{message}");
                    Ok(())
                }
            }
        }

        Commands::Switch { profile } => {
            handle_simple_ipc(ipc::send_request(&IpcRequest::Switch { profile })?)
        }

        Commands::Reload => handle_simple_ipc(ipc::send_request(&IpcRequest::Reload)?),

        Commands::Retry => handle_simple_ipc(ipc::send_request(&IpcRequest::Retry)?),

        Commands::ListCameras => {
            let cfg = Config::load(&config_path)?;
            let target = adb::resolve_target(&cfg.connection)?;
            println!(
                "Querying cameras on {} ({}, {})...\n",
                target.model.as_deref().unwrap_or("Android device"),
                target.transport,
                target.serial
            );
            let status = Command::new(&cfg.connection.scrcpy_path)
                .args(["--serial", &target.serial, "--list-cameras"])
                .status()?;
            if !status.success() {
                bail!("scrcpy --list-cameras failed");
            }
            Ok(())
        }

        Commands::Config { path, init, show } => {
            if path {
                println!("{}", config_path.display());
            }
            if init {
                if config_path.exists() {
                    println!("Config already exists at {}", config_path.display());
                } else {
                    if let Some(parent) = config_path.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::write(&config_path, Config::default().render_default_toml())?;
                    println!("Created default config at {}", config_path.display());
                }
            }
            if show || (!path && !init) {
                let cfg = Config::load(&config_path)?;
                println!("{}", toml::to_string_pretty(&cfg)?);
            }
            Ok(())
        }
    }
}

fn handle_simple_ipc(resp: IpcResponse) -> Result<()> {
    match resp {
        IpcResponse::Ok { message } => {
            println!("{message}");
            Ok(())
        }
        IpcResponse::Error { message } => bail!("{message}"),
        IpcResponse::Status(_) => Ok(()),
    }
}
