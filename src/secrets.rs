//! Camera passwords in the system keyring (Secret Service API, e.g. GNOME
//! Keyring or KWallet), keyed by the saved camera's id.
//!
//! These calls block on D-Bus (and may wait for the user to unlock the
//! keyring): run them off the GTK main thread.
//!
//! libsecret is not safe to call from several threads at once: concurrent
//! first calls race to register its GTypes ("cannot register existing type
//! 'SecretSchemaAttributeType'") and lookups then silently find nothing.
//! The grid starts all tiles together, so every call takes `LOCK`.

use std::collections::HashMap;
use std::sync::Mutex;

use anyhow::{Context, Result};
use gtk::gio;
use libsecret::{Schema, SchemaAttributeType, SchemaFlags};

static LOCK: Mutex<()> = Mutex::new(());

fn lock() -> std::sync::MutexGuard<'static, ()> {
    // A panic while holding the lock leaves nothing inconsistent here.
    LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

const SCHEMA_NAME: &str = "io.github.lookout.Camera";
/// The schema used before the app was renamed from mp-cam (see `migrate`).
const LEGACY_SCHEMA_NAME: &str = "io.github.mpcam.Camera";
const ID_ATTRIBUTE: &str = "camera-id";

fn schema() -> Schema {
    schema_named(SCHEMA_NAME)
}

fn schema_named(name: &str) -> Schema {
    Schema::new(
        name,
        SchemaFlags::NONE,
        HashMap::from([(ID_ATTRIBUTE, SchemaAttributeType::String)]),
    )
}

/// `label` is what keyring managers such as Seahorse show for the entry.
pub fn store(camera_id: &str, label: &str, password: &str) -> Result<()> {
    let _guard = lock();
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
    let _guard = lock();
    libsecret::password_lookup_sync(
        Some(&schema()),
        HashMap::from([(ID_ATTRIBUTE, camera_id)]),
        None::<&gio::Cancellable>,
    )
    .map(|p| p.map(|p| p.to_string()))
    .context("could not read the password from the keyring")
}

/// A password saved by mp-cam, the app's old name.
pub fn lookup_legacy(camera_id: &str) -> Result<Option<String>> {
    let _guard = lock();
    libsecret::password_lookup_sync(
        Some(&schema_named(LEGACY_SCHEMA_NAME)),
        HashMap::from([(ID_ATTRIBUTE, camera_id)]),
        None::<&gio::Cancellable>,
    )
    .map(|p| p.map(|p| p.to_string()))
    .context("could not read the old password from the keyring")
}

pub fn clear(camera_id: &str) -> Result<()> {
    let _guard = lock();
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
        let id = format!("lookout-test-{}", uuid::Uuid::new_v4());
        store(&id, "Lookout test entry (safe to delete)", "s3cret").unwrap();
        assert_eq!(lookup(&id).unwrap().as_deref(), Some("s3cret"));
        clear(&id).unwrap();
        assert_eq!(lookup(&id).unwrap(), None);
    }

    /// Regression test: parallel *first* calls used to break libsecret, so
    /// nothing may touch the keyring before the threads start. Run it on
    /// its own: `cargo test parallel_first_calls -- --ignored`.
    #[test]
    #[ignore]
    fn parallel_first_calls() {
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(16));
        let threads: Vec<_> = (0..16)
            .map(|i| {
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let id = format!("lookout-test-{}", uuid::Uuid::new_v4());
                    let password = format!("pw{i}");
                    barrier.wait();
                    let stored = store(&id, "Lookout test entry (safe to delete)", &password);
                    let found = lookup(&id);
                    let _ = clear(&id);
                    (stored.is_ok(), found.ok().flatten() == Some(password))
                })
            })
            .collect();
        let results: Vec<_> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        assert!(results.iter().all(|&(stored, found)| stored && found), "{results:?}");
    }
}
