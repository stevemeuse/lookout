Lookout is a Linux desktop client for IP cameras: ONVIF discovery, live view
of one camera or a grid of up to nine with NVIDIA hardware decoding, motion
alerts, camera settings and pan/tilt/zoom for Reolink cameras.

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
