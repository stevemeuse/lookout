//! Pan, tilt, zoom and focus for Reolink cameras that have them (the E1
//! Zoom), through the web API.
//!
//! Held buttons need quick answers, so a worker thread keeps one logged-in
//! session while a camera is shown, and runs commands from a channel. It
//! logs out when the channel closes.
//!
//! What a camera can do is asked, not taken from GetAbility: fixed cameras
//! such as the RLC-810A claim supportZoom/supportFocus there, but reject
//! GetZoomFocus.

use std::time::Duration;

use anyhow::Result;
use serde_json::{json, Value};

use crate::camera::{Credentials, SavedCamera};
use crate::reolink_api::Session;

/// PtzCtrl speed, 1–64.
const SPEED: i64 = 32;
/// After a move stops, the camera needs a moment before it reports where it is.
const SETTLE: Duration = Duration::from_millis(500);
/// Roughly how long the E1 Zoom takes to refocus after a zoom.
const REFOCUS: Duration = Duration::from_millis(2500);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Abilities {
    /// (min, max) positions.
    pub zoom: Option<(i64, i64)>,
    pub focus: Option<(i64, i64)>,
    pub pan_tilt: bool,
    /// Autofocus can be turned off (for manual focus).
    pub autofocus_switch: bool,
}

impl Abilities {
    pub fn any(&self) -> bool {
        self.zoom.is_some() || self.focus.is_some() || self.pan_tilt
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Position {
    pub zoom: Option<i64>,
    pub focus: Option<i64>,
    pub autofocus: Option<bool>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// Start moving; runs until `Stop`.
    Move(Direction),
    ZoomIn,
    ZoomOut,
    /// Focus nearer / farther (manual focus).
    FocusNear,
    FocusFar,
    Stop,
    ZoomTo(i64),
    FocusTo(i64),
}

impl Command {
    /// The PtzCtrl operation for continuous commands.
    fn op(self) -> Option<&'static str> {
        Some(match self {
            Command::Move(Direction::Left) => "Left",
            Command::Move(Direction::Right) => "Right",
            Command::Move(Direction::Up) => "Up",
            Command::Move(Direction::Down) => "Down",
            Command::ZoomIn => "ZoomInc",
            Command::ZoomOut => "ZoomDec",
            Command::FocusNear => "FocusDec",
            Command::FocusFar => "FocusInc",
            Command::Stop => "Stop",
            _ => return None,
        })
    }
}

pub enum Update {
    /// Connected; what the camera can do and where it is. `fingerprint` is
    /// set when the certificate was seen for the first time.
    Ready { abilities: Abilities, position: Position, fingerprint: Option<String> },
    Position(Position),
    /// The camera has no PTZ controls, or no Reolink web API: hide the panel.
    Unavailable(String),
    /// A command failed; the panel stays.
    Failed(String),
}

/// Connect to `camera` in a thread. Close the returned sender to stop.
pub fn start(camera: SavedCamera, credentials: Credentials) -> (async_channel::Sender<Command>, async_channel::Receiver<Update>) {
    let (commands, command_rx) = async_channel::unbounded();
    let (updates, update_rx) = async_channel::unbounded();
    std::thread::Builder::new()
        .name(format!("ptz {}", camera.host))
        .spawn(move || run(camera, credentials, command_rx, updates))
        .expect("can start a thread");
    (commands, update_rx)
}

fn run(
    camera: SavedCamera,
    credentials: Credentials,
    commands: async_channel::Receiver<Command>,
    updates: async_channel::Sender<Update>,
) {
    let login = || Session::login(&camera.host, &credentials, camera.tls_fingerprint.as_deref());
    let mut session = match login() {
        Ok(session) => session,
        Err(err) => {
            let _ = updates.send_blocking(Update::Unavailable(format!("{err:#}")));
            return;
        }
    };
    let abilities = abilities(&session);
    if !abilities.any() {
        let _ = updates.send_blocking(Update::Unavailable("no pan, tilt, zoom or focus".into()));
        let _ = session.logout();
        return;
    }
    let fingerprint = camera.tls_fingerprint.is_none().then(|| session.fingerprint().to_string());
    let position = position(&session).unwrap_or_default();
    let mut focus = FocusState { switchable: abilities.autofocus_switch, autofocus: position.autofocus, zoomed: false };
    if updates.send_blocking(Update::Ready { abilities, position, fingerprint }).is_err() {
        let _ = session.logout();
        return;
    }

    while let Ok(command) = commands.recv_blocking() {
        let mut result = execute(&session, command, &mut focus);
        // The session may have expired (Reolink leases last an hour).
        if result.as_ref().is_err_and(|e| format!("{e:#}").contains("login")) {
            match login() {
                Ok(fresh) => {
                    session = fresh;
                    result = execute(&session, command, &mut focus);
                }
                Err(err) => result = Err(err),
            }
        }
        let update = match result {
            Ok(Some(position)) => Update::Position(position),
            Ok(None) => continue,
            Err(err) => Update::Failed(format!("{err:#}")),
        };
        if updates.send_blocking(update).is_err() {
            break;
        }
    }
    let _ = session.logout();
}

/// Focus mode, managed by the commands: using the focus controls turns the
/// camera's autofocus off (it would fight them), zooming turns it back on,
/// and the zoom itself makes the camera refocus.
struct FocusState {
    /// The camera can turn autofocus off.
    switchable: bool,
    /// As last set or read; None if unknown.
    autofocus: Option<bool>,
    /// The zoom changed since the last Stop.
    zoomed: bool,
}

impl FocusState {
    fn set_autofocus(&mut self, session: &Session, on: bool) -> Result<()> {
        if self.switchable && self.autofocus != Some(on) {
            session.set("SetAutoFocus", json!({"AutoFocus": {"channel": 0, "disable": i64::from(!on)}}))?;
            self.autofocus = Some(on);
        }
        Ok(())
    }
}

/// Run one command; returns the new position when it may have changed.
fn execute(session: &Session, command: Command, focus: &mut FocusState) -> Result<Option<Position>> {
    match command {
        Command::ZoomTo(_) | Command::ZoomIn | Command::ZoomOut => {
            focus.set_autofocus(session, true)?;
            focus.zoomed = true;
        }
        Command::FocusTo(_) | Command::FocusNear | Command::FocusFar => focus.set_autofocus(session, false)?,
        _ => {}
    }
    match command {
        Command::ZoomTo(pos) | Command::FocusTo(pos) => {
            let op = if matches!(command, Command::ZoomTo(_)) { "ZoomPos" } else { "FocusPos" };
            session.set("StartZoomFocus", json!({"ZoomFocus": {"channel": 0, "op": op, "pos": pos}}))?;
            Ok(None) // The slider already shows where it is going.
        }
        Command::Stop => {
            session.set("PtzCtrl", json!({"channel": 0, "op": "Stop"}))?;
            // After a zoom, wait for the refocus so the focus slider is right.
            let refocusing = std::mem::take(&mut focus.zoomed) && focus.autofocus == Some(true);
            std::thread::sleep(if refocusing { REFOCUS } else { SETTLE });
            Ok(Some(position(session)?))
        }
        _ => {
            let op = command.op().expect("continuous commands have an op");
            session.set("PtzCtrl", json!({"channel": 0, "op": op, "speed": SPEED}))?;
            Ok(None)
        }
    }
}

fn abilities(session: &Session) -> Abilities {
    let channel = json!({"channel": 0});
    let ability = session
        .get("GetAbility", json!({"channel": 0}), false)
        .map(|r| r.value["Ability"]["abilityChn"][0].clone())
        .unwrap_or(Value::Null);
    let permitted = |name: &str| ability[name]["permit"].as_i64().unwrap_or(0) > 0;
    let zoom_focus = session.get("GetZoomFocus", channel, true).ok();
    parse_abilities(
        zoom_focus.as_ref().and_then(|r| r.range.as_ref()),
        permitted("ptzCtrl"),
        permitted("disableAutoFocus"),
    )
}

fn parse_abilities(zoom_focus_range: Option<&Value>, pan_tilt: bool, autofocus_switch: bool) -> Abilities {
    let range = |name: &str| {
        let r = &zoom_focus_range?["ZoomFocus"][name]["pos"];
        let (min, max) = (r["min"].as_i64()?, r["max"].as_i64()?);
        (min < max).then_some((min, max))
    };
    Abilities { zoom: range("zoom"), focus: range("focus"), pan_tilt, autofocus_switch }
}

fn position(session: &Session) -> Result<Position> {
    let channel = json!({"channel": 0});
    let zoom_focus = session.get("GetZoomFocus", channel.clone(), false).ok();
    let autofocus = session.get("GetAutoFocus", channel, false).ok();
    Ok(parse_position(zoom_focus.as_ref().map(|r| &r.value), autofocus.as_ref().map(|r| &r.value)))
}

fn parse_position(zoom_focus: Option<&Value>, autofocus: Option<&Value>) -> Position {
    let pos = |name: &str| zoom_focus?["ZoomFocus"][name]["pos"].as_i64();
    Position {
        zoom: pos("zoom"),
        focus: pos("focus"),
        autofocus: autofocus.and_then(|v| v["AutoFocus"]["disable"].as_i64()).map(|d| d == 0),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e1_zoom_abilities_and_position() {
        // As the E1 Zoom answers GetZoomFocus (with range) and GetAutoFocus.
        let range = json!({"ZoomFocus": {"channel": 0, "focus": {"pos": {"max": 211, "min": 0}},
                                          "zoom": {"pos": {"max": 32, "min": 0}}}});
        let abilities = parse_abilities(Some(&range), true, true);
        assert_eq!(abilities, Abilities { zoom: Some((0, 32)), focus: Some((0, 211)), pan_tilt: true, autofocus_switch: true });

        let value = json!({"ZoomFocus": {"channel": 0, "focus": {"pos": 154}, "zoom": {"pos": 0}}});
        let autofocus = json!({"AutoFocus": {"afType": 0, "channel": 0, "disable": 0}});
        assert_eq!(
            parse_position(Some(&value), Some(&autofocus)),
            Position { zoom: Some(0), focus: Some(154), autofocus: Some(true) }
        );
    }

    #[test]
    fn fixed_camera_has_nothing() {
        // The RLC-810A rejects GetZoomFocus and has no ptzCtrl.
        let abilities = parse_abilities(None, false, false);
        assert!(!abilities.any());
    }

    #[test]
    fn continuous_ops() {
        assert_eq!(Command::Move(Direction::Up).op(), Some("Up"));
        assert_eq!(Command::ZoomIn.op(), Some("ZoomInc"));
        assert_eq!(Command::FocusFar.op(), Some("FocusInc"));
        assert_eq!(Command::ZoomTo(3).op(), None);
    }
}
