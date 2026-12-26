//! Working out what to play for a saved camera: its password from the
//! keyring, then its stream URL from ONVIF (cached), falling back to
//! Reolink's fixed URL. Shared by the single view and the grid tiles.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gtk::gio;

use crate::camera::{Credentials, SavedCamera, StreamKind};
use crate::onvif::{self, CameraStreams, NotAuthorized};
use crate::reolink;
use crate::secrets;

/// ONVIF answers per camera id, shared so switching views or streams does
/// not ask the camera again.
pub type StreamCache = Rc<RefCell<HashMap<String, CameraStreams>>>;

pub struct Resolved {
    pub uri: String,
    /// For the status line, e.g. "Front · Reolink RLC-810A · 640x360 H264".
    pub description: String,
    pub credentials: Credentials,
}

#[derive(Debug)]
pub enum ResolveError {
    /// No password in the keyring for this camera.
    NoPassword,
    /// The camera refused the saved login.
    NotAuthorized,
    Other(String),
}

pub async fn resolve(
    camera: &SavedCamera,
    kind: StreamKind,
    cache: &StreamCache,
) -> Result<Resolved, ResolveError> {
    let id = camera.id.clone();
    let password = match gio::spawn_blocking(move || secrets::lookup(&id)).await {
        Ok(Ok(Some(password))) => password,
        Ok(Ok(None)) => return Err(ResolveError::NoPassword),
        Ok(Err(err)) => return Err(ResolveError::Other(format!("{err:#}"))),
        Err(_) => return Err(ResolveError::Other("the keyring lookup crashed".into())),
    };
    let credentials = Credentials { username: camera.username.clone(), password };

    if let Some(uri) = &camera.rtsp_url {
        return Ok(Resolved {
            uri: uri.clone(),
            description: format!("{} · {uri}", camera.name),
            credentials,
        });
    }

    let cached = cache.borrow().get(&camera.id).cloned();
    let streams = match cached {
        Some(streams) => streams,
        None => {
            let device_url = camera.onvif_url();
            let onvif_credentials = credentials.clone();
            match gio::spawn_blocking(move || onvif::get_streams(&device_url, &onvif_credentials)).await {
                Ok(Ok(streams)) => {
                    cache.borrow_mut().insert(camera.id.clone(), streams.clone());
                    streams
                }
                Ok(Err(err)) if err.downcast_ref::<NotAuthorized>().is_some() => {
                    return Err(ResolveError::NotAuthorized);
                }
                Ok(Err(err)) if is_timeout(&err) => {
                    // The camera is there but slow: ask again later rather
                    // than guess a URL (Reolink's fixed paths do not exist
                    // on every model, e.g. the doorbell's).
                    return Err(ResolveError::Other(format!("{err:#}")));
                }
                Ok(Err(err)) => {
                    // ONVIF may simply be turned off: try Reolink's fixed URL.
                    eprintln!("lookout: {}: ONVIF failed, trying Reolink's RTSP URL: {err:#}", camera.name);
                    let uri = reolink::rtsp_url(&camera.host, camera.lens, kind);
                    return Ok(Resolved {
                        description: format!("{} · {uri} (ONVIF failed: {err:#})", camera.name),
                        uri,
                        credentials,
                    });
                }
                Err(_) => return Err(ResolveError::Other("the ONVIF request crashed".into())),
            }
        }
    };

    let profile = streams
        .stream(camera.lens, kind)
        .ok_or_else(|| ResolveError::Other("the camera has no video stream".into()))?;
    Ok(Resolved {
        uri: profile.uri.clone(),
        description: format!(
            "{} · {} {} · {}x{} {}",
            camera.name,
            streams.info.manufacturer,
            streams.info.model,
            profile.width,
            profile.height,
            profile.encoding
        ),
        credentials,
    })
}

fn is_timeout(err: &anyhow::Error) -> bool {
    let text = format!("{err:#}").to_ascii_lowercase();
    text.contains("timeout") || text.contains("timed out")
}
