//! Motion alerts: for each camera with alerts on, a background thread keeps
//! an ONVIF event subscription open and passes its events to the GTK main
//! loop, which highlights the camera's tile and sends desktop notifications.
//!
//! The Reolink doorbell reports motion (and lists, but on current firmware
//! does not send, person and visitor events): every kind is handled, so
//! rings and people show up if a camera does send them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gio, glib};

use crate::camera::{Credentials, SavedCamera};
use crate::onvif::NotAuthorized;
use crate::onvif_events::{Event, Subscription};
use crate::secrets;

const FIRST_RETRY: Duration = Duration::from_secs(5);
const MAX_RETRY: Duration = Duration::from_secs(60);
/// At most one motion/detection notification per camera in this time,
/// unless something more specific (e.g. a person after motion) comes up.
const NOTIFY_INTERVAL: Duration = Duration::from_secs(60);
/// Rings closer together than this are one ring.
const RING_INTERVAL: Duration = Duration::from_secs(10);

/// What an event is about, least to most important.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Kind {
    Motion,
    Animal,
    Vehicle,
    Package,
    Person,
    Ring,
}

impl Kind {
    /// From an event topic; None for events that are not activity
    /// (image too dark, configuration changed, ...).
    pub fn from_topic(topic: &str) -> Option<Kind> {
        let topic = topic.to_ascii_lowercase();
        let has = |words: &[&str]| words.iter().any(|w| topic.contains(w));
        if has(&["tamper", "dark", "configuration", "profile"]) {
            None
        } else if has(&["visitor", "doorbell", "callbutton"]) {
            Some(Kind::Ring)
        } else if has(&["people", "person", "human", "face"]) {
            Some(Kind::Person)
        } else if has(&["package", "parcel"]) {
            Some(Kind::Package)
        } else if has(&["vehicle", "car"]) {
            Some(Kind::Vehicle)
        } else if has(&["dogcat", "animal", "pet"]) {
            Some(Kind::Animal)
        } else if has(&["motion"]) {
            Some(Kind::Motion)
        } else {
            None
        }
    }

    /// Short text for the tile badge.
    pub fn label(self) -> &'static str {
        match self {
            Kind::Motion => "Motion",
            Kind::Animal => "Animal",
            Kind::Vehicle => "Vehicle",
            Kind::Package => "Package",
            Kind::Person => "Person",
            Kind::Ring => "Ringing",
        }
    }

    fn notification_title(self, camera: &str) -> String {
        match self {
            Kind::Ring => format!("Someone rang at {camera}"),
            Kind::Motion => format!("Motion at {camera}"),
            Kind::Animal => format!("Animal at {camera}"),
            Kind::Vehicle => format!("Vehicle at {camera}"),
            Kind::Package => format!("Package at {camera}"),
            Kind::Person => format!("Person at {camera}"),
        }
    }
}

/// One camera's activity: what is going on now, and when it last notified.
#[derive(Default)]
pub struct Activity {
    /// Active kinds, by topic (two topics can mean the same kind, e.g.
    /// Reolink's CellMotionDetector/Motion and VideoSource/MotionAlarm).
    active: HashMap<String, Kind>,
    last_notified: Option<(Instant, Kind)>,
    last_ring: Option<Instant>,
}

impl Activity {
    /// Apply an event; returns the kind to notify about, if any.
    pub fn update(&mut self, event: &Event, now: Instant) -> Option<Kind> {
        let kind = Kind::from_topic(&event.topic)?;
        let active = event.active()?;
        let was_active = self.active.values().any(|k| *k == kind);
        if active {
            self.active.insert(event.topic.clone(), kind);
        } else {
            self.active.remove(&event.topic);
        }
        // "Initialized" is the state when subscribing, not something new.
        if !active || was_active || event.operation != "Changed" {
            return None;
        }
        if kind == Kind::Ring {
            let recent = self.last_ring.is_some_and(|t| now.duration_since(t) < RING_INTERVAL);
            self.last_ring = Some(now);
            return (!recent).then_some(Kind::Ring);
        }
        let notify = match self.last_notified {
            Some((at, last)) => now.duration_since(at) >= NOTIFY_INTERVAL || kind > last,
            None => true,
        };
        if notify {
            self.last_notified = Some((now, kind));
        }
        notify.then_some(kind)
    }

    /// The most important kind going on now.
    pub fn current(&self) -> Option<Kind> {
        self.active.values().copied().max()
    }

    /// Forget the state (e.g. after the subscription was lost).
    fn clear_active(&mut self) {
        self.active.clear();
    }
}

/// Messages from a watcher thread.
enum Update {
    Event(Event),
    /// The subscription is lost; the thread reconnects by itself.
    Lost(String),
    /// The thread gave up (login refused, no password).
    Stopped(String),
}

/// Called with a camera id and its current activity (None: quiet).
pub type ActivityCallback = Rc<dyn Fn(&str, Option<Kind>)>;

pub struct Alerts {
    app: gtk::Application,
    watchers: RefCell<HashMap<String, Watcher>>,
    on_activity: ActivityCallback,
}

struct Watcher {
    camera: SavedCamera,
    stop: Arc<AtomicBool>,
}

impl Drop for Watcher {
    fn drop(&mut self) {
        // The thread notices within one pull and unsubscribes.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(app) = gio::Application::default() {
            app.withdraw_notification(&notification_id(&self.camera.id));
        }
    }
}

impl Alerts {
    pub fn new(app: &gtk::Application, on_activity: ActivityCallback) -> Rc<Self> {
        Rc::new(Self { app: app.clone(), watchers: RefCell::default(), on_activity })
    }

    /// Watch exactly the cameras with alerts on. Watchers whose camera's
    /// connection details changed are restarted, and `restart` (e.g. after
    /// its password was changed) in any case.
    pub fn sync(self: &Rc<Self>, cameras: &[SavedCamera], restart: Option<&str>) {
        let wanted: Vec<&SavedCamera> = cameras.iter().filter(|c| c.alerts).collect();
        let wanted_ids: HashSet<&str> = wanted.iter().map(|c| c.id.as_str()).collect();
        let mut stopped = Vec::new();
        self.watchers.borrow_mut().retain(|id, watcher| {
            let keep = wanted_ids.contains(id.as_str())
                && restart != Some(id.as_str())
                // A new name too: notifications carry it.
                && wanted.iter().any(|c| c.id == *id && c.same_connection(&watcher.camera) && c.name == watcher.camera.name);
            if !keep {
                stopped.push(id.clone());
            }
            keep
        });
        for id in stopped {
            (self.on_activity)(&id, None);
        }
        for camera in wanted {
            if !self.watchers.borrow().contains_key(&camera.id) {
                self.start(camera.clone());
            }
        }
    }

    fn start(self: &Rc<Self>, camera: SavedCamera) {
        let stop = Arc::new(AtomicBool::new(false));
        let (sender, receiver) = async_channel::unbounded();
        {
            let (camera, stop) = (camera.clone(), stop.clone());
            std::thread::Builder::new()
                .name(format!("events {}", camera.host))
                .spawn(move || watch(camera, stop, sender))
                .expect("can start a thread");
        }

        let alerts = Rc::downgrade(self);
        let (id, name) = (camera.id.clone(), camera.name.clone());
        let thread_stop = stop.clone();
        glib::spawn_future_local(async move {
            let mut activity = Activity::default();
            // Ends when the thread exits and drops its sender.
            while let Ok(update) = receiver.recv().await {
                let Some(alerts) = alerts.upgrade() else { break };
                if thread_stop.load(Ordering::Relaxed) {
                    break;
                }
                match update {
                    Update::Event(event) => {
                        let before = activity.current();
                        if let Some(kind) = activity.update(&event, Instant::now()) {
                            alerts.notify(&id, &name, kind);
                        }
                        if activity.current() != before {
                            (alerts.on_activity)(&id, activity.current());
                        }
                    }
                    Update::Lost(problem) => {
                        eprintln!("lookout: {name}: events: {problem}; reconnecting");
                        activity.clear_active();
                        (alerts.on_activity)(&id, None);
                    }
                    Update::Stopped(problem) => {
                        eprintln!("lookout: {name}: motion alerts stopped: {problem}");
                        (alerts.on_activity)(&id, None);
                    }
                }
            }
        });
        self.watchers.borrow_mut().insert(camera.id.clone(), Watcher { camera, stop });
    }

    fn notify(&self, id: &str, name: &str, kind: Kind) {
        let notification = gio::Notification::new(&kind.notification_title(name));
        notification.set_body(Some(&format!("{} · Click to watch", time_now())));
        notification.set_priority(if kind == Kind::Ring {
            gio::NotificationPriority::Urgent
        } else {
            gio::NotificationPriority::High
        });
        notification.set_icon(&gio::ThemedIcon::new("camera-web-symbolic"));
        notification.set_default_action_and_target_value("app.open-camera", Some(&id.to_variant()));
        // One notification per camera: a newer one replaces it.
        self.app.send_notification(Some(&notification_id(id)), &notification);
    }
}

fn notification_id(camera_id: &str) -> String {
    format!("activity-{camera_id}")
}

/// Local time as HH:MM:SS.
fn time_now() -> String {
    glib::DateTime::now_local().and_then(|t| t.format("%H:%M:%S")).map(|t| t.to_string()).unwrap_or_default()
}

/// The watcher thread: subscribe, pull until stopped, reconnect on errors.
fn watch(camera: SavedCamera, stop: Arc<AtomicBool>, sender: async_channel::Sender<Update>) {
    let credentials = match secrets::lookup(&camera.id) {
        Ok(Some(password)) => Credentials { username: camera.username.clone(), password },
        Ok(None) => {
            let _ = sender.send_blocking(Update::Stopped("no saved password".into()));
            return;
        }
        Err(err) => {
            let _ = sender.send_blocking(Update::Stopped(format!("{err:#}")));
            return;
        }
    };
    let device_url = camera.onvif_url();
    let mut delay = FIRST_RETRY;
    while !stop.load(Ordering::Relaxed) {
        let problem = match Subscription::create(&device_url, &credentials) {
            Ok(mut subscription) => {
                delay = FIRST_RETRY;
                loop {
                    if stop.load(Ordering::Relaxed) {
                        let _ = subscription.unsubscribe();
                        return;
                    }
                    match subscription.pull() {
                        Ok(events) => {
                            for event in events {
                                if sender.send_blocking(Update::Event(event)).is_err() {
                                    return; // The window is gone.
                                }
                            }
                        }
                        Err(err) => break err,
                    }
                }
            }
            Err(err) => err,
        };
        if problem.chain().any(|e| e.is::<NotAuthorized>()) {
            let _ = sender.send_blocking(Update::Stopped(format!("{problem:#}")));
            return;
        }
        if sender.send_blocking(Update::Lost(format!("{problem:#}"))).is_err() {
            return;
        }
        // Sleep in steps, to stop promptly.
        let until = Instant::now() + delay;
        while Instant::now() < until && !stop.load(Ordering::Relaxed) {
            std::thread::sleep(Duration::from_millis(250));
        }
        delay = (delay * 2).min(MAX_RETRY);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn event(topic: &str, operation: &str, active: bool) -> Event {
        Event {
            topic: topic.into(),
            time: None,
            operation: operation.into(),
            source: vec![],
            data: vec![("State".into(), active.to_string())],
        }
    }

    const MOTION: &str = "tns1:RuleEngine/CellMotionDetector/Motion";
    const MOTION_ALARM: &str = "tns1:VideoSource/MotionAlarm";
    const PERSON: &str = "tns1:RuleEngine/MyRuleDetector/PeopleDetect";
    const VISITOR: &str = "tns1:RuleEngine/MyRuleDetector/Visitor";

    #[test]
    fn kinds_from_doorbell_topics() {
        assert_eq!(Kind::from_topic(MOTION), Some(Kind::Motion));
        assert_eq!(Kind::from_topic(MOTION_ALARM), Some(Kind::Motion));
        assert_eq!(Kind::from_topic(PERSON), Some(Kind::Person));
        assert_eq!(Kind::from_topic("tns1:RuleEngine/MyRuleDetector/FaceDetect"), Some(Kind::Person));
        assert_eq!(Kind::from_topic(VISITOR), Some(Kind::Ring));
        assert_eq!(Kind::from_topic("tns1:RuleEngine/MyRuleDetector/VehicleDetect"), Some(Kind::Vehicle));
        assert_eq!(Kind::from_topic("tns1:RuleEngine/MyRuleDetector/DogCatDetect"), Some(Kind::Animal));
        assert_eq!(Kind::from_topic("tns1:RuleEngine/MyRuleDetector/Package"), Some(Kind::Package));
        assert_eq!(Kind::from_topic("tns1:VideoSource/ImageTooDark/ImagingService"), None);
        assert_eq!(Kind::from_topic("tns1:Media/ConfigurationChanged"), None);
    }

    #[test]
    fn notifies_once_for_motion_reported_twice() {
        // Reolink sends each motion change on two topics at once.
        let mut activity = Activity::default();
        let t = Instant::now();
        assert_eq!(activity.update(&event(MOTION, "Changed", true), t), Some(Kind::Motion));
        assert_eq!(activity.update(&event(MOTION_ALARM, "Changed", true), t), None);
        assert_eq!(activity.current(), Some(Kind::Motion));
        activity.update(&event(MOTION, "Changed", false), t);
        assert_eq!(activity.current(), Some(Kind::Motion), "still on the other topic");
        activity.update(&event(MOTION_ALARM, "Changed", false), t);
        assert_eq!(activity.current(), None);
    }

    #[test]
    fn initial_state_does_not_notify() {
        let mut activity = Activity::default();
        assert_eq!(activity.update(&event(MOTION, "Initialized", true), Instant::now()), None);
        assert_eq!(activity.current(), Some(Kind::Motion));
    }

    #[test]
    fn motion_notifies_at_most_once_a_minute() {
        let mut activity = Activity::default();
        let t = Instant::now();
        let on = event(MOTION, "Changed", true);
        let off = event(MOTION, "Changed", false);
        assert_eq!(activity.update(&on, t), Some(Kind::Motion));
        activity.update(&off, t + Duration::from_secs(12));
        // The walk-past test: motion again 27 s and 53 s later.
        assert_eq!(activity.update(&on, t + Duration::from_secs(27)), None);
        activity.update(&off, t + Duration::from_secs(51));
        assert_eq!(activity.update(&on, t + Duration::from_secs(53)), None);
        activity.update(&off, t + Duration::from_secs(69));
        assert_eq!(activity.update(&on, t + Duration::from_secs(61 + 10)), Some(Kind::Motion));
    }

    #[test]
    fn person_after_motion_and_rings_still_notify() {
        let mut activity = Activity::default();
        let t = Instant::now();
        assert_eq!(activity.update(&event(MOTION, "Changed", true), t), Some(Kind::Motion));
        let t2 = t + Duration::from_secs(3);
        assert_eq!(activity.update(&event(PERSON, "Changed", true), t2), Some(Kind::Person));
        assert_eq!(activity.current(), Some(Kind::Person));
        assert_eq!(activity.update(&event(VISITOR, "Changed", true), t2), Some(Kind::Ring));
        activity.update(&event(VISITOR, "Changed", false), t2 + Duration::from_secs(1));
        // A second press right away is the same ring.
        assert_eq!(activity.update(&event(VISITOR, "Changed", true), t2 + Duration::from_secs(4)), None);
        activity.update(&event(VISITOR, "Changed", false), t2 + Duration::from_secs(5));
        assert_eq!(
            activity.update(&event(VISITOR, "Changed", true), t2 + Duration::from_secs(30)),
            Some(Kind::Ring)
        );
    }
}
