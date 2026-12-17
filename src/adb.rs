use crate::config::{ConnectionConfig, ConnectionMode};
use anyhow::{bail, Context, Result};
use log::{debug, info};
use std::process::Command;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub is_usb: bool,
    pub model: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ResolvedTarget {
    pub serial: String,
    pub transport: &'static str,
    pub model: Option<String>,
}

pub fn parse_adb_devices(output: &str) -> Vec<AdbDevice> {
    let mut devices = Vec::new();
    for line in output.lines() {
        let line = line.trim();
        if line.is_empty()
            || line.starts_with("List of devices")
            || line.starts_with('*')
        {
            continue;
        }
        let mut parts = line.split_whitespace();
        let Some(serial) = parts.next() else { continue };
        let Some(state) = parts.next() else { continue };

        let mut has_usb_token = false;
        let mut model = None;
        for tok in parts {
            if tok.starts_with("usb:") {
                has_usb_token = true;
            } else if let Some(m) = tok.strip_prefix("model:") {
                model = Some(m.to_string());
            }
        }
        // Wi-Fi/TCP targets contain ':' (e.g. 192.168.1.5:5555) or mDNS _adb-tls-connect._tcp
        let looks_network = serial.contains(':') || serial.contains("._tcp");
        let is_usb = has_usb_token || !looks_network;

        devices.push(AdbDevice {
            serial: serial.to_string(),
            state: state.to_string(),
            is_usb,
            model,
        });
    }
    devices
}

pub fn list_devices(adb_path: &str) -> Result<Vec<AdbDevice>> {
    let out = Command::new(adb_path)
        .args(["devices", "-l"])
        .output()
        .with_context(|| format!("failed to run `{adb_path} devices -l`"))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!("adb devices failed: {}", stderr.trim());
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    Ok(parse_adb_devices(&stdout))
}

fn try_adb_connect(adb_path: &str, addr: &str) -> Result<()> {
    info!("Attempting Wi-Fi ADB connect to {addr}");
    let out = Command::new(adb_path)
        .args(["connect", addr])
        .output()
        .with_context(|| format!("failed to run `{adb_path} connect {addr}`"))?;
    let stdout = String::from_utf8_lossy(&out.stdout);
    debug!("adb connect {addr}: {}", stdout.trim());
    if !out.status.success()
        || stdout.contains("cannot connect")
        || stdout.contains("failed to connect")
        || stdout.contains("unable to connect")
    {
        bail!("adb connect {addr} failed: {}", stdout.trim());
    }
    Ok(())
}

pub fn resolve_target(cfg: &ConnectionConfig) -> Result<ResolvedTarget> {
    let devices = list_devices(&cfg.adb_path)?;

    if let Some(serial) = cfg.device_serial.as_deref().filter(|s| !s.is_empty()) {
        if let Some(dev) = devices.iter().find(|d| d.serial == serial) {
            return validate_device_state(dev);
        }
        // If configured serial looks like a Wi-Fi address and wifi is allowed, try connecting
        if cfg.mode != ConnectionMode::Usb && serial.contains(':') {
            let _ = try_adb_connect(&cfg.adb_path, serial);
            let refreshed = list_devices(&cfg.adb_path)?;
            if let Some(dev) = refreshed.iter().find(|d| d.serial == serial) {
                return validate_device_state(dev);
            }
        }
        bail!("Phone '{serial}' not found");
    }

    match cfg.mode {
        ConnectionMode::Usb => pick_usb(&devices),
        ConnectionMode::Wifi => pick_or_connect_wifi(cfg, &devices),
        ConnectionMode::Auto => {
            if let Ok(target) = pick_usb(&devices) {
                return Ok(target);
            }
            if let Ok(target) = pick_or_connect_wifi(cfg, &devices) {
                return Ok(target);
            }
            diagnose_unavailable(&devices)
        }
    }
}

fn pick_usb(devices: &[AdbDevice]) -> Result<ResolvedTarget> {
    if let Some(dev) = devices.iter().find(|d| d.is_usb && d.state == "device") {
        return Ok(ResolvedTarget {
            serial: dev.serial.clone(),
            transport: "usb",
            model: dev.model.clone(),
        });
    }
    if let Some(dev) = devices.iter().find(|d| d.is_usb) {
        return validate_device_state(dev);
    }
    bail!("No USB phone detected")
}

fn pick_or_connect_wifi(cfg: &ConnectionConfig, devices: &[AdbDevice]) -> Result<ResolvedTarget> {
    if let Some(addr) = cfg.wifi_address.as_deref().filter(|s| !s.is_empty()) {
        if let Some(dev) = devices.iter().find(|d| d.serial == addr && d.state == "device") {
            return Ok(ResolvedTarget {
                serial: dev.serial.clone(),
                transport: "wifi",
                model: dev.model.clone(),
            });
        }
        try_adb_connect(&cfg.adb_path, addr)?;
        let refreshed = list_devices(&cfg.adb_path)?;
        if let Some(dev) = refreshed.iter().find(|d| d.serial == addr) {
            return validate_device_state(dev);
        }
    }
    if let Some(dev) = devices.iter().find(|d| !d.is_usb && d.state == "device") {
        return Ok(ResolvedTarget {
            serial: dev.serial.clone(),
            transport: "wifi",
            model: dev.model.clone(),
        });
    }
    bail!("No Wi-Fi phone detected")
}

fn validate_device_state(dev: &AdbDevice) -> Result<ResolvedTarget> {
    match dev.state.as_str() {
        "device" => Ok(ResolvedTarget {
            serial: dev.serial.clone(),
            transport: if dev.is_usb { "usb" } else { "wifi" },
            model: dev.model.clone(),
        }),
        "unauthorized" => bail!("Phone unauthorized — accept USB debugging prompt"),
        "offline" => bail!("Phone is offline — reconnect cable or toggle USB debugging"),
        other => bail!("Phone '{}' is in state '{}'", dev.serial, other),
    }
}

fn diagnose_unavailable(devices: &[AdbDevice]) -> Result<ResolvedTarget> {
    if let Some(dev) = devices.iter().find(|d| d.state == "unauthorized") {
        return validate_device_state(dev);
    }
    if let Some(dev) = devices.iter().find(|d| d.state == "offline") {
        return validate_device_state(dev);
    }
    bail!("No phone detected — plug in USB or configure wifi_address")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_usb_and_wifi_adb_devices() {
        let sample = "\
List of devices attached
* daemon not running; starting now at tcp:5037
DEVICE123456           device usb:3-2.1.1 product:example_prod model:Example_Phone device:example transport_id:11
192.168.1.50:5555      device product:example_prod model:Example_Phone transport_id:12
ABCDEF123              unauthorized usb:1-2
";
        let devs = parse_adb_devices(sample);
        assert_eq!(devs.len(), 3);
        assert!(devs[0].is_usb);
        assert_eq!(devs[0].model.as_deref(), Some("Example_Phone"));
        assert!(!devs[1].is_usb);
        assert_eq!(devs[2].state, "unauthorized");
    }
}
