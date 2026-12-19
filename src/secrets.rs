//! Camera passwords in the system keyring (Secret Service API, e.g. GNOME
//! Keyring or KWallet), keyed by the saved camera's id.
//!
//! These calls block on D-Bus (and may wait for the user to unlock the
//! keyring): run them off the GTK main thread.

use std::collections::HashMap;

use anyhow::{Context, Result};
use gtk::gio;
use libsecret::{Schema, SchemaAttributeType, SchemaFlags};

const SCHEMA_NAME: &str = "io.github.mpcam.Camera";
const ID_ATTRIBUTE: &str = "camera-id";

fn schema() -> Schema {
    Schema::new(
        SCHEMA_NAME,
        SchemaFlags::NONE,
        HashMap::from([(ID_ATTRIBUTE, SchemaAttributeType::String)]),
    )
}

/// `label` is what keyring managers such as Seahorse show for the entry.
pub fn store(camera_id: &str, label: &str, password: &str) -> Result<()> {
    libsecret::password_store_sync(
        Some(&schema()),
        HashMap::from([(ID_ATTRIBUTE, camera_id)]),
        Some(libsecret::COLLECTION_DEFAULT.as_str()),
        label,
        password,
        None::<&gio::Cancellable>,
    )
    .context("could not save the password in the keyring")
}

pub fn lookup(camera_id: &str) -> Result<Option<String>> {
    libsecret::password_lookup_sync(
        Some(&schema()),
        HashMap::from([(ID_ATTRIBUTE, camera_id)]),
        None::<&gio::Cancellable>,
    )
    .map(|p| p.map(|p| p.to_string()))
    .context("could not read the password from the keyring")
}

pub fn clear(camera_id: &str) -> Result<()> {
    libsecret::password_clear_sync(
        Some(&schema()),
        HashMap::from([(ID_ATTRIBUTE, camera_id)]),
        None::<&gio::Cancellable>,
    )
    .context("could not remove the password from the keyring")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Uses the real keyring: run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn store_lookup_clear() {
        let id = format!("mp-cam-test-{}", uuid::Uuid::new_v4());
        store(&id, "mp-cam test entry (safe to delete)", "s3cret").unwrap();
        assert_eq!(lookup(&id).unwrap().as_deref(), Some("s3cret"));
        clear(&id).unwrap();
        assert_eq!(lookup(&id).unwrap(), None);
    }
}
