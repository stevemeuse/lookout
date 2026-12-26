mod audio;
mod camera;
mod config;
mod discovery;
mod https;
mod logging;
mod migrate;
mod onvif;
mod onvif_events;
mod onvif_imaging;
mod ptz;
mod reolink;
mod reolink_api;
mod secrets;
mod settings;
mod ui;
mod video;

use gtk::prelude::*;

const HELP: &str = "\
Lookout: live view, motion alerts and settings for IP cameras.

usage: lookout [camera IP | stream URI]
       lookout --discover                 list the ONVIF cameras on the network
       lookout --probe <IP|URL> [user]    what a camera reports over ONVIF
                                          (password in LOOKOUT_PASSWORD)
       lookout --reolink <camera> <GetCommand> [JSON] [--range]
                                          read a setting with Reolink's web API
       lookout --events <camera> [seconds]
                                          list a camera's events as they arrive
       lookout --imaging <camera>         a camera's ONVIF image settings
       lookout --version | --help

<camera> is a saved camera's IP address, name or id.
LOOKOUT_HWDEC picks the video decoder: auto (NVIDIA, then VA-API for Intel
and AMD, then software), nvdec, va, or software (also 0).
LOOKOUT_HWDEC_H264 and LOOKOUT_HWDEC_H265 override it for one codec, e.g.
LOOKOUT_HWDEC_H265=software.
LOOKOUT_DMABUF=1 hands VA-API frames to GTK as DMA-BUF (off by default: GTK
4.14 shows NV12 DMA-BUFs red on Intel graphics).
Started without a terminal, Lookout logs to ~/.local/state/lookout/lookout.log.
";

pub const APP_ID: &str = "io.github.stevemeuse.Lookout";

fn main() -> anyhow::Result<()> {
    // Before anything reads the camera list.
    if let Err(err) = migrate::from_mp_cam() {
        eprintln!("lookout: could not move the settings over from mp-cam: {err:#}");
    }

    // Command-line tools: print results and exit.
    match std::env::args().nth(1).as_deref() {
        Some("--version") => {
            println!("lookout {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        Some("--help" | "-h") => {
            print!("{HELP}");
            return Ok(());
        }
        // List ONVIF cameras on the network.
        Some("--discover") => return print_discovered(),
        // `--probe <IP or device service URL> [user]`, password in LOOKOUT_PASSWORD:
        // show what the camera reports over ONVIF.
        Some("--probe") => return print_probe(),
        // `--reolink <saved camera's IP, name or id> <GetCommand> [JSON param] [--range]`:
        // read a setting through Reolink's web API with the saved login.
        Some("--reolink") => return print_reolink(),
        // `--events <saved camera's IP, name or id> [seconds]`: list the
        // camera's event topics, then print events as they arrive.
        Some("--events") => return print_events(),
        // `--imaging <saved camera>`: ONVIF imaging settings and their ranges (read-only).
        Some("--imaging") => return print_imaging(),
        _ => {}
    }

    // The window: without a terminal, messages and panics go to the log file.
    logging::start();

    // GTK flags, before it initializes: desktop GL rather than GLES, and no
    // DMA-BUF unless LOOKOUT_DMABUF=1 (see `video::gdk_debug`).
    let gdk_debug = std::env::var("GDK_DEBUG").ok();
    std::env::set_var("GDK_DEBUG", video::gdk_debug(gdk_debug.as_deref(), video::dmabuf_from_env()?));

    gst::init()?;
    gstgtk4::plugin_register_static()?;
    video::choose_decoders(video::DecoderChoices::from_env()?);

    // Optional: `lookout <camera IP or URI>` connects at startup.
    let initial = std::env::args().nth(1);

    let app = gtk::Application::builder().application_id(APP_ID).build();
    app.connect_activate(move |app| {
        // Started again while running: GTK hands the start over to the
        // running Lookout, which shows its window rather than a second grid.
        if let Some(window) = app.windows().first() {
            window.present();
            return;
        }
        // The installed icon (data/), named after the app id.
        gtk::Window::set_default_icon_name(APP_ID);
        ui::build_main_window(app, initial.as_deref())
    });
    // GTK must not parse our arguments.
    app.run_with_args::<&str>(&[]);
    Ok(())
}

fn print_discovered() -> anyhow::Result<()> {
    let devices = discovery::discover(discovery::DEFAULT_TIMEOUT)?;
    if devices.is_empty() {
        println!(
            "No ONVIF cameras answered. Check that ONVIF is turned on in each camera's network settings."
        );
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
        .ok_or_else(|| anyhow::anyhow!("usage: lookout --probe <IP or device service URL> [user]"))?;
    let user = args.next();
    let password = std::env::var("LOOKOUT_PASSWORD").ok();
    // Without a login given: a saved camera's own, by IP, name or id.
    let (url, credentials) = match saved_camera(&target) {
        Ok((camera, credentials)) if user.is_none() && password.is_none() => {
            (camera.onvif_url(), credentials)
        }
        _ => {
            // A bare IP is assumed to be a Reolink camera (ONVIF on port 8000).
            let url = if target.contains("://") {
                target
            } else {
                format!("http://{target}:8000/onvif/device_service")
            };
            let credentials = camera::Credentials {
                username: user.unwrap_or_else(|| "admin".into()),
                password: password.unwrap_or_default(),
            };
            (url, credentials)
        }
    };
    let streams = onvif::get_streams(&url, &credentials)?;
    let i = &streams.info;
    println!("{} {}  firmware {}  serial {}", i.manufacturer, i.model, i.firmware, i.serial);
    if let Some(name) = &i.name {
        println!("name set on the camera: {name}");
    }
    for p in &streams.profiles {
        println!(
            "  lens {} {:<12} {:>4}x{:<4} {:<5} {}",
            p.lens + 1,
            p.name,
            p.width,
            p.height,
            p.encoding,
            p.uri
        );
    }
    Ok(())
}

fn print_reolink() -> anyhow::Result<()> {
    use anyhow::{bail, Context};
    let usage =
        "usage: lookout --reolink <saved camera's IP, name or id> <GetCommand> [JSON param] [--range]";
    let args: Vec<String> = std::env::args().skip(2).collect();
    let with_range = args.iter().any(|a| a == "--range");
    let args: Vec<&String> = args.iter().filter(|a| *a != "--range").collect();
    let (Some(target), Some(cmd)) = (args.first(), args.get(1)) else { bail!(usage) };
    // Read-only on purpose: Set*, Reboot, Format etc. are not available here.
    if !cmd.starts_with("Get") {
        bail!("only Get… commands are allowed here");
    }
    let param: serde_json::Value = match args.get(2) {
        Some(text) => serde_json::from_str(text).context("the parameter is not valid JSON")?,
        None => serde_json::json!({}),
    };

    let mut config = config::Config::load()?;
    let camera = config
        .cameras
        .iter()
        .find(|c| c.host == **target || c.name == **target || c.id == **target)
        .cloned()
        .with_context(|| format!("no saved camera matches {target}"))?;
    let password = secrets::lookup(&camera.id)?.context("no password saved for this camera")?;
    let credentials = camera::Credentials { username: camera.username.clone(), password };

    let session = reolink_api::Session::login(&camera.host, &credentials, camera.tls_fingerprint.as_deref())?;
    if camera.tls_fingerprint.is_none() {
        let fingerprint = session.fingerprint().to_string();
        eprintln!("Remembered {}'s HTTPS certificate: {}", camera.name, fingerprint);
        config.upsert(camera::SavedCamera { tls_fingerprint: Some(fingerprint), ..camera.clone() });
        config.save()?;
    }
    let reply = session.get(cmd, param, with_range);
    session.logout()?;
    let reply = reply?;
    let output = serde_json::json!({ "value": reply.value, "range": reply.range });
    println!("{}", serde_json::to_string_pretty(&output)?);
    Ok(())
}

/// A saved camera by IP, name or id, with its password from the keyring.
fn saved_camera(target: &str) -> anyhow::Result<(camera::SavedCamera, camera::Credentials)> {
    use anyhow::Context;
    let config = config::Config::load()?;
    let camera = config
        .cameras
        .iter()
        .find(|c| c.host == target || c.name == target || c.id == target)
        .cloned()
        .with_context(|| format!("no saved camera matches {target}"))?;
    let password = secrets::lookup(&camera.id)?.context("no password saved for this camera")?;
    let credentials = camera::Credentials { username: camera.username.clone(), password };
    Ok((camera, credentials))
}

fn print_events() -> anyhow::Result<()> {
    use std::io::Write;
    use std::time::{Duration, Instant};
    let usage = "usage: lookout --events <saved camera's IP, name or id> [seconds]";
    let args: Vec<String> = std::env::args().skip(2).collect();
    let Some(target) = args.first() else { anyhow::bail!(usage) };
    let duration = args.get(1).map(|s| s.parse::<u64>()).transpose()?.map(Duration::from_secs);
    let (camera, credentials) = saved_camera(target)?;
    let device_url = camera.onvif_url();

    println!("{}: event topics", camera.name);
    match onvif_events::topics(&device_url, &credentials) {
        Ok(topics) => topics.iter().for_each(|t| println!("  {t}")),
        Err(err) => println!("  (could not list them: {err:#})"),
    }
    let mut subscription = onvif_events::Subscription::create(&device_url, &credentials)?;
    println!("Listening{}…", duration.map(|d| format!(" for {} s", d.as_secs())).unwrap_or_default());
    let start = Instant::now();
    while duration.is_none_or(|d| start.elapsed() < d) {
        for event in subscription.pull()? {
            let items = |list: &[(String, String)]| {
                list.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
            };
            println!(
                "{:>6.1}s {:<11} {}  [{}]  {}",
                start.elapsed().as_secs_f64(),
                event.operation,
                event.short_topic(),
                items(&event.data),
                items(&event.source),
            );
        }
        std::io::stdout().flush()?;
    }
    subscription.unsubscribe()
}

fn print_imaging() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(2).collect();
    let Some(target) = args.first() else {
        anyhow::bail!("usage: lookout --imaging <saved camera's IP, name or id>")
    };
    let (camera, credentials) = saved_camera(target)?;
    let imaging = onvif_imaging::Target::connect(&camera.onvif_url(), &credentials)?.read()?;
    println!("{}: ONVIF imaging settings", camera.name);
    for level in &imaging.levels {
        println!("  {:<12} {:>5}   ({} to {})", level.label, level.value, level.min, level.max);
    }
    match &imaging.ir_cut {
        Some(ir) => println!("  {:<12} {:>5}   ({})", "IR cut", ir.mode, ir.modes.join(", ")),
        None => println!("  (no IR cut filter setting)"),
    }
    Ok(())
}
