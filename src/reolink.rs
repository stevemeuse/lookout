//! Reolink-specific support.
//!
//! For now this only builds the camera's well-known RTSP URLs. The Reolink
//! HTTP API (clip search and playback, settings) comes later.

use crate::camera::StreamKind;

pub const RTSP_PORT: u16 = 554;

/// The RTSP URL of a Reolink camera's H.264 stream, for a lens from 0.
///
/// Credentials are deliberately not put in the URL: they are passed to
/// `rtspsrc` as properties so that they never appear in logs.
pub fn rtsp_url(host: &str, lens: usize, kind: StreamKind) -> String {
    let suffix = match kind {
        StreamKind::Main => "main",
        StreamKind::Sub => "sub",
    };
    format!("rtsp://{host}:{RTSP_PORT}/h264Preview_{:02}_{suffix}", lens + 1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_main_and_sub_urls() {
        assert_eq!(rtsp_url("192.0.2.20", 0, StreamKind::Main), "rtsp://192.0.2.20:554/h264Preview_01_main");
        assert_eq!(rtsp_url("192.0.2.20", 0, StreamKind::Sub), "rtsp://192.0.2.20:554/h264Preview_01_sub");
        assert_eq!(rtsp_url("192.0.2.20", 1, StreamKind::Sub), "rtsp://192.0.2.20:554/h264Preview_02_sub");
    }
}
