## What's new in 0.2.8

- **Cameras with two lenses**, tested with the **Reolink OMVI 3i PoE** (a fixed
  panorama and a pan/tilt lens). Each lens gets its own tile in the grid.
  Double-click a tile to open that lens, or switch with the **Lens 1 of 2**
  button in single view. Lookout finds the second lens the first time the
  camera plays.
- **Lenses in custom views**: drag the camera in once for its first lens, and
  again for its second.
- **More in the Controls panel**, on Reolink cameras that have them:
  - **Auto-track**: turns the camera's own tracking on or off.
  - **Patrol**: goes round your presets, 10 seconds at each, or runs a patrol
    you set up in the Reolink app. It needs at least two presets.
  - **Guard**: a saved view the camera can go back to after being moved.
  - **Spotlight**: on/off and brightness.
- On the OMVI 3i, the controls belong to the pan/tilt lens (lens 2), and the
  settings window shows the settings of the lens last opened. Motion alerts
  mark both lenses' tiles.

## What's new in 0.2.7

- **Fullscreen**: F11 (or View ▸ Fullscreen) shows only the video, for a
  spare monitor as a camera wall. Escape in the grid leaves it.
- **Snapshots**: in single view, the camera button in the status bar (or
  Ctrl+S) saves the frame on screen, at the stream's full resolution, as a PNG
  in `~/Pictures/Lookout/`.
- **Move up / Move down** in each camera's ⋯ menu, besides dragging. The
  moved camera stays highlighted.

## What's new in 0.2.6

- **Custom views**: click **+** next to Views in the sidebar, pick a name and
  a grid size (1×2 up to 4×4), then drag cameras from the camera list onto its
  slots. Make as many views as you like.
- Drag a tile onto another slot to swap them, or right-click it to take it
  out. View ▸ Grid layout or the view's ⋯ menu changes its size.
- Only the view's cameras stream. Lookout reopens the view you were on.

## What's new in 0.2.5

- **Grid layouts**: View ▸ Grid layout picks Automatic (every camera, as
  before) or a fixed 1×2, 1×3, 2×2, 3×3, 3×4 or 4×4 (rows × columns).
- **Pages**: with more cameras than the layout holds, the grid shows a page at
  a time. Turn pages with the arrows in the status bar or Page Up / Page Down.
  Only the cameras on the page stream, which saves bandwidth.
- **Camera order**: drag cameras in the camera list to reorder them. The grid
  follows the list, so the cameras at the top fill the first page.

## What's new in 0.2.4

- **Fixed** an empty gap below "About Lookout" in the Help menu, seen with
  themes such as Mint-Y.

## What's new in 0.2.3

- **Listen**: in single view, plays the camera's microphone.
- **Talk**: hold it to speak through the camera's speaker, on cameras with an
  ONVIF audio back-channel (tested on the Reolink Video Doorbell). Listening
  pauses while you talk, so the camera does not echo you back. The first press
  connects (about a tenth of a second); if another app is using the camera's
  talk channel, the status line says so and the video keeps playing.
- Listen and talk volumes are in the speaker menu next to them.

## What's new in 0.2.2

- **Fixed red video on Intel graphics.** GTK 4.14 showed hardware-decoded
  frames handed over as DMA-BUF in red only. Frames now go to GTK through
  system memory, which costs little CPU. `LOOKOUT_DMABUF=1` turns DMA-BUF
  back on, for testing on other hardware.
- **Decoder per codec**: `LOOKOUT_HWDEC_H264` and `LOOKOUT_HWDEC_H265`
  override `LOOKOUT_HWDEC` for one codec.
- **Recovery after a GPU hang**: one hang used to break every stream until
  Lookout was restarted; now the next connection starts afresh.
- **Intel graphics on Ubuntu 24.04 / Mint 22**: the stock intel-media-va-driver
  (24.1.0) hangs the GPU when decoding H.265, which 4K cameras use for their
  main stream. A newer driver fixes it (26.4.3 tested, from the
  `ppa:kobuk-team/intel-graphics` PPA). With the stock driver, start Lookout
  with `LOOKOUT_HWDEC_H265=software` or leave Main stream off.

## What's new in 0.2.1

- **Fixed a crash** (introduced in 0.2.0): switching cameras while one was
  still connecting could close the window without a message.
- **Log file**: started from the menu rather than a terminal, Lookout now
  writes its messages, and the cause of any crash, to
  `~/.local/state/lookout/lookout.log`.

## What's new in 0.2.0

- **Hardware decoding on Intel and AMD GPUs** through VA-API. Lookout uses
  NVIDIA's NVDEC first, then VA-API, then software decoding.
- **`LOOKOUT_HWDEC`** chooses the decoder: `auto` (the default), `nvdec`, `va`
  or `software`. `LOOKOUT_HWDEC=0` now really turns hardware decoding off.
- Single view shows which decoder is in use; each stream logs its decoder when
  Lookout is started from a terminal.
- VA-API frames go to GTK without a copy when the same GPU decodes and drives
  the screen (not yet tested on Intel hardware).
- The packages recommend a VA-API driver.

Lookout is a Linux desktop client for IP cameras: ONVIF discovery, live view
of one camera or a grid (layouts up to 4×4, pages, custom views) with hardware
decoding on NVIDIA, Intel and AMD GPUs, motion alerts, two-way audio,
snapshots, camera settings and pan/tilt/zoom for Reolink cameras.

## Install

**Debian, Ubuntu 24.04+, Linux Mint 22+** (built on Ubuntu 24.04):

```sh
sudo apt install ./lookout_*_amd64.deb
```

**Fedora** (built on the current Fedora release):

```sh
sudo dnf install ./lookout-*.x86_64.rpm
```

Fedora's own GStreamer plugins decode H.264 with OpenH264. For H.265
cameras, install `gstreamer1-plugin-libav` from RPM Fusion; for hardware
decoding on AMD, RPM Fusion's `mesa-va-drivers-freeworld`.

**Arch Linux and derivatives:**

```sh
sudo pacman -U lookout-*-x86_64.pkg.tar.zst
```

The `PKGBUILD` builds the same package from source.

Then start **Lookout** from the application menu, or run `lookout`.
Use **Main ▸ Scan network** to find your cameras.

Check downloads against `SHA256SUMS` with `sha256sum -c SHA256SUMS --ignore-missing`.
