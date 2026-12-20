# Lookout


A linux based client for viewing IP cameras

Initial version to be based off of Reolink Cameras and doorbells

Capabilities:

- Performance tuned for Linux
-- the focus is not on multi-platform support, but specifically linux
- Auto discovery of cameras on the local network
- ONVIF support
- Single/Multi viewing
- Configuration of camera options
- replay of clips that are stored on the cameras
-- possible playback mode?



## Decisions (2026-12-19)

- Stack: Rust + GTK4 (gtk4-rs), desktop GUI app (no daemon)
- Video: GStreamer (gstreamer-rs); hardware decoding through NVDEC (nvh264dec/nvh265dec) on NVIDIA, VA-API (vah264dec/vah265dec) on Intel/AMD, software as the fallback
- Target system: Ubuntu/Debian on X11 with an NVIDIA GPU; package as .deb
- Credentials: system keyring through the Secret Service API (never plain text)
- Test hardware: wired Reolink PoE/WiFi cameras and a Reolink Video Doorbell
- Scale: 5–9 cameras at once (3x3 grid)
- Grid tiles use the substream; single view switches to the main stream

### Milestone 1 (MVP)
- ONVIF WS-Discovery of cameras on the LAN
- Add a camera with credentials and get its stream URIs (ONVIF Media, Reolink RTSP)
- Live view in single and grid layouts

### Later
- Clip playback from the camera's SD card: ON HOLD (2026-12-19). Only the Reolink Video Doorbell stores clips, and it exposes only RTSP (554) and ONVIF (8000). It has no ONVIF Profile G (no recording, search or replay services), Reolink's HTTP API needs HTTP/HTTPS, which are off (HTTPS may not be supported), and port 8000 serves ONVIF only (api.cgi returns 404). Options when revisited: turn on HTTP with a low-privilege user, a firmware update that adds HTTPS, or recording in Lookout itself
- Camera configuration
- Doorbell features (ring events, two-way audio)

## Build and run notes

- Renamed from mp-cam to Lookout (2026-12-19). `migrate.rs` moves the old `~/.config/mp-cam/cameras.toml` and keyring entries (schema `io.github.mpcam.Camera`) over once, leaving the old ones in place

- Build: `cargo build --release`. Run: `./target/release/lookout [camera IP or URI]`; any `scheme://` URI (including `file://`) is played as given
- The gtk4paintablesink plugin is not packaged on Mint 22 / Ubuntu 24.04: it is built in from the `gst-plugin-gtk4` crate (library name `gstgtk4`)
- main.rs sets `GDK_DEBUG=gl-prefer-gl` (desktop GL rather than GLES) and stays on EGL: `GDK_DEBUG=gl-glx` segfaults on the NVIDIA driver. The GL handoff it was meant for does not happen (see the decoder notes below)
- Do not put GStreamer GL elements (glsinkbin, glupload, glcolorconvert) in front of gtk4paintablesink: they cannot share GTK's EGL context (see the decoder notes below)
- `LOOKOUT_HWDEC` = auto (default: NVDEC, then VA-API, then software), nvdec, va, or software/0 (`video::choose_decoders` sets ranks; NVDEC and VA both default to primary+1, so the tie needed breaking, and `0` used to leave NVDEC on). Each stream logs "decoding with <element> (<kind>), frames reach GTK in <memory>"; single view shows the kind in the status line. `LOOKOUT_HWDEC_H264` / `LOOKOUT_HWDEC_H265` override it per codec (`DecoderChoices`)
- Intel laptop (Iris Xe / Tiger Lake, intel-media-va-driver 24.1.0, kernel 6.8, Mint 22), tested 2026-12-20: VA-API H.264 substreams are fine, frames reach GTK as DMA-BUF (6-camera grid, 4 min: no hangs; CPU 31 s with DMA-BUF, 40 s through system memory, 86 s software). VA-API H.265 (the 4K cameras' main streams) hangs the video engine (kernel: "GPU HANG ... Resetting vcs0", from a `multiqueue*:src` thread) about once a minute, with or without DMA-BUF (`GDK_DEBUG=gl-prefer-gl,dmabuf-disable`), so it is the decoder. Before the fix below, one hang broke every stream until restart (`not-negotiated` from rtspsrc), because all pipelines shared the broken VA display. Fixed by intel-media-va-driver 26.4.3 (libva 2.24.1) from the third-party PPA `ppa:kobuk-team/intel-graphics`: H.265 main stream 4 min, 0 hangs, 26 CPU-s (software H.265: 183 s); the grid unchanged. With the stock 24.1.0 driver, the workaround is `LOOKOUT_HWDEC_H265=software` or main stream off. Undo the PPA with `ppa-purge ppa:kobuk-team/intel-graphics`
- After a pipeline error that is not a `ResourceError` (network, login), `video::forget_shared_contexts` stops handing out the VA/CUDA contexts that pipeline used, so the next connection makes fresh ones
- How frames reach GTK (2026-12-19): VA-API as DMA-BUF when GTK's display can import the decoder's DRM modifier (gst-plugin-gtk4 feature `dmabuf`; needs the same GPU to decode and drive the screen, e.g. an Intel-only machine; works on an Iris Xe laptop, 2026-12-20). On this desktop GTK runs on the NVIDIA card, which imports NV12 only in NVIDIA layouts (0x03... modifiers) while the AMD iGPU's VA gives 0x02..., so VA falls back to system memory. NVDEC and software always use system memory: GStreamer 1.24 cannot create a GL context shared with GTK 4.14's config-less EGL context ("wrapped context could not retrieve config", EGL_BAD_CONTEXT), which breaks NVDEC's GL output, glupload/glcolorconvert and glsinkbin alike, and the sink takes GL only as RGBA while NVDEC gives NV12. A newer GStreamer/GTK might lift this. Measured on the 9 real cameras (substreams): NVDEC 7% CPU, 289 MB NVIDIA memory; VA-API on the Ryzen 7950X iGPU 6% CPU, 154 MB VRAM with one shared VA display (9%, 187 MB without); software 15%
- `lookout --discover` prints the ONVIF cameras found on the network. Reolink devices all report the name scope "IPC-BO", so the hardware model is shown instead. Also tested with a non-Reolink ONVIF camera (Tapo C121, ONVIF on port 2020; Reolink uses 8000)
- `LOOKOUT_PASSWORD=... lookout --probe <IP or device service URL> [user]` prints what a camera reports over ONVIF (device info, profiles, stream URLs). A bare IP assumes Reolink's ONVIF port 8000
- ONVIF quirks seen in testing: the Reolink doorbell answers a bad password with HTTP 401 and a fault code other than NotAuthorized; GetCapabilities works without authentication on both Reolink and the C121
- Saved cameras live in `~/.config/lookout/cameras.toml` (no passwords). Passwords are in the keyring under the schema `io.github.lookout.Camera`, keyed by the `camera-id` attribute. Discovered cameras use their ONVIF endpoint (`urn:uuid:...`) as id, so they are followed across IP changes
- To test the UI without touching the real config, set `XDG_CONFIG_HOME` to a scratch folder. `cargo test -- --ignored` runs the keyring test, which writes and deletes a test entry in the real keyring
- libsecret is pinned to 0.8: 0.9 depends on glib 0.22, but gtk4 0.10 uses glib 0.21
- libsecret must not be called from several threads at once (the first concurrent calls race to register its GTypes, and lookups then find nothing): `secrets.rs` serializes every call. Regression test: `cargo test parallel_first_calls -- --ignored`
- All pipelines share the first CUDA context and the first VA display (bus sync handler in `video.rs`). With one context per pipeline, the 9-camera grid used 1.6 GB of GPU memory and 1.7 GB of RAM; shared: 290 MB and 550 MB, about 6% of one CPU core, NVDEC about 2.5%
- Grid tiles play substreams and reconnect on their own (5 s, doubling up to 60 s), except after a login failure. Switching to single view stops all tiles
- Camera settings (Reolink): the JSON web API over HTTPS (443) in `reolink_api.rs`, through `https.rs`, which pins each camera's certificate fingerprint on first use (`tls_fingerprint` in cameras.toml). Reolink certificates are X.509 v1 (rustls/webpki reject them, hence OpenSSL through native-tls) and mostly identical across devices (key in every firmware), so pinning is weak protection; ECDHE still stops passive sniffing
- `lookout --reolink <camera> <GetCommand> [JSON] [--range]` is deliberately read-only (Get… only)
- The settings window is built from each camera's reported ranges (`action: 1`), not a fixed layout. Encoding ranges are one entry per main-stream resolution. SetEnc drops width/height/resolution, which are derived from `size`
- Reolink RTSP streams carry an AAC audio track: uridecodebin3's audio pad goes to a fakesink, because an unlinked pad stops rtspsrc with "not-linked"
- ONVIF timeouts are retried, not answered with Reolink's fixed RTSP URL: `h264Preview_01_sub` returns 404 on the doorbell
- Motion alerts (`ui/alerts.rs`): "Motion alerts" in a camera's ⋯ menu (`alerts = true` in cameras.toml) starts a thread holding an ONVIF pull-point subscription (`onvif_events.rs`, renewed every ~60 s). Tiles show a red outline and badge while something is detected; desktop notifications (gio, freedesktop backend on Cinnamon) at most once a minute per camera, except more specific detections and rings. Clicking one opens the camera (`app.open-camera`)
- `lookout --events <camera> [seconds]` lists a camera's event topics and prints events as they arrive
- The Reolink doorbell serves only two event pullers at once (tested 2026-12-19, distinct subscription addresses): a third client's first PullMessages gets a bare `SOAP-ENV:Sender` fault. Lookout logs "events: ...; reconnecting" and retries with backoff, so alerts come back when a slot frees. A second Lookout (e.g. a test build) or the Reolink app/NVR can take a slot; a killed Lookout's subscription lingers until its 120 s lifetime ends
- Doorbell events (tested 2026-12-19): it lists Visitor, PeopleDetect etc., but a walk-past and a button press sent only motion (CellMotionDetector/Motion and VideoSource/MotionAlarm, always in pairs). Reolink apps get rings over their own protocol on port 9000, closed on the doorbell. Visitor/person events are handled if a firmware ever sends them
- Look (`ui/style.rs`): Colours are only written in `style.rs`; code uses its CSS classes (`lookout-canvas`, `lookout-panel`, `lookout-pill`, `lookout-label`, ...). The canvas (sidebar, views, status bar, and menus opened from them) is always dark; View ▸ Theme (System / Light / Dark, `ui/theme.rs`) changes only the menu bar, dialogs and title bar. System follows the settings portal's color-scheme
- Menus: Main (Add camera Ctrl+N, Scan network, Reconnect Ctrl+Shift+R, Quit Ctrl+Q), View (Grid Ctrl+1, Single camera Ctrl+2, Camera list Ctrl+B, Main stream, Theme), Help (About). Escape also returns to the grid. The "Cameras" pill at the left of the status bar (same as Camera list/Ctrl+B) hides the sidebar so the video gets the whole window; saved as `show_sidebar`
- `~/.config/lookout/settings.toml` holds the theme and the session: window size and sidebar width (saved on close, the width only while the sidebar is shown), and the view (grid/single), the single-view camera, Main stream and Controls (saved as they change). Start-up returns to the same view and camera; a camera given on the command line comes first. Read the saved view before `rebuild_grid`, which switches to the grid and saves that
- Cameras without Reolink's web API (the doorbell: nothing on 443; the Tapo: 443 is not Reolink's API) get ONVIF imaging settings instead (`onvif_imaging.rs`): brightness, saturation, contrast, sharpness and, on the doorbell, the IR cut filter (AUTO/OFF). Doorbell ranges 0–255, Tapo 0–100. The settings window falls back only when there is no Reolink API, never after a refused login or a changed certificate. SetImagingSettings sends just these fields, in schema order, with ForcePersistence; writing was verified on both (brightness +2, read back, restored, 2026-12-19). `lookout --imaging <camera>` prints them (read-only)
- Lookout is single-instance (GtkApplication): starting it again brings the running window forward. Test builds that must run next to the user's Lookout need their own APP_ID
- Pan/tilt/zoom/focus (`ptz.rs`, `ui/ptz_panel.rs`): a panel over the single view (toggled by the "Controls" pill) for Reolink cameras that have them, so far only the E1 Zoom (zoom 0–32, focus 0–211, pan/tilt). A worker thread keeps one web-API session while the camera is shown. Abilities are probed, not read from GetAbility: the fixed RLC-810A claims supportZoom/supportFocus there but rejects GetZoomFocus. Arrows and −/+ send PtzCtrl while held and Stop on release; sliders send StartZoomFocus (ZoomPos/FocusPos) 250 ms after they stop moving. No autofocus button (the user found it poor): using the focus controls turns the camera's autofocus off, zooming turns it back on, and the zoom itself makes the E1 Zoom refocus (switching autofocus on alone does not). Tested on the E1 Zoom 2026-12-19, left at zoom 0 with autofocus on
- PTZ presets (E1 Zoom): 64 slots, ids 0–63 (the range says 1–64, the slot list says 0–63; the list is used). Go: PtzCtrl op ToPos with id; save the current view: SetPtzPreset enable 1 with id and name (max 31 characters); delete: SetPtzPreset enable 0. In the panel: click a preset to go there, + saves the current view under a name (an existing name is replaced), right-click a preset to save over it or delete it. Tested 2026-12-19: saved at pan 3467, panned to 2157, the preset returned to exactly 3467, then deleted
- The E1 Zoom does report its pan/tilt position: `GetPtzCurPos` with `{"PtzCurPos": {"channel": 0}}` gives Ppos (pan), Tpos (tilt), Zpos, Fpos
- Camera names: Reolink cameras (doorbell included) report the name set on them, the same as their video overlay text and Reolink app name, as the configurable ONVIF scope `odm:name:<name>` (GetScopes, needs login; WS-Discovery only announces "IPC-BO"). `get_streams` reads it with the streams. A saved camera takes it unless the user named it in Lookout: a name counts as the user's unless it loosely equals the ONVIF model ("E1 Zoom"), the hardware scope ("E1Zoom") or `camera_name` (the camera's last reported name, saved so renames on the camera are followed). Renames reach the sidebar, tiles (no stream restart), title and alert notifications. The Tapo C121 has no such name. Reolink's web API has the same text as GetOsd `osdChannel.name` and GetDevName
- Packaging and releases: app id `io.github.stevemeuse.Lookout` (changed from `io.github.lookout.Lookout` before 0.1.0; the keyring schema keeps `io.github.lookout.Camera`). The desktop file, icon and AppStream metadata in `data/` are named after it; GTK on X11 sets WM_CLASS `lookout` (StartupWMClass). `.github/workflows/release.yml` builds .deb (cargo-deb, `[package.metadata.deb]` in Cargo.toml, on ubuntu-24.04 = Mint 22), .rpm (`packaging/fedora/lookout.spec`, fedora:latest) and Arch (`packaging/arch/PKGBUILD`, archlinux:latest), installs each and runs `lookout --version`. Pushing a tag `v<version>` publishes a release with `packaging/release-notes.md`; a manual run only builds. A new version means bumping Cargo.toml, the spec (Version + %changelog), PKGBUILD pkgver, `packaging/debian/changelog` and the metainfo `<releases>`
- CI (`.github/workflows/ci.yml`, every push and pull request, ubuntu-24.04): `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings` and the tests under `xvfb-run` (the stylesheet test starts GTK). Formatting: `rustfmt.toml`: max_width 110, use_small_heuristics Max; run `cargo fmt` before committing. The bulk reformat is listed in `.git-blame-ignore-revs`
- Logging (`logging.rs`): started without a terminal (desktop menu), stderr is dup2'd to `$XDG_STATE_HOME/lookout/lookout.log` (default `~/.local/state/lookout/lookout.log`, a start line per run, rotated to `.log.old` past 1 MB), so eprintln!, GTK/GStreamer warnings and panic messages survive; before 0.2.1 a menu launch's stderr went nowhere. A panic inside a GTK callback aborts the process (SIGABRT, core dump in `coredumpctl`). 0.2.0 crashed that way: the first-frame callback borrowed the player while a camera switch dropped it under `borrow_mut()`. Drop players outside the RefCell borrow, and use try_borrow in callbacks. Repro tool: activate `app.open-camera` over D-Bus (`gdbus call ... org.gtk.Actions.Activate open-camera "[<'id'>]" "{}"`) at random short intervals
