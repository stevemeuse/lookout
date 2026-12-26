# Lookout

[![CI](https://github.com/stevemeuse/lookout/actions/workflows/ci.yml/badge.svg)](https://github.com/stevemeuse/lookout/actions/workflows/ci.yml)

A Linux desktop client for IP cameras: live view of one camera or a grid
(layouts up to 4×4, with pages and custom views), ONVIF discovery, motion
alerts, two-way audio, snapshots, camera settings, and pan/tilt/zoom controls. Built with Rust, GTK4 and GStreamer, with hardware video decoding on
NVIDIA, Intel and AMD GPUs.

Lookout started with Reolink cameras and doorbells and works with other ONVIF
cameras too. It runs on Linux only.

![Lookout showing nine cameras in a 3×3 grid, with the camera list on the left](docs/screenshot.webp)

<sub>The camera images are edited photos from Wikimedia Commons (CC BY-SA and
CC BY), not real feeds. Authors and licences: [screenshot credits](docs/screenshot-credits.md).</sub>

## Features

- **Discovery**: finds ONVIF cameras on the local network (WS-Discovery) and
  keeps following them when their IP address changes.
- **Live view**: one camera, or a grid. **View ▸ Grid layout** picks
  Automatic (every camera, as square as possible) or a fixed 1×2, 1×3, 2×2,
  3×3, 3×4 or 4×4 (rows × columns). With more cameras than slots, the grid
  shows a page at a time: ‹ › in the status bar or Page Up / Page Down, and
  only the cameras on the page stream. The grid follows the order of the
  camera list: drag cameras in the list to reorder it, or use Move up / Move
  down in a camera's ⋯ menu.
- **Custom views**: make as many as you like with **+** next to Views in the
  sidebar. Pick a name and a grid size, then drag cameras from the camera list
  onto its slots. Drag a tile onto another slot to swap them, or right-click it
  to take it out. Only the view's cameras stream. Grid tiles play the substream and
  single view plays the main stream. Tiles reconnect on their own.
- **Fullscreen** (F11): only the video, without the menu bar, camera list or
  status bar. Handy for a spare monitor as a camera wall.
- **Snapshots**: in single view, the camera button in the status bar (or
  Ctrl+S) saves the frame on screen, at the stream's full resolution, as a PNG
  in `~/Pictures/Lookout/`.
- **Hardware decoding**: H.264 and H.265 on the GPU, picked automatically:
  - NVIDIA: NVDEC (the proprietary driver's CUDA video decoder).
  - Intel and AMD: VA-API, through the Mesa or Intel media driver (tested on
    Intel Iris Xe and an AMD Ryzen iGPU).
  - Anything else: software decoding.

  All streams share one GPU context, so a nine-camera grid uses about 290 MB of
  GPU memory on NVIDIA and about 150 MB on an AMD iGPU, at 6–7% of one CPU
  core (15% in software). `LOOKOUT_HWDEC` overrides the choice (see
  [Environment variables](#environment-variables)).
- **Motion alerts**: ONVIF event subscriptions. A tile gets a red outline while
  something is detected, and you get a desktop notification that opens the
  camera when clicked.
- **Camera settings**: on Reolink cameras, encoding, image and other settings
  through Reolink's web API, with a window built from the ranges each camera
  reports. Other cameras get ONVIF image settings (brightness, contrast,
  saturation, sharpness, IR cut filter).
- **Pan/tilt/zoom/focus**: on Reolink cameras that have them, including
  presets, patrol, a guard position, auto-tracking and the spotlight.
- **Cameras with two lenses**: each lens gets its own tile in the grid. The
  **Lens 1 of 2** button in single view switches between them.
- **Listen and talk**: in single view, **Listen** plays the camera's
  microphone, and holding **Talk** speaks through its speaker, on cameras with
  an ONVIF audio back-channel (tested on the Reolink Video Doorbell). Listening
  pauses while you talk, so the camera does not echo you back. Volumes are in
  the speaker menu next to them.
- **Camera names**: uses the name set on each camera, unless you renamed it in
  Lookout.
- **Credentials**: passwords are stored in the system keyring (Secret Service),
  never in plain text.

## Tested cameras

| Camera | Live view | Settings | Notes |
| --- | --- | --- | --- |
| Reolink RLC-810A | ✓ | Reolink web API | |
| Reolink E1 Zoom | ✓ | Reolink web API | pan/tilt/zoom/focus, presets |
| Reolink OMVI 3i PoE | ✓ | Reolink web API | two lenses; pan/tilt, presets, patrol, guard, auto-track, spotlight |
| Reolink Video Doorbell | ✓ | ONVIF image settings | ONVIF and RTSP only; rings arrive as motion events |
| TP-Link Tapo C121 | ✓ | ONVIF image settings | ONVIF on port 2020 |

Other ONVIF Profile S cameras should work for live view and motion alerts.
Reports of other models are welcome.

## Install

Packages for Debian/Ubuntu/Mint, Fedora and Arch are on the
[releases page](https://github.com/stevemeuse/lookout/releases):

| Distribution | Package | Install |
| --- | --- | --- |
| Debian, Ubuntu 24.04+, Linux Mint 22+ | `lookout_<version>-1_amd64.deb` | `sudo apt install ./lookout_*_amd64.deb` |
| Fedora | `lookout-<version>-1.fc<N>.x86_64.rpm` | `sudo dnf install ./lookout-*.x86_64.rpm` |
| Arch and derivatives | `lookout-<version>-1-x86_64.pkg.tar.zst` | `sudo pacman -U lookout-*.pkg.tar.zst` |

The packages pull in the GStreamer plugins Lookout needs, and recommend a
VA-API driver for hardware decoding on Intel and AMD GPUs. On Fedora, H.265
cameras need `gstreamer1-plugin-libav` from RPM Fusion, and hardware decoding
on AMD needs RPM Fusion's `mesa-va-drivers-freeworld` (Fedora's Mesa leaves
out H.264/H.265).

## Building from source

Lookout is developed on Ubuntu 24.04 / Linux Mint 22 on X11 with an NVIDIA GPU.
Other recent distributions with GTK 4.14+ and GStreamer 1.24+ should work.

Build dependencies (Debian/Ubuntu):

```sh
sudo apt install build-essential pkg-config libgtk-4-dev libgstreamer1.0-dev \
    libgstreamer-plugins-base1.0-dev libgstreamer-plugins-bad1.0-dev \
    libsecret-1-dev libssl-dev
```

Runtime GStreamer plugins:

```sh
sudo apt install gstreamer1.0-plugins-base gstreamer1.0-plugins-good \
    gstreamer1.0-plugins-bad gstreamer1.0-libav gstreamer1.0-gl
```

You also need a Rust toolchain ([rustup](https://rustup.rs)). The GTK4 video
sink (`gtk4paintablesink`) is built into Lookout, so you don't need to install
it separately.

## Build and run

```sh
cargo build --release
./target/release/lookout
```

Use **Main ▸ Scan network** to find cameras, or **Add camera** (Ctrl+N) to add
one by address. You can also open a camera or stream straight from the command
line:

```sh
lookout 192.0.2.10                       # a saved camera, or a new one
lookout rtsp://192.0.2.10:554/stream1    # any stream URI, played as given
```

### Keyboard shortcuts

| Key | Action |
| --- | --- |
| Ctrl+1 / Ctrl+2 | Grid / single camera |
| Escape | Back to the grid; in the grid, leave fullscreen |
| F11 | Fullscreen |
| Ctrl+S | Save a snapshot (single view) |
| Page Up / Page Down | Previous / next page of the grid (fixed layouts) |
| Ctrl+B | Show or hide the camera list |
| Ctrl+N | Add a camera |
| Ctrl+Shift+R | Reconnect |
| Ctrl+Q | Quit |

### Command-line tools

```
lookout --discover                 list the ONVIF cameras on the network
lookout --probe <IP|URL> [user]    what a camera reports over ONVIF
                                   (password in LOOKOUT_PASSWORD)
lookout --reolink <camera> <GetCommand> [JSON] [--range]
                                   read a setting with Reolink's web API
lookout --events <camera> [seconds]
                                   list a camera's events as they arrive
lookout --imaging <camera>         a camera's ONVIF image settings
```

`<camera>` is a saved camera's IP address, name or id. These tools only read
from the camera: they never change its settings.

### Environment variables

- `LOOKOUT_HWDEC` picks the decoder: `auto` (NVIDIA, then VA-API, then software), `nvdec`, `va` or `software` (`0` also works). `LOOKOUT_HWDEC_H264` and `LOOKOUT_HWDEC_H265` override it for one codec: on Intel graphics where H.265 hangs the GPU (see the log, or `journalctl -k | grep 'GPU HANG'`), `LOOKOUT_HWDEC_H265=software` keeps hardware decoding for H.264. Ubuntu 24.04's intel-media-va-driver 24.1.0 does this on Iris Xe; a newer driver (26.4.3 tested) fixes it.
- `LOOKOUT_DMABUF=1` hands VA-API frames to GTK as DMA-BUF instead of copying them. It is off by default: GTK 4.14 shows them red on Intel graphics.
- `XDG_CONFIG_HOME` moves the config folder, which is handy for testing
  without touching your real camera list.

## Files

- `~/.config/lookout/cameras.toml`: saved cameras (no passwords)
- `~/.config/lookout/settings.toml`: theme, window size and last view
- Passwords: the system keyring, schema `io.github.lookout.Camera`
- `~/.local/state/lookout/lookout.log`: messages and crash reports when Lookout
  is started from the menu rather than a terminal (moved to `lookout.log.old`
  past 1 MB)

## Security notes

- Reolink's web API runs over HTTPS. Lookout pins each camera's certificate
  the first time it connects and refuses to talk to it if the certificate
  changes. Reolink cameras ship with largely identical certificates, though,
  so pinning is weak protection against an active attacker on your network.
  The encryption still stops passive eavesdropping.
- ONVIF and RTSP are unencrypted protocols. Keep your cameras on a trusted
  network.

## Not done yet

- Playing back clips stored on a camera's SD card
- Doorbell rings (Reolink sends these over its own protocol)

## License

[MIT](LICENSE). The photos in the screenshot are under their own licences: see
[screenshot credits](docs/screenshot-credits.md).
