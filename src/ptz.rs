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
/// Roughly how long the E1 Zoom takes to reach a preset and refocus.
const PRESET_TRAVEL: Duration = Duration::from_millis(4000);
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
    /// The camera can store and go to presets.
    pub presets: bool,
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

/// A saved camera position (Reolink keeps 64 slots, numbered 0–63).
#[derive(Debug, Clone, PartialEq)]
pub struct Preset {
    pub id: i64,
    pub name: String,
}

/// Reolink's limit for preset names.
pub const PRESET_NAME_MAX: usize = 31;

#[derive(Debug, Clone, PartialEq)]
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
    GoToPreset(i64),
    /// Store the current view in a slot (a new one, or over an old one).
    SavePreset {
        id: i64,
        name: String,
    },
    DeletePreset(i64),
}

impl Command {
    /// The PtzCtrl operation for continuous commands.
    fn op(&self) -> Option<&'static str> {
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
    Ready {
        abilities: Abilities,
        position: Position,
        presets: Vec<Preset>,
        fingerprint: Option<String>,
    },
    Position(Position),
    /// The saved presets, after one was saved or deleted.
    Presets(Vec<Preset>),
    /// The camera has no PTZ controls, or no Reolink web API: hide the panel.
    Unavailable(String),
    /// A command failed; the panel stays.
    Failed(String),
}

/// Connect to `camera` in a thread. Close the returned sender to stop.
pub fn start(
    camera: SavedCamera,
    credentials: Credentials,
) -> (async_channel::Sender<Command>, async_channel::Receiver<Update>) {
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
    let mut focus =
        FocusState { switchable: abilities.autofocus_switch, autofocus: position.autofocus, zoomed: false };
    let presets = if abilities.presets { presets(&session).unwrap_or_default() } else { Vec::new() };
    if updates.send_blocking(Update::Ready { abilities, position, presets, fingerprint }).is_err() {
        let _ = session.logout();
        return;
    }

    while let Ok(command) = commands.recv_blocking() {
        let mut result = execute(&session, &command, &mut focus);
        // The session may have expired (Reolink leases last an hour).
        if result.as_ref().is_err_and(|e| format!("{e:#}").contains("login")) {
            match login() {
                Ok(fresh) => {
                    session = fresh;
                    result = execute(&session, &command, &mut focus);
                }
                Err(err) => result = Err(err),
            }
        }
        let update = match result {
            Ok(Some(update)) => update,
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

/// Run one command; returns what changed, if the panel should know.
fn execute(session: &Session, command: &Command, focus: &mut FocusState) -> Result<Option<Update>> {
    match command {
        // A preset can change the zoom too: refocus after it.
        Command::ZoomTo(_) | Command::ZoomIn | Command::ZoomOut | Command::GoToPreset(_) => {
            focus.set_autofocus(session, true)?;
            focus.zoomed = true;
        }
        Command::FocusTo(_) | Command::FocusNear | Command::FocusFar => {
            focus.set_autofocus(session, false)?
        }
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
            Ok(Some(Update::Position(position(session)?)))
        }
        Command::GoToPreset(id) => {
            session.set("PtzCtrl", json!({"channel": 0, "op": "ToPos", "id": id, "speed": SPEED}))?;
            // Let it get there and refocus, then show where it is.
            std::thread::sleep(PRESET_TRAVEL);
            focus.zoomed = false;
            Ok(Some(Update::Position(position(session)?)))
        }
        Command::SavePreset { id, name } => {
            let name: String = name.trim().chars().take(PRESET_NAME_MAX).collect();
            session.set(
                "SetPtzPreset",
                json!({"PtzPreset": {"channel": 0, "enable": 1, "id": id, "name": name}}),
            )?;
            Ok(Some(Update::Presets(presets(session)?)))
        }
        Command::DeletePreset(id) => {
            session.set("SetPtzPreset", json!({"PtzPreset": {"channel": 0, "enable": 0, "id": id}}))?;
            Ok(Some(Update::Presets(presets(session)?)))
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
    let mut abilities = parse_abilities(
        zoom_focus.as_ref().and_then(|r| r.range.as_ref()),
        permitted("ptzCtrl"),
        permitted("disableAutoFocus"),
    );
    // Asked, like zoom and focus: the flag alone is not trusted.
    abilities.presets =
        permitted("ptzPreset") && session.get("GetPtzPreset", json!({"channel": 0}), false).is_ok();
    abilities
}

fn presets(session: &Session) -> Result<Vec<Preset>> {
    let reply = session.get("GetPtzPreset", json!({"channel": 0}), false)?;
    Ok(parse_presets(&reply.value))
}

/// The slots in use, in slot order.
fn parse_presets(value: &Value) -> Vec<Preset> {
    value["PtzPreset"]
        .as_array()
        .map(|slots| {
            slots
                .iter()
                .filter(|p| p["enable"].as_i64() == Some(1))
                .filter_map(|p| Some(Preset { id: p["id"].as_i64()?, name: p["name"].as_str()?.to_string() }))
                .collect()
        })
        .unwrap_or_default()
}

/// The first free slot, if any.
pub fn free_slot(presets: &[Preset]) -> Option<i64> {
    (0..64).find(|id| !presets.iter().any(|p| p.id == *id))
}

fn parse_abilities(zoom_focus_range: Option<&Value>, pan_tilt: bool, autofocus_switch: bool) -> Abilities {
    let range = |name: &str| {
        let r = &zoom_focus_range?["ZoomFocus"][name]["pos"];
        let (min, max) = (r["min"].as_i64()?, r["max"].as_i64()?);
        (min < max).then_some((min, max))
    };
    Abilities { zoom: range("zoom"), focus: range("focus"), pan_tilt, autofocus_switch, presets: false }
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
        assert_eq!(
            abilities,
            Abilities {
                zoom: Some((0, 32)),
                focus: Some((0, 211)),
                pan_tilt: true,
                autofocus_switch: true,
                presets: false
            }
        );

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
    fn presets_in_use_and_free_slots() {
        let value = json!({"PtzPreset": [
            {"channel": 0, "enable": 1, "id": 0, "imgName": "", "name": "Door"},
            {"channel": 0, "enable": 0, "id": 1, "imgName": "", "name": "pos2"},
            {"channel": 0, "enable": 1, "id": 2, "imgName": "", "name": "Bench"}
        ]});
        let presets = parse_presets(&value);
        assert_eq!(presets, [Preset { id: 0, name: "Door".into() }, Preset { id: 2, name: "Bench".into() }]);
        assert_eq!(free_slot(&presets), Some(1));
        let full: Vec<Preset> = (0..64).map(|id| Preset { id, name: String::new() }).collect();
        assert_eq!(free_slot(&full), None);
    }

    #[test]
    fn continuous_ops() {
        assert_eq!(Command::Move(Direction::Up).op(), Some("Up"));
        assert_eq!(Command::ZoomIn.op(), Some("ZoomInc"));
        assert_eq!(Command::FocusFar.op(), Some("FocusInc"));
        assert_eq!(Command::ZoomTo(3).op(), None);
    }
}
