# scrcpy-v4l2-dynamic

An always-visible, on-demand Linux virtual webcam daemon backed by your Android phone (`scrcpy` + `v4l2loopback`).

Instead of manually loading `v4l2loopback` and running `scrcpy` every time you join a call, **`scrcpy-v4l2`** keeps a persistent virtual camera visible in every Linux app (Chrome, Discord, Zoom, OBS, Firefox, PipeWire/Flatpak apps) at **~0% idle CPU**, automatically wakes your phone camera when an app opens it, and turns it off when apps close.

## Features

- **Always visible (`exclusive_caps=1`):** Holds `/dev/videoN` open permanently so Chromium/Electron/Discord/Zoom always detect the webcam without disappearing.
- **On-demand power saving:** Watches `/dev/videoN` via Linux `inotify` + `/proc` FD verification with configurable start debounce (ignores quick webcam enumeration probes) and stop cooldown (keeps camera warm briefly when switching apps).
- **Zero re-encoding, low overhead:** Uses `scrcpy` in pass-through mode (`--no-audio --no-window --record-format=mkv`) with a single `ffmpeg` decode into the persistent V4L2 FD.
- **Built-in status slates:** Seamlessly displays `Camera Standby`, `Connecting...`, `Switching Camera...`, `Phone Disconnected`, or `Camera Error` right in the webcam feed (plus optional custom PNG/JPG image overrides).
- **Live camera profile hot-switching:** Switch between `[profiles.back]`, `[profiles.front]`, or custom profiles (`scrcpy-v4l2 switch front`) without disconnecting active calls.
- **Intel Hybrid E-core offloading & `nice` priority:** Automatically pins the daemon, `scrcpy`, and `ffmpeg` to efficiency cores (`/sys/devices/cpu_atom/cpus`) and raises `nice` priority so background streaming never steals P-cores from games or workloads.
- **Auto USB → Wi-Fi fallback:** Prefers USB when plugged in, falls back to configured Wi-Fi ADB (`wifi_address`), and supports pinning a specific `device_serial`.

## Prerequisites

- Linux with `v4l2loopback` kernel module (`v4l2loopback-dkms` on Arch/Debian/Ubuntu, `v4l2loopback` on Fedora)
- `scrcpy` (v2.2+ with `--video-source=camera` support)
- `adb` (`android-tools`)
- `ffmpeg`
- Optional: `notify-send` (`libnotify`) for desktop notifications
- Android 12+ phone with USB Debugging enabled

## Installation

### From Source (Any Linux Distro)

```bash
git clone https://github.com/NanKillBro/scrcpy-v4l2-dynamic
cd scrcpy-v4l2-dynamic
./install.sh
```

### Arch Linux (PKGBUILD)

```bash
cd packaging
makepkg -si
```

## Quick Start

1. Run the one-time setup (configures `/etc/modules-load.d` & `/etc/modprobe.d` for `v4l2loopback`, automatically reserves a second loopback device if **OBS Studio** is detected so OBS Virtual Camera continues working without conflict, creates `~/.config/scrcpy-v4l2-dynamic/config.toml`, and enables the `systemd --user` service):

   ```bash
   scrcpy-v4l2 setup
   ```

   *(Preview changes first with `scrcpy-v4l2 setup --dry-run`. Override OBS detection with `--obs-compat` or `--no-obs-compat`.)*

2. Check daemon status:

   ```bash
   scrcpy-v4l2 status
   ```

3. Open any app (OBS, Discord, Chrome, Firefox, Cheese) and select **"Phone Camera"**.

## CLI Commands

| Command | Description |
| --- | --- |
| `scrcpy-v4l2 setup` | One-time root `v4l2loopback` setup, default config, and `systemd --user` service |
| `scrcpy-v4l2 status [--json]` | Show daemon state, active profile, connected apps, E-core affinity, and frame count |
| `scrcpy-v4l2 switch <profile>` | Hot-switch camera profile (`back`, `front`, etc.) without dropping active apps |
| `scrcpy-v4l2 reload` | Reload `config.toml` at runtime |
| `scrcpy-v4l2 retry` | Reset retry counter and reconnect immediately if an app is reading |
| `scrcpy-v4l2 list-cameras` | Query available camera IDs/resolutions from the connected phone |
| `scrcpy-v4l2 config [--path\|--init\|--show]` | Inspect or generate `config.toml` |
| `scrcpy-v4l2 daemon` | Run the daemon in the foreground |
| `scrcpy-v4l2 uninstall [--remove-system] [--remove-config]` | Remove systemd unit (and optionally system modprobe configs / user config) |

## Configuration

Config lives at `~/.config/scrcpy-v4l2-dynamic/config.toml` (generated automatically by `scrcpy-v4l2 setup` or `scrcpy-v4l2 config --init`).

Key sections:
- `[device]`: `video_device`, `video_nr`, `card_label`, fixed virtual output `width`/`height`/`fps`, `fit_mode` (`contain` | `cover` | `stretch`).
- `[connection]`: `mode` (`auto` | `usb` | `wifi`), optional `device_serial`, optional `wifi_address`.
- `[lifecycle]`: `start_debounce_ms`, `stop_cooldown_ms`, `max_retries` (`0` = unlimited), `retry_delay_ms`, `ignore_processes`.
- `[performance]`: `nice` (`0..19`), `cpu_affinity` (`"e-cores"` | `"all"` | `"8-15"`), optional `hwaccel`.
- `[ui]`: `notifications` (`off` | `errors` | `all`) and optional custom PNG/JPG slate paths (`standby_image`, `connecting_image`, `switching_image`, `disconnected_image`, `error_image`).
- `[profiles.<name>]`: `facing`, `camera_id`, `camera_size`, `camera_fps`, `orientation` (`0|90|180|270`), `mirror`, `torch`, `video_codec`, `bit_rate`, `extra_scrcpy_args`.

## License

Licensed under the GNU General Public License v3.0 or later (`GPL-3.0-or-later`).
