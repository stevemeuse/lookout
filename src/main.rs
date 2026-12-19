mod camera;
mod discovery;
mod onvif;
mod reolink;
mod ui;
mod video;

use gtk::prelude::*;

const APP_ID: &str = "io.github.mpcam.MpCam";

fn main() -> anyhow::Result<()> {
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
