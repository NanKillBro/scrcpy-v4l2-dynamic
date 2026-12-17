use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

pub const APP_NAME: &str = "scrcpy-v4l2-dynamic";
pub const BIN_NAME: &str = "scrcpy-v4l2";

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub default_profile: String,
    pub device: DeviceConfig,
    pub connection: ConnectionConfig,
    pub lifecycle: LifecycleConfig,
    pub performance: PerformanceConfig,
    pub ui: UiConfig,
    pub profiles: BTreeMap<String, CameraProfile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceConfig {
    pub video_device: String,
    pub video_nr: u32,
    pub card_label: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub fit_mode: FitMode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FitMode {
    Contain,
    Cover,
    Stretch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct ConnectionConfig {
    pub mode: ConnectionMode,
    pub device_serial: Option<String>,
    pub wifi_address: Option<String>,
    pub adb_path: String,
    pub scrcpy_path: String,
    pub ffmpeg_path: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionMode {
    Auto,
    Usb,
    Wifi,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct LifecycleConfig {
    pub start_debounce_ms: u64,
    pub stop_cooldown_ms: u64,
    pub max_retries: u32,
    pub retry_delay_ms: u64,
    pub ignore_processes: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PerformanceConfig {
    pub nice: i32,
    pub cpu_affinity: String,
    pub hwaccel: Option<String>,
    pub hwaccel_device: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct UiConfig {
    pub notifications: NotificationMode,
    pub standby_image: Option<String>,
    pub connecting_image: Option<String>,
    pub switching_image: Option<String>,
    pub disconnected_image: Option<String>,
    pub error_image: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NotificationMode {
    Off,
    Errors,
    All,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct CameraProfile {
    pub facing: Option<String>,
    pub camera_id: Option<String>,
    pub camera_size: Option<String>,
    pub camera_fps: Option<u32>,
    pub orientation: Option<u16>,
    pub mirror: bool,
    pub torch: bool,
    pub video_codec: String,
    pub bit_rate: Option<String>,
    pub extra_scrcpy_args: Vec<String>,
}

impl Default for DeviceConfig {
    fn default() -> Self {
        Self {
            video_device: "/dev/video10".to_string(),
            video_nr: 10,
            card_label: "Phone Camera".to_string(),
            width: 1280,
            height: 720,
            fps: 30,
            fit_mode: FitMode::Contain,
        }
    }
}

impl Default for ConnectionConfig {
    fn default() -> Self {
        Self {
            mode: ConnectionMode::Auto,
            device_serial: None,
            wifi_address: None,
            adb_path: "adb".to_string(),
            scrcpy_path: "scrcpy".to_string(),
            ffmpeg_path: "ffmpeg".to_string(),
        }
    }
}

impl Default for LifecycleConfig {
    fn default() -> Self {
        Self {
            start_debounce_ms: 300,
            stop_cooldown_ms: 5000,
            max_retries: 3,
            retry_delay_ms: 2000,
            ignore_processes: Vec::new(),
        }
    }
}

impl Default for PerformanceConfig {
    fn default() -> Self {
        Self {
            nice: 10,
            cpu_affinity: "e-cores".to_string(),
            hwaccel: None,
            hwaccel_device: None,
        }
    }
}

impl Default for UiConfig {
    fn default() -> Self {
        Self {
            notifications: NotificationMode::Errors,
            standby_image: None,
            connecting_image: None,
            switching_image: None,
            disconnected_image: None,
            error_image: None,
        }
    }
}

impl Default for CameraProfile {
    fn default() -> Self {
        Self {
            facing: Some("back".to_string()),
            camera_id: None,
            camera_size: Some("1280x720".to_string()),
            camera_fps: Some(30),
            orientation: None,
            mirror: false,
            torch: false,
            video_codec: "h264".to_string(),
            bit_rate: Some("8M".to_string()),
            extra_scrcpy_args: Vec::new(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        let mut profiles = BTreeMap::new();
        profiles.insert(
            "back".to_string(),
            CameraProfile {
                facing: Some("back".to_string()),
                camera_id: None,
                camera_size: Some("1280x720".to_string()),
                camera_fps: Some(30),
                orientation: None,
                mirror: false,
                torch: false,
                video_codec: "h264".to_string(),
                bit_rate: Some("8M".to_string()),
                extra_scrcpy_args: Vec::new(),
            },
        );
        profiles.insert(
            "front".to_string(),
            CameraProfile {
                facing: Some("front".to_string()),
                camera_id: None,
                camera_size: Some("1280x720".to_string()),
                camera_fps: Some(30),
                orientation: None,
                mirror: true,
                torch: false,
                video_codec: "h264".to_string(),
                bit_rate: Some("8M".to_string()),
                extra_scrcpy_args: Vec::new(),
            },
        );
        Self {
            default_profile: "back".to_string(),
            device: DeviceConfig::default(),
            connection: ConnectionConfig::default(),
            lifecycle: LifecycleConfig::default(),
            performance: PerformanceConfig::default(),
            ui: UiConfig::default(),
            profiles,
        }
    }
}

impl Config {
    pub fn default_config_path() -> PathBuf {
        if let Ok(xdg) = env::var("XDG_CONFIG_HOME") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg).join(APP_NAME).join("config.toml");
            }
        }
        let home = env::var("HOME").unwrap_or_else(|_| ".".to_string());
        PathBuf::from(home)
            .join(".config")
            .join(APP_NAME)
            .join("config.toml")
    }

    pub fn runtime_dir() -> PathBuf {
        if let Ok(xdg) = env::var("XDG_RUNTIME_DIR") {
            if !xdg.trim().is_empty() {
                return PathBuf::from(xdg);
            }
        }
        env::temp_dir()
    }

    pub fn socket_path() -> PathBuf {
        Self::runtime_dir().join(format!("{BIN_NAME}.sock"))
    }

    pub fn load(path: &Path) -> Result<Self> {
        if !path.exists() {
            return Ok(Self::default());
        }
        let raw = fs::read_to_string(path)
            .with_context(|| format!("failed to read config file {}", path.display()))?;
        let mut cfg: Config = toml::from_str(&raw)
            .with_context(|| format!("failed to parse TOML in {}", path.display()))?;
        if cfg.profiles.is_empty() {
            cfg.profiles = Config::default().profiles;
        }
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.device.width == 0 || self.device.height == 0 {
            bail!("device.width and device.height must be > 0");
        }
        if self.device.width % 2 != 0 || self.device.height % 2 != 0 {
            bail!("device.width and device.height must be even numbers for YUV420P");
        }
        if self.device.fps == 0 {
            bail!("device.fps must be > 0");
        }
        if !(-20..=19).contains(&self.performance.nice) {
            bail!("performance.nice must be between -20 and 19");
        }
        if !self.profiles.contains_key(&self.default_profile) {
            bail!(
                "default_profile '{}' is not defined under [profiles.*]",
                self.default_profile
            );
        }
        for (name, p) in &self.profiles {
            if let Some(rot) = p.orientation {
                if !matches!(rot, 0 | 90 | 180 | 270) {
                    bail!("profile '{name}' orientation must be one of 0, 90, 180, 270");
                }
            }
        }
        Ok(())
    }

    pub fn profile(&self, name: &str) -> Option<&CameraProfile> {
        self.profiles.get(name)
    }

    pub fn render_default_toml(&self) -> String {
        format!(
            r#"# scrcpy-v4l2-dynamic configuration
# Reload at runtime with: scrcpy-v4l2 reload

default_profile = "{default_profile}"

[device]
# Virtual V4L2 device created by v4l2loopback
video_device = "{video_device}"
video_nr = {video_nr}
card_label = "{card_label}"
# Fixed virtual webcam output dimensions (must be even for YUV420P)
width = {width}
height = {height}
fps = {fps}
# How incoming camera frames fit the fixed output: "contain" (letterbox), "cover" (crop), "stretch"
fit_mode = "contain"

[connection]
# "auto" (prefer USB, fallback to Wi-Fi), "usb", or "wifi"
mode = "auto"
# Optional: pin a specific ADB device serial (see `adb devices`)
# device_serial = "YOUR_DEVICE_SERIAL"
# Optional: Wi-Fi ADB address used in "auto" fallback or "wifi" mode
# wifi_address = "192.168.1.50:5555"
adb_path = "adb"
scrcpy_path = "scrcpy"
ffmpeg_path = "ffmpeg"

[lifecycle]
# Ignore brief webcam probes (Chrome/PipeWire enumeration) shorter than this
start_debounce_ms = 300
# Keep scrcpy warm briefly after apps close so switching apps feels instant
stop_cooldown_ms = 5000
# Number of reconnect attempts while an app is reading (0 = unlimited)
max_retries = 3
retry_delay_ms = 2000
# Optional process names to ignore when detecting active camera consumers
ignore_processes = []

[performance]
# Higher nice (0..19) lowers CPU priority so gaming/apps take precedence
nice = 10
# CPU affinity: "e-cores" (auto-detect Intel E-cores with fallback), "all", or explicit list like "8-15"
cpu_affinity = "e-cores"
# Optional FFmpeg hardware decoder (e.g. "vaapi", "cuda") and device (e.g. "/dev/dri/renderD128")
# Note: Software H.264 decode on E-cores is typically fastest for V4L2 YUV420P output.
# hwaccel = "vaapi"
# hwaccel_device = "/dev/dri/renderD128"

[ui]
# Desktop notifications via notify-send: "off", "errors", or "all"
notifications = "errors"
# Optional custom PNG/JPG status slate overrides
# standby_image = "/path/to/standby.png"
# connecting_image = "/path/to/connecting.png"
# switching_image = "/path/to/switching.png"
# disconnected_image = "/path/to/disconnected.png"
# error_image = "/path/to/error.png"

[profiles.back]
facing = "back"
# camera_id = "0"
camera_size = "1280x720"
camera_fps = 30
# orientation = 0
mirror = false
torch = false
video_codec = "h264"
bit_rate = "8M"
extra_scrcpy_args = []

[profiles.front]
facing = "front"
# camera_id = "1"
camera_size = "1280x720"
camera_fps = 30
# orientation = 0
mirror = true
torch = false
video_codec = "h264"
bit_rate = "8M"
extra_scrcpy_args = []
"#,
            default_profile = self.default_profile,
            video_device = self.device.video_device,
            video_nr = self.device.video_nr,
            card_label = self.device.card_label,
            width = self.device.width,
            height = self.device.height,
            fps = self.device.fps,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrip_and_valid() {
        let cfg = Config::default();
        cfg.validate().unwrap();
        let toml_str = cfg.render_default_toml();
        let parsed: Config = toml::from_str(&toml_str).unwrap();
        parsed.validate().unwrap();
        assert_eq!(parsed.default_profile, "back");
        assert!(parsed.profiles.contains_key("front"));
        assert_eq!(parsed.performance.cpu_affinity, "e-cores");
        assert_eq!(parsed.performance.nice, 10);
    }

    #[test]
    fn rejects_odd_dimensions() {
        let mut cfg = Config::default();
        cfg.device.width = 1281;
        assert!(cfg.validate().is_err());
    }
}
