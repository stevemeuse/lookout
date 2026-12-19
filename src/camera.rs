//! Camera model shared by discovery, protocol and UI code.
//!
//! Passwords are not stored here: they will be kept in the system keyring
//! (Secret Service API) and looked up when a stream is opened.

/// Which of a camera's encoded streams to play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamKind {
    /// Full resolution: used in single view.
    Main,
    /// Low resolution: used for grid tiles.
    Sub,
}

#[derive(Debug, Clone)]
pub struct Credentials {
    pub username: String,
    pub password: String,
}
