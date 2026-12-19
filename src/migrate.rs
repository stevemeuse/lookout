//! One-time move from mp-cam, the app's old name: the camera list from
//! `~/.config/mp-cam/` and each camera's password from the old keyring schema.
//!
//! The old file and keyring entries are left in place, so going back to an
//! old build still works; they can be deleted by hand. If any password cannot
//! be copied, nothing is written and the move is tried again next start.

use anyhow::{Context, Result};

use crate::config::{self, Config};
use crate::secrets;

pub fn from_mp_cam() -> Result<()> {
    let new_path = config::path();
    let old_path = gtk::glib::user_config_dir().join("mp-cam").join("cameras.toml");
    if new_path.exists() || !old_path.exists() {
        return Ok(());
    }
    let text = std::fs::read_to_string(&old_path)
        .with_context(|| format!("could not read {}", old_path.display()))?;
    let old: Config = toml::from_str(&text)
        .with_context(|| format!("{} is not a valid camera list", old_path.display()))?;

    let mut moved = 0;
    for camera in &old.cameras {
        if secrets::lookup(&camera.id)?.is_some() {
            continue; // Already copied by an earlier, interrupted attempt.
        }
        if let Some(password) = secrets::lookup_legacy(&camera.id)? {
            let label = format!("Lookout camera: {} ({})", camera.name, camera.host);
            secrets::store(&camera.id, &label, &password)?;
            moved += 1;
        }
    }
    old.save()?;
    eprintln!(
        "lookout: moved {} cameras and {moved} passwords over from mp-cam ({})",
        old.cameras.len(),
        old_path.display()
    );
    Ok(())
}
