# Built by .github/workflows/release.yml from `git archive` of the tag:
#   rpmbuild -bb --define "_sourcedir $PWD" packaging/fedora/lookout.spec
# cargo fetches crates over the network, so this is not for offline builders (mock/Koji).
%global debug_package %{nil}

Name:           lookout
Version:        0.2.8
Release:        1%{?dist}
Summary:        Live view, motion alerts and settings for IP cameras
License:        MIT
URL:            https://github.com/stevemeuse/lookout
Source0:        lookout-%{version}.tar.gz

BuildRequires:  cargo
BuildRequires:  rust
BuildRequires:  gcc
BuildRequires:  pkgconfig(gtk4)
BuildRequires:  pkgconfig(gstreamer-1.0)
BuildRequires:  pkgconfig(gstreamer-video-1.0)
BuildRequires:  pkgconfig(gstreamer-gl-1.0)
BuildRequires:  pkgconfig(libsecret-1)
BuildRequires:  pkgconfig(openssl)
BuildRequires:  desktop-file-utils
BuildRequires:  libappstream-glib

# Library dependencies are found automatically; these are GStreamer plugins.
# rtspsrc is in -good; h264parse/h265parse and NVDEC (nvcodec) are in -bad.
Requires:       gstreamer1-plugins-base
Requires:       gstreamer1-plugins-good
Requires:       gstreamer1-plugins-bad-free
# Software H.264 decoding without a hardware decoder. RPM Fusion's gstreamer1-libav
# adds H.265 as well.
Recommends:     gstreamer1-plugin-openh264
Recommends:     gstreamer1-plugin-libav
# VA-API hardware decoding on Intel GPUs. AMD's VA driver is part of
# mesa-dri-drivers, but Fedora builds it without H.264/H.265: RPM Fusion's
# mesa-va-drivers-freeworld adds them.
Recommends:     libva-intel-media-driver

%description
Lookout is a Linux desktop client for IP cameras: ONVIF discovery, live view
of one camera or a grid (layouts up to 4x4, pages, custom views) with hardware
video decoding on NVIDIA (NVDEC), Intel and AMD (VA-API) GPUs, motion alerts,
two-way audio, snapshots, camera settings and pan/tilt/zoom for Reolink cameras.

%prep
%autosetup -n lookout-%{version}

%build
cargo build --release --locked

%install
install -Dm755 target/release/lookout %{buildroot}%{_bindir}/lookout
install -Dm644 data/io.github.stevemeuse.Lookout.desktop %{buildroot}%{_datadir}/applications/io.github.stevemeuse.Lookout.desktop
install -Dm644 data/io.github.stevemeuse.Lookout.metainfo.xml %{buildroot}%{_metainfodir}/io.github.stevemeuse.Lookout.metainfo.xml
install -Dm644 data/io.github.stevemeuse.Lookout.svg %{buildroot}%{_datadir}/icons/hicolor/scalable/apps/io.github.stevemeuse.Lookout.svg

%check
desktop-file-validate %{buildroot}%{_datadir}/applications/io.github.stevemeuse.Lookout.desktop
appstream-util validate-relax --nonet %{buildroot}%{_metainfodir}/io.github.stevemeuse.Lookout.metainfo.xml

%files
%license LICENSE
%doc README.md
%{_bindir}/lookout
%{_datadir}/applications/io.github.stevemeuse.Lookout.desktop
%{_metainfodir}/io.github.stevemeuse.Lookout.metainfo.xml
%{_datadir}/icons/hicolor/scalable/apps/io.github.stevemeuse.Lookout.svg

%changelog
* Fri Dec 25 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.8-1
- Cameras with two lenses (Reolink OMVI 3i PoE): a grid tile for each lens
- Auto-track, patrol, guard position and spotlight in the controls panel

* Sun Dec 20 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.7-1
- Fullscreen (F11) and snapshots (Ctrl+S)
- Move up and Move down in the camera menu

* Sun Dec 20 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.6-1
- Custom views: name a grid and drag cameras into it, as many as you like

* Sun Dec 20 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.5-1
- Grid layouts: Automatic, 1x2, 1x3, 2x2, 3x3, 3x4, 4x4, with pages
- Drag cameras in the camera list to reorder it (and the grid)

* Sun Dec 20 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.4-1
- Help menu: no empty gap below About

* Sun Dec 20 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.3-1
- Listen to a camera's microphone and talk through its speaker in single view

* Sun Dec 20 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.2-1
- Fix red video on Intel graphics: DMA-BUF is off by default (LOOKOUT_DMABUF=1)
- LOOKOUT_HWDEC_H264 and LOOKOUT_HWDEC_H265 choose the decoder per codec
- Streams recover after a GPU hang instead of failing until restart

* Sat Dec 19 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.1-1
- Fix a crash when switching cameras while one is connecting
- Log to ~/.local/state/lookout/lookout.log when started without a terminal

* Sat Dec 19 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.2.0-1
- Hardware decoding on Intel and AMD GPUs through VA-API
- LOOKOUT_HWDEC chooses the decoder: auto, nvdec, va or software
- Recommend a VA-API driver

* Sat Dec 19 2026 Steve Meuse <18747184+stevemeuse@users.noreply.github.com> - 0.1.0-1
- First release
