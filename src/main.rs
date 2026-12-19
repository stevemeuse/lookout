mod camera;
mod config;
mod discovery;
mod onvif;
mod reolink;
mod secrets;
mod ui;
mod video;

use gtk::prelude::*;

const APP_ID: &str = "io.github.mpcam.MpCam";

fn main() -> anyhow::Result<()> {
    // Command-line tools: print results and exit.
    match std::env::args().nth(1).as_deref() {
        // List ONVIF cameras on the network.
        Some("--discover") => return print_discovered(),
        // `--probe <IP or device service URL> [user]`, password in MP_CAM_PASSWORD:
        // show what the camera reports over ONVIF.
        Some("--probe") => return print_probe(),
        _ => {}
    }

    // GTK defaults to a GLES context, which NVDEC cannot share textures with
    // (CUDA/GL interop needs desktop GL): frames would be copied through
    // system memory. Ask GTK for desktop GL, before it initializes.
    // GLX (GDK_DEBUG=gl-glx) crashes with the NVIDIA driver, so stay on EGL.
    if std::env::var_os("GDK_DEBUG").is_none() {
        std::env::set_var("GDK_DEBUG", "gl-prefer-gl");
    }

    gst::init()?;
    gstgtk4::plugin_register_static()?;
    video::prefer_hardware_decoders();

    // Optional: `mp-cam <camera IP or URI>` connects at startup.
    let initial = std::env::args().nth(1);

    let app = gtk::Application::builder().application_id(APP_ID).build();
    app.connect_activate(move |app| ui::build_main_window(app, initial.as_deref()));
    // GTK must not parse our arguments.
    app.run_with_args::<&str>(&[]);
    Ok(())
}

fn print_discovered() -> anyhow::Result<()> {
    let devices = discovery::discover(discovery::DEFAULT_TIMEOUT)?;
    if devices.is_empty() {
        println!("No ONVIF cameras answered. Check that ONVIF is turned on in each camera's network settings.");
    }
    for d in &devices {
        println!(
            "{:<16} {:<24} {:<16} {}",
            d.host,
            d.display_name(),
            d.hardware.as_deref().unwrap_or("-"),
            d.device_service_url().unwrap_or("-"),
        );
    }
    Ok(())
}

fn print_probe() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(2);
    let target = args
        .next()
        .ok_or_else(|| anyhow::anyhow!("usage: mp-cam --probe <IP or device service URL> [user]"))?;
    let credentials = camera::Credentials {
        username: args.next().unwrap_or_else(|| "admin".into()),
        password: std::env::var("MP_CAM_PASSWORD").unwrap_or_default(),
    };
    // A bare IP is assumed to be a Reolink camera (ONVIF on port 8000).
    let url = if target.contains("://") {
        target
    } else {
        format!("http://{target}:8000/onvif/device_service")
    };
    let streams = onvif::get_streams(&url, &credentials)?;
    let i = &streams.info;
    println!("{} {}  firmware {}  serial {}", i.manufacturer, i.model, i.firmware, i.serial);
    for p in &streams.profiles {
        println!("  {:<12} {:>4}x{:<4} {:<5} {}", p.name, p.width, p.height, p.encoding, p.uri);
    }
    Ok(())
}
