//! Pan, tilt, zoom and focus for Reolink cameras that have them (the E1
//! Zoom, the OMVI 3i's pan/tilt lens), through the web API, and what goes
//! with them: presets, patrol, guard position, auto-tracking, spotlight.
//!
//! Commands go to the lens shown (`SavedCamera::lens`, the API's channel).
//!
//! Held buttons need quick answers, so a worker thread keeps one logged-in
//! session while a camera is shown, and runs commands from a channel. It
//! logs out when the channel closes.
//!
//! What a camera can do is asked, not taken from GetAbility: fixed cameras
//! such as the RLC-810A claim supportZoom/supportFocus there, but reject
//! GetZoomFocus.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::camera::{Credentials, SavedCamera};
use crate::reolink_api::Session;

/// The patrol Lookout makes from the presets: its name on the camera, the
/// seconds at each stop, and the most stops Reolink's patrols take.
const PATROL_NAME: &str = "Lookout";
const PATROL_DWELL: i64 = 10;
const PATROL_STOPS: usize = 16;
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
    /// Spotlight brightness (min, max).
    pub spotlight: Option<(i64, i64)>,
}

/// The switches besides moving. None: the camera does not have it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Extras {
    /// Follows people, vehicles or animals by itself.
    pub tracking: Option<bool>,
    /// Going round its presets.
    pub patrol: Option<bool>,
    pub guard: Option<Guard>,
    pub spotlight: Option<Spotlight>,
}

/// A position the camera goes back to after being moved.
#[derive(Debug, Clone, PartialEq)]
pub struct Guard {
    /// A position is stored.
    pub set: bool,
    /// Go back there by itself after `timeout` seconds.
    pub enabled: bool,
    pub timeout: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Spotlight {
    pub on: bool,
    pub brightness: i64,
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
    Track(bool),
    Patrol(bool),
    /// Store the current view as the guard position, and return to it.
    SetGuard,
    /// Whether to return to the guard position by itself.
    GuardReturn(bool),
    GoToGuard,
    Spotlight(bool),
    SpotlightBrightness(i64),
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

    /// Commands that move the lens, which end a patrol.
    fn moves_lens(&self) -> bool {
        matches!(self, Command::Move(_) | Command::GoToPreset(_) | Command::GoToGuard)
    }

    /// Commands that change `Extras`.
    fn is_switch(&self) -> bool {
        matches!(
            self,
            Command::Track(_)
                | Command::Patrol(_)
                | Command::SetGuard
                | Command::GuardReturn(_)
                | Command::Spotlight(_)
                | Command::SpotlightBrightness(_)
        )
    }
}

pub enum Update {
    /// Connected; what the camera can do and where it is. `fingerprint` is
    /// set when the certificate was seen for the first time.
    Ready {
        abilities: Abilities,
        position: Position,
        presets: Vec<Preset>,
        extras: Extras,
        fingerprint: Option<String>,
    },
    Position(Position),
    /// The saved presets, after one was saved or deleted.
    Presets(Vec<Preset>),
    /// The switches as the camera now reports them.
    Extras(Extras),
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
    let channel = camera.lens;
    let ability = channel_ability(&session, &credentials.username, channel);
    let abilities = abilities(&session, channel, &ability);
    if !abilities.any() {
        let _ = updates.send_blocking(Update::Unavailable("no pan, tilt, zoom or focus".into()));
        let _ = session.logout();
        return;
    }
    let fingerprint = camera.tls_fingerprint.is_none().then(|| session.fingerprint().to_string());
    let position = position(&session, channel).unwrap_or_default();
    let mut focus =
        FocusState { switchable: abilities.autofocus_switch, autofocus: position.autofocus, zoomed: false };
    let presets = if abilities.presets { presets(&session, channel).unwrap_or_default() } else { Vec::new() };
    let extras = extras(&session, channel, &ability);
    if updates.send_blocking(Update::Ready { abilities, position, presets, extras, fingerprint }).is_err() {
        let _ = session.logout();
        return;
    }

    // The OMVI 3i patrols without ever reporting it: remember having started
    // one, and end it when the user moves the camera.
    let mut patrolling = false;
    while let Ok(command) = commands.recv_blocking() {
        let interrupted = patrolling && command.moves_lens();
        if interrupted {
            patrolling = execute(&session, channel, &Command::Patrol(false), &mut focus).is_err();
        }
        let mut result = execute(&session, channel, &command, &mut focus);
        // The session may have expired (Reolink leases last an hour).
        if result.as_ref().is_err_and(|e| format!("{e:#}").contains("login")) {
            match login() {
                Ok(fresh) => {
                    session = fresh;
                    result = execute(&session, channel, &command, &mut focus);
                }
                Err(err) => result = Err(err),
            }
        }
        let update = match result {
            Ok(update) => update,
            Err(err) => Some(Update::Failed(format!("{err:#}"))),
        };
        if let (Command::Patrol(on), false) = (&command, matches!(update, Some(Update::Failed(_)))) {
            patrolling = *on;
        }
        // Read back, also after a failure: the switch must show the truth.
        let switches = (interrupted || command.is_switch()).then(|| {
            let mut extras = self::extras(&session, channel, &ability);
            extras.patrol = extras.patrol.map(|running| running || patrolling);
            Update::Extras(extras)
        });
        if update.into_iter().chain(switches).any(|u| updates.send_blocking(u).is_err()) {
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
    fn set_autofocus(&mut self, session: &Session, channel: usize, on: bool) -> Result<()> {
        if self.switchable && self.autofocus != Some(on) {
            session
                .set("SetAutoFocus", json!({"AutoFocus": {"channel": channel, "disable": i64::from(!on)}}))?;
            self.autofocus = Some(on);
        }
        Ok(())
    }
}

/// Run one command; returns what changed, if the panel should know.
fn execute(
    session: &Session,
    channel: usize,
    command: &Command,
    focus: &mut FocusState,
) -> Result<Option<Update>> {
    match command {
        // A preset can change the zoom too: refocus after it.
        Command::ZoomTo(_) | Command::ZoomIn | Command::ZoomOut | Command::GoToPreset(_) => {
            focus.set_autofocus(session, channel, true)?;
            focus.zoomed = true;
        }
        Command::FocusTo(_) | Command::FocusNear | Command::FocusFar => {
            focus.set_autofocus(session, channel, false)?
        }
        _ => {}
    }
    match command {
        Command::ZoomTo(pos) | Command::FocusTo(pos) => {
            let op = if matches!(command, Command::ZoomTo(_)) { "ZoomPos" } else { "FocusPos" };
            session
                .set("StartZoomFocus", json!({"ZoomFocus": {"channel": channel, "op": op, "pos": pos}}))?;
            Ok(None) // The slider already shows where it is going.
        }
        Command::Stop => {
            session.set("PtzCtrl", json!({"channel": channel, "op": "Stop"}))?;
            // After a zoom, wait for the refocus so the focus slider is right.
            let refocusing = std::mem::take(&mut focus.zoomed) && focus.autofocus == Some(true);
            std::thread::sleep(if refocusing { REFOCUS } else { SETTLE });
            Ok(Some(Update::Position(position(session, channel)?)))
        }
        Command::GoToPreset(id) => {
            session.set("PtzCtrl", json!({"channel": channel, "op": "ToPos", "id": id, "speed": SPEED}))?;
            // Let it get there and refocus, then show where it is.
            std::thread::sleep(PRESET_TRAVEL);
            focus.zoomed = false;
            Ok(Some(Update::Position(position(session, channel)?)))
        }
        Command::SavePreset { id, name } => {
            let name: String = name.trim().chars().take(PRESET_NAME_MAX).collect();
            session.set(
                "SetPtzPreset",
                json!({"PtzPreset": {"channel": channel, "enable": 1, "id": id, "name": name}}),
            )?;
            Ok(Some(Update::Presets(presets(session, channel)?)))
        }
        Command::DeletePreset(id) => {
            session.set("SetPtzPreset", json!({"PtzPreset": {"channel": channel, "enable": 0, "id": id}}))?;
            Ok(Some(Update::Presets(presets(session, channel)?)))
        }
        Command::Track(on) => {
            set_tracking(session, channel, *on)?;
            Ok(None)
        }
        Command::Patrol(on) => {
            let id = if *on { prepare_patrol(session, channel)? } else { 0 };
            let op = if *on { "StartPatrol" } else { "StopPatrol" };
            session.set("PtzCtrl", json!({"channel": channel, "op": op, "id": id}))?;
            std::thread::sleep(SETTLE);
            Ok(None)
        }
        Command::SetGuard => {
            let timeout = read_guard(session, channel)?.timeout;
            session.set(
                "SetPtzGuard",
                json!({"PtzGuard": {"channel": channel, "cmdStr": "setPos", "bSaveCurrentPos": 1,
                                    "benable": 1, "bexistPos": 1, "timeout": timeout}}),
            )?;
            Ok(None)
        }
        Command::GuardReturn(on) => {
            let guard = read_guard(session, channel)?;
            session.set(
                "SetPtzGuard",
                json!({"PtzGuard": {"channel": channel, "benable": i64::from(*on),
                                    "bexistPos": i64::from(guard.set), "timeout": guard.timeout}}),
            )?;
            Ok(None)
        }
        Command::GoToGuard => {
            session.set("SetPtzGuard", json!({"PtzGuard": {"channel": channel, "cmdStr": "toPos"}}))?;
            Ok(None)
        }
        Command::Spotlight(on) => {
            session.set("SetWhiteLed", json!({"WhiteLed": {"channel": channel, "state": i64::from(*on)}}))?;
            Ok(None)
        }
        Command::SpotlightBrightness(bright) => {
            session.set("SetWhiteLed", json!({"WhiteLed": {"channel": channel, "bright": bright}}))?;
            Ok(None)
        }
        _ => {
            let op = command.op().expect("continuous commands have an op");
            session.set("PtzCtrl", json!({"channel": channel, "op": op, "speed": SPEED}))?;
            Ok(None)
        }
    }
}

/// What GetAbility says about one lens. It is documented as asked for a
/// user, which the OMVI 3i insists on; asking for a channel is the fallback.
fn channel_ability(session: &Session, username: &str, channel: usize) -> Value {
    session
        .get("GetAbility", json!({"User": {"userName": username}}), false)
        .or_else(|_| session.get("GetAbility", json!({"channel": channel}), false))
        .map(|r| r.value["Ability"]["abilityChn"][channel].clone())
        .unwrap_or(Value::Null)
}

fn permitted(ability: &Value, name: &str) -> bool {
    ability[name]["permit"].as_i64().unwrap_or(0) > 0
}

fn abilities(session: &Session, channel: usize, ability: &Value) -> Abilities {
    let param = json!({"channel": channel});
    let zoom_focus = session.get("GetZoomFocus", param.clone(), true).ok();
    let mut abilities = parse_abilities(
        zoom_focus.as_ref().and_then(|r| r.range.as_ref()),
        permitted(ability, "ptzCtrl"),
        permitted(ability, "disableAutoFocus"),
    );
    // Asked, like zoom and focus: the flag alone is not trusted.
    abilities.presets =
        permitted(ability, "ptzPreset") && session.get("GetPtzPreset", param.clone(), false).is_ok();
    if permitted(ability, "supportFLswitch") {
        let range = session.get("GetWhiteLed", param, true).ok().and_then(|r| r.range);
        abilities.spotlight = range.as_ref().and_then(|r| {
            let bright = &r["WhiteLed"]["bright"];
            Some((bright["min"].as_i64()?, bright["max"].as_i64()?))
        });
    }
    abilities
}

/// The switches as they are now; one the camera does not answer for is None.
fn extras(session: &Session, channel: usize, ability: &Value) -> Extras {
    let read = |flag: &str, cmd: &str| {
        permitted(ability, flag)
            .then(|| session.get(cmd, json!({"channel": channel}), false).ok())
            .flatten()
            .map(|r| r.value)
    };
    // Tracking, patrol and guard only make sense where the lens can move.
    let moves = permitted(ability, "ptzCtrl");
    Extras {
        tracking: read("aiTrack", "GetAiCfg").filter(|_| moves).and_then(|v| parse_tracking(&v)),
        patrol: read("ptzPatrol", "GetPtzPatrol").filter(|_| moves).map(|v| patrol_running(&v)),
        guard: moves.then(|| read_guard(session, channel).ok()).flatten(),
        spotlight: read("supportFLswitch", "GetWhiteLed").and_then(|v| parse_spotlight(&v)),
    }
}

/// Newer cameras switch tracking with bSmartTrack (their aiTrack stays 1).
fn parse_tracking(value: &Value) -> Option<bool> {
    value["bSmartTrack"].as_i64().or_else(|| value["aiTrack"].as_i64()).map(|on| on != 0)
}

fn set_tracking(session: &Session, channel: usize, on: bool) -> Result<()> {
    let now = session.get("GetAiCfg", json!({"channel": channel}), false)?.value;
    let switch = if now["bSmartTrack"].is_null() { "aiTrack" } else { "bSmartTrack" };
    session.set("SetAiCfg", json!({"channel": channel, switch: i64::from(on)}))?;
    Ok(())
}

fn parse_spotlight(value: &Value) -> Option<Spotlight> {
    let led = &value["WhiteLed"];
    Some(Spotlight { on: led["state"].as_i64()? != 0, brightness: led["bright"].as_i64()? })
}

fn read_guard(session: &Session, channel: usize) -> Result<Guard> {
    let reply = session.get("GetPtzGuard", json!({"channel": channel}), false)?;
    parse_guard(&reply.value).context("the camera reports no guard position settings")
}

fn parse_guard(value: &Value) -> Option<Guard> {
    let guard = &value["PtzGuard"];
    Some(Guard {
        set: guard["bexistPos"].as_i64()? != 0,
        enabled: guard["benable"].as_i64()? != 0,
        timeout: guard["timeout"].as_i64()?,
    })
}

fn patrol_running(value: &Value) -> bool {
    value["PtzPatrol"].as_array().is_some_and(|all| all.iter().any(|p| p["running"].as_i64() == Some(1)))
}

/// The patrol to start: one the user set up (e.g. in the Reolink app), or
/// else Lookout's own, going round all the presets.
fn prepare_patrol(session: &Session, channel: usize) -> Result<i64> {
    let patrols = session.get("GetPtzPatrol", json!({"channel": channel}), false)?.value;
    if let Some(id) = users_patrol(&patrols) {
        return Ok(id);
    }
    let presets = presets(session, channel)?;
    if presets.len() < 2 {
        bail!("save at least two presets first: a patrol goes round them");
    }
    let stops: Vec<Value> = presets
        .iter()
        .take(PATROL_STOPS)
        .map(|p| json!({"id": p.id, "dwellTime": PATROL_DWELL, "speed": SPEED}))
        .collect();
    session.set(
        "SetPtzPatrol",
        json!({"PtzPatrol": {"channel": channel, "enable": 1, "id": 0, "name": PATROL_NAME, "preset": stops}}),
    )?;
    Ok(0)
}

/// The first patrol with stops that is not Lookout's own. Only enabled
/// ones: the OMVI 3i shows one patrol's stops in every other slot too.
fn users_patrol(value: &Value) -> Option<i64> {
    value["PtzPatrol"]
        .as_array()?
        .iter()
        .filter(|p| p["enable"].as_i64() == Some(1) && p["name"].as_str() != Some(PATROL_NAME))
        .find(|p| p["preset"].as_array().is_some_and(|stops| !stops.is_empty()))
        .and_then(|p| p["id"].as_i64())
}

fn presets(session: &Session, channel: usize) -> Result<Vec<Preset>> {
    let reply = session.get("GetPtzPreset", json!({"channel": channel}), false)?;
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
    Abilities {
        zoom: range("zoom"),
        focus: range("focus"),
        pan_tilt,
        autofocus_switch,
        presets: false,
        spotlight: None,
    }
}

fn position(session: &Session, channel: usize) -> Result<Position> {
    let channel = json!({"channel": channel});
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
                presets: false,
                spotlight: None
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
    fn omvi_3i_switches() {
        // As the OMVI 3i PoE's pan/tilt lens answers.
        let ai = json!({"aiTrack": 1, "bSmartTrack": 0, "channel": 0});
        assert_eq!(parse_tracking(&ai), Some(false), "bSmartTrack is the switch");
        assert_eq!(parse_tracking(&json!({"aiTrack": 1})), Some(true));
        assert_eq!(parse_tracking(&json!({})), None);
        let guard = json!({"PtzGuard": {"benable": 0, "bexistPos": 0, "channel": 1, "timeout": 60}});
        assert_eq!(parse_guard(&guard), Some(Guard { set: false, enabled: false, timeout: 60 }));
        let led = json!({"WhiteLed": {"bright": 80, "channel": 1, "mode": 1, "state": 0}});
        assert_eq!(parse_spotlight(&led), Some(Spotlight { on: false, brightness: 80 }));
    }

    #[test]
    fn the_users_patrol_comes_first() {
        let stop = json!([{"id": 0, "dwellTime": 5, "speed": 32}]);
        let patrols = |name: &str| {
            json!({"PtzPatrol": [
                {"id": 0, "enable": 1, "name": name, "preset": stop, "running": 0},
                {"id": 1, "enable": 0, "name": "cruise2", "preset": stop, "running": 1}
            ]})
        };
        assert_eq!(users_patrol(&patrols("cruise1")), Some(0));
        assert_eq!(users_patrol(&patrols(PATROL_NAME)), None, "Lookout's own is made anew");
        assert!(patrol_running(&patrols("x")));
    }

    #[test]
    fn continuous_ops() {
        assert_eq!(Command::Move(Direction::Up).op(), Some("Up"));
        assert_eq!(Command::ZoomIn.op(), Some("ZoomInc"));
        assert_eq!(Command::FocusFar.op(), Some("FocusInc"));
        assert_eq!(Command::ZoomTo(3).op(), None);
    }

    /// For the tests on a real camera: LOOKOUT_TEST_PTZ is a saved
    /// camera's IP, LOOKOUT_TEST_LENS its lens (from 0).
    fn real_camera() -> (Session, usize, Value) {
        let host = std::env::var("LOOKOUT_TEST_PTZ").expect("LOOKOUT_TEST_PTZ is the camera's IP");
        let ch: usize = std::env::var("LOOKOUT_TEST_LENS").map_or(0, |l| l.parse().unwrap());
        let config = crate::config::Config::load().unwrap();
        let camera = config.cameras.iter().find(|c| c.host == host).expect("a saved camera").clone();
        let password = crate::secrets::lookup(&camera.id).unwrap().expect("a saved password");
        let credentials = Credentials { username: camera.username.clone(), password };
        let session = Session::login(&host, &credentials, camera.tls_fingerprint.as_deref()).unwrap();
        let ability = channel_ability(&session, &credentials.username, ch);
        assert!(!ability.is_null(), "without the abilities nothing could be put back");
        (session, ch, ability)
    }

    /// Runs commands and prints how they went.
    fn runner(session: &Session, ch: usize) -> impl FnMut(&str, Command) -> bool + '_ {
        let mut focus = FocusState { switchable: false, autofocus: None, zoomed: false };
        move |what, command| {
            let result = execute(session, ch, &command, &mut focus);
            println!("{what}: {}", result.as_ref().map_or_else(|e| format!("FAILED {e:#}"), |_| "ok".into()));
            result.is_ok()
        }
    }

    /// Prints what a real camera's lens can do. Changes nothing.
    #[test]
    #[ignore = "needs a real camera"]
    fn real_abilities() {
        let (session, ch, ability) = real_camera();
        println!("{:?}", abilities(&session, ch, &ability));
        println!("{:?}", extras(&session, ch, &ability));
    }

    /// Switches a real camera's spotlight on and dims it, then puts it back.
    #[test]
    #[ignore = "switches a real camera's light"]
    fn real_spotlight() {
        let (session, ch, ability) = real_camera();
        let light = || extras(&session, ch, &ability).spotlight;
        let before = light().expect("a spotlight");
        let mut run = runner(&session, ch);
        run("spotlight on", Command::Spotlight(true));
        std::thread::sleep(Duration::from_secs(1));
        let on = light();
        run("dim", Command::SpotlightBrightness(40));
        let dimmed = light();
        run("spotlight back", Command::Spotlight(before.on));
        run("brightness back", Command::SpotlightBrightness(before.brightness));
        let after = light();
        println!("light before {before:?}\n  on {on:?}\n  dimmed {dimmed:?}\n  after {after:?}");
        assert!(on.unwrap().on);
        assert_eq!(dimmed.unwrap().brightness, 40);
        assert_eq!(after, Some(before));
    }

    /// Moves a real camera, then puts its view and tracking back.
    #[test]
    #[ignore = "moves a real camera"]
    fn real_moves() {
        let (session, ch, ability) = real_camera();
        println!("{:?}", abilities(&session, ch, &ability));
        let before = extras(&session, ch, &ability);
        println!("before: {before:?}");
        let mut run = runner(&session, ch);
        let wait = |s: f64| std::thread::sleep(Duration::from_secs_f64(s));
        let at = || {
            let p = session.get("GetPtzCurPos", json!({"PtzCurPos": {"channel": ch}}), false).unwrap().value;
            (p["PtzCurPos"]["Ppos"].as_i64().unwrap(), p["PtzCurPos"]["Tpos"].as_i64().unwrap())
        };
        let now = || extras(&session, ch, &ability);

        // Tracking could move the camera meanwhile.
        run("tracking off", Command::Track(false));
        println!("  tracking {:?}", now().tracking);
        let used = presets(&session, ch).unwrap();
        let (a, b) = (62, 63);
        assert!(!used.iter().any(|p| p.id == a || p.id == b), "slots 62 and 63 are needed");
        let start = at();
        println!("start {start:?}");
        if run("save A", Command::SavePreset { id: a, name: "lookout test A".into() }) {
            for direction in [Direction::Right, Direction::Up, Direction::Left, Direction::Down] {
                run(&format!("move {direction:?}"), Command::Move(direction));
                wait(0.7);
                run("  stop", Command::Stop);
                println!("  at {:?}", at());
            }
            run("move Right", Command::Move(Direction::Right));
            wait(1.5);
            run("  stop", Command::Stop);
            println!("  at {:?}", at());
            run("save B", Command::SavePreset { id: b, name: "lookout test B".into() });
            run("go to A", Command::GoToPreset(a));
            println!("  at {:?}, started at {start:?}", at());

            if before.guard.as_ref().is_some_and(|g| !g.set) {
                run("set guard", Command::SetGuard);
                println!("  guard {:?}", now().guard);
                run("guard return off", Command::GuardReturn(false));
                println!("  guard {:?}", now().guard);
                run("go to B", Command::GoToPreset(b));
                println!("  at {:?}", at());
                run("go to guard", Command::GoToGuard);
                wait(4.0);
                println!("  at {:?}, guard set at {start:?}", at());
            }
            run("go to A", Command::GoToPreset(a));
            run("delete B", Command::DeletePreset(b));
            run("delete A", Command::DeletePreset(a));
        }
        if let Some(on) = before.tracking {
            run("tracking back", Command::Track(on));
        }
        println!("after: {:?} at {:?}, started at {start:?}", now(), at());
        println!("presets: {:?}", presets(&session, ch).unwrap());
        assert_eq!(now().tracking, before.tracking);
    }

    /// Patrols between two presets, then removes them and the patrol.
    /// Not at the same time as `real_moves`: run one by name.
    #[test]
    #[ignore = "moves a real camera"]
    fn real_patrol() {
        let (session, ch, ability) = real_camera();
        let before = extras(&session, ch, &ability);
        let patrols = session.get("GetPtzPatrol", json!({"channel": ch}), false).unwrap().value;
        assert_eq!(users_patrol(&patrols), None, "the user's own patrol is left alone");
        assert!(presets(&session, ch).unwrap().is_empty(), "the user's presets are left alone");
        let mut run = runner(&session, ch);
        let wait = |s: u64| std::thread::sleep(Duration::from_secs(s));
        run("tracking off", Command::Track(false));
        run("save A", Command::SavePreset { id: 62, name: "lookout test A".into() });
        run("move Right", Command::Move(Direction::Right));
        wait(1);
        run("stop", Command::Stop);
        run("save B", Command::SavePreset { id: 63, name: "lookout test B".into() });
        let started = run("patrol on", Command::Patrol(true));
        let mut seen = Vec::new();
        for _ in 0..5 {
            let p = session.get("GetPtzCurPos", json!({"PtzCurPos": {"channel": ch}}), false).unwrap().value;
            seen.push(p["PtzCurPos"]["Ppos"].as_i64().unwrap());
            wait(3);
        }
        let stopped = run("patrol off", Command::Patrol(false));
        run("go to A", Command::GoToPreset(62));
        let none =
            json!({"PtzPatrol": {"channel": ch, "enable": 0, "id": 0, "name": "cruise1", "preset": []}});
        println!("patrol cleared: {:?}", session.set("SetPtzPatrol", none).map(|_| ()));
        run("delete B", Command::DeletePreset(63));
        run("delete A", Command::DeletePreset(62));
        if let Some(on) = before.tracking {
            run("tracking back", Command::Track(on));
        }
        println!("pan while patrolling: {seen:?}");
        println!("now {:?}", extras(&session, ch, &ability));
        println!(
            "{}",
            session.get("GetPtzPatrol", json!({"channel": ch}), false).unwrap().value["PtzPatrol"][0]
        );
        assert!(started && stopped);
        // Not `running`: the OMVI 3i leaves that at 0.
        assert!(seen.iter().any(|pan| pan.abs_diff(seen[0]) > 50), "it moved");
    }
}
