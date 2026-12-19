//! ONVIF events through a pull-point subscription (motion, person,
//! doorbell visitor, ...).
//!
//! CreatePullPointSubscription returns a subscription address; PullMessages
//! on it waits up to a timeout and returns whatever happened meanwhile.
//! The subscription expires unless renewed, and is cancelled with
//! Unsubscribe. All calls block: run them off the GTK main thread.

use std::time::Duration;

use anyhow::{Context, Result};
use roxmltree::Node;

use crate::camera::Credentials;
use crate::onvif::{child, descendant, text_at, xml_escape, Client};

/// How long one PullMessages call may wait for events.
pub const PULL_WAIT: Duration = Duration::from_secs(10);
/// Subscription lifetime; renewed well before it runs out.
const LIFETIME_SECS: u64 = 120;

const GET_EVENTS_CAPABILITIES: &str =
    "<tds:GetCapabilities><tds:Category>Events</tds:Category></tds:GetCapabilities>";

/// One event, e.g. topic `tns1:RuleEngine/CellMotionDetector/Motion` with
/// data `IsMotion = true`.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub topic: String,
    /// The camera's timestamp (UTC, ISO 8601), if given.
    pub time: Option<String>,
    /// "Initialized" (current state when subscribing), "Changed" or "Deleted".
    pub operation: String,
    /// Which part of the camera it came from, e.g. `VideoSourceConfigurationToken`.
    pub source: Vec<(String, String)>,
    /// The values, e.g. `IsMotion = true`, `State = true`.
    pub data: Vec<(String, String)>,
}

impl Event {
    /// The topic without its namespace prefixes, e.g. `RuleEngine/CellMotionDetector/Motion`.
    pub fn short_topic(&self) -> String {
        self.topic
            .split('/')
            .map(|part| part.rsplit(':').next().unwrap_or(part))
            .collect::<Vec<_>>()
            .join("/")
    }

    /// The first boolean value in the data (IsMotion, State, ...), if any.
    pub fn active(&self) -> Option<bool> {
        self.data.iter().find_map(|(_, value)| match value.to_ascii_lowercase().as_str() {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        })
    }
}

pub struct Subscription {
    client: Client,
    /// Where PullMessages, Renew and Unsubscribe go.
    address: String,
    /// Pulls since the last renewal.
    pulls_since_renew: u32,
    unsubscribed: bool,
}

impl Subscription {
    pub fn create(device_url: &str, credentials: &Credentials) -> Result<Self> {
        // The HTTP timeout must outlast the camera's wait in PullMessages.
        let mut client = Client::with_timeout(credentials.clone(), PULL_WAIT + Duration::from_secs(10));
        client.sync_clock(device_url);
        let events_url = event_service_url(&client, device_url)?;
        let body = format!(
            "<tev:CreatePullPointSubscription><tev:InitialTerminationTime>PT{LIFETIME_SECS}S\
             </tev:InitialTerminationTime></tev:CreatePullPointSubscription>"
        );
        let action =
            "http://www.onvif.org/ver10/events/wsdl/EventPortType/CreatePullPointSubscriptionRequest";
        let reply = client.call_with_headers(&events_url, &body, true, &addressing(action, &events_url))?;
        let address =
            parse_subscription_address(&reply).context("the camera did not return a subscription address")?;
        Ok(Self { client, address, pulls_since_renew: 0, unsubscribed: false })
    }

    /// Wait up to `PULL_WAIT` for events. Renews the subscription as needed.
    pub fn pull(&mut self) -> Result<Vec<Event>> {
        // Each pull takes up to PULL_WAIT: renew at about half the lifetime.
        if u64::from(self.pulls_since_renew) * PULL_WAIT.as_secs() >= LIFETIME_SECS / 2 {
            self.renew()?;
        }
        self.pulls_since_renew += 1;
        let body = format!(
            "<tev:PullMessages><tev:Timeout>PT{}S</tev:Timeout><tev:MessageLimit>64</tev:MessageLimit></tev:PullMessages>",
            PULL_WAIT.as_secs()
        );
        let action = "http://www.onvif.org/ver10/events/wsdl/PullPointSubscription/PullMessagesRequest";
        let reply =
            self.client.call_with_headers(&self.address, &body, true, &addressing(action, &self.address))?;
        Ok(parse_events(&reply))
    }

    fn renew(&mut self) -> Result<()> {
        let body = format!(
            "<wsnt:Renew><wsnt:TerminationTime>PT{LIFETIME_SECS}S</wsnt:TerminationTime></wsnt:Renew>"
        );
        let action = "http://docs.oasis-open.org/wsn/bw-2/SubscriptionManager/RenewRequest";
        self.client
            .call_with_headers(&self.address, &body, true, &addressing(action, &self.address))
            .context("renewing the event subscription failed")?;
        self.pulls_since_renew = 0;
        Ok(())
    }

    pub fn unsubscribe(mut self) -> Result<()> {
        self.unsubscribed = true;
        self.send_unsubscribe()
    }

    fn send_unsubscribe(&self) -> Result<()> {
        let action = "http://docs.oasis-open.org/wsn/bw-2/SubscriptionManager/UnsubscribeRequest";
        self.client
            .call_with_headers(&self.address, "<wsnt:Unsubscribe/>", true, &addressing(action, &self.address))
            .map(|_| ())
    }
}

impl Drop for Subscription {
    /// Best effort: cameras allow only a few subscriptions at once.
    fn drop(&mut self) {
        if !self.unsubscribed {
            let _ = self.send_unsubscribe();
        }
    }
}

/// The topics the camera can report, e.g. `RuleEngine/CellMotionDetector/Motion`.
pub fn topics(device_url: &str, credentials: &Credentials) -> Result<Vec<String>> {
    let mut client = Client::new(credentials.clone());
    client.sync_clock(device_url);
    let events_url = event_service_url(&client, device_url)?;
    let action = "http://www.onvif.org/ver10/events/wsdl/EventPortType/GetEventPropertiesRequest";
    let reply = client.call_with_headers(
        &events_url,
        "<tev:GetEventProperties/>",
        true,
        &addressing(action, &events_url),
    )?;
    Ok(parse_topics(&reply))
}

fn event_service_url(client: &Client, device_url: &str) -> Result<String> {
    let reply = client.call(device_url, GET_EVENTS_CAPABILITIES, true)?;
    let doc = roxmltree::Document::parse(&reply).context("the camera sent invalid XML")?;
    let events = descendant(doc.root(), "Events").context("the camera has no event service")?;
    text_at(events, &["XAddr"]).filter(|x| !x.is_empty()).context("the camera has no event service address")
}

fn addressing(action: &str, to: &str) -> String {
    format!("<wsa:Action>{}</wsa:Action><wsa:To>{}</wsa:To>", xml_escape(action), xml_escape(to))
}

fn parse_subscription_address(xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let reference = descendant(doc.root(), "SubscriptionReference")?;
    text_at(reference, &["Address"]).filter(|a| !a.is_empty())
}

fn parse_events(xml: &str) -> Vec<Event> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    doc.descendants()
        .filter(|n| n.tag_name().name() == "NotificationMessage")
        .filter_map(|notification| {
            let topic = text_at(notification, &["Topic"])?;
            // The payload is Message/Message (the outer one is the wrapper).
            let message = child(notification, "Message")
                .and_then(|m| child(m, "Message"))
                .or_else(|| child(notification, "Message"))?;
            let items = |section: &str| -> Vec<(String, String)> {
                child(message, section)
                    .map(|s| {
                        s.children()
                            .filter(|n| n.tag_name().name() == "SimpleItem")
                            .filter_map(|n| {
                                Some((n.attribute("Name")?.to_string(), n.attribute("Value")?.to_string()))
                            })
                            .collect()
                    })
                    .unwrap_or_default()
            };
            Some(Event {
                topic,
                time: message.attribute("UtcTime").map(String::from),
                operation: message.attribute("PropertyOperation").unwrap_or("Changed").to_string(),
                source: items("Source"),
                data: items("Data"),
            })
        })
        .collect()
}

/// Flatten the TopicSet tree into paths of the elements marked as topics.
fn parse_topics(xml: &str) -> Vec<String> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    let Some(topic_set) = descendant(doc.root(), "TopicSet") else { return Vec::new() };
    let mut topics = Vec::new();
    collect_topics(topic_set, &mut Vec::new(), &mut topics);
    topics
}

fn collect_topics(node: Node, path: &mut Vec<String>, out: &mut Vec<String>) {
    for element in node.children().filter(|n| n.is_element()) {
        // Below a topic there is only its message description.
        if element.tag_name().name() == "MessageDescription" {
            continue;
        }
        path.push(element.tag_name().name().to_string());
        let is_topic = element.attributes().any(|a| a.name() == "topic" && a.value() == "true");
        if is_topic {
            out.push(path.join("/"));
        }
        collect_topics(element, path, out);
        path.pop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Replies written for these tests in the usual ONVIF shape.

    #[test]
    fn parses_pull_messages_reply() {
        let xml = r#"<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tns1="http://www.onvif.org/ver10/topics"><env:Body><tev:PullMessagesResponse>
<tev:CurrentTime>2026-12-19T15:00:00Z</tev:CurrentTime>
<wsnt:NotificationMessage><wsnt:Topic Dialect="http://www.onvif.org/ver10/tev/topicExpression/ConcreteSet">tns1:RuleEngine/CellMotionDetector/Motion</wsnt:Topic>
<wsnt:Message><tt:Message UtcTime="2026-12-19T14:59:58Z" PropertyOperation="Changed">
<tt:Source><tt:SimpleItem Name="VideoSourceConfigurationToken" Value="000"/></tt:Source>
<tt:Data><tt:SimpleItem Name="IsMotion" Value="true"/></tt:Data>
</tt:Message></wsnt:Message></wsnt:NotificationMessage>
<wsnt:NotificationMessage><wsnt:Topic>tns1:RuleEngine/MyRuleDetector/Visitor</wsnt:Topic>
<wsnt:Message><tt:Message UtcTime="2026-12-19T14:59:59Z" PropertyOperation="Initialized">
<tt:Data><tt:SimpleItem Name="State" Value="false"/></tt:Data>
</tt:Message></wsnt:Message></wsnt:NotificationMessage>
</tev:PullMessagesResponse></env:Body></env:Envelope>"#;
        let events = parse_events(xml);
        assert_eq!(events.len(), 2);
        assert_eq!(events[0].short_topic(), "RuleEngine/CellMotionDetector/Motion");
        assert_eq!(events[0].operation, "Changed");
        assert_eq!(events[0].active(), Some(true));
        assert_eq!(events[0].source, [("VideoSourceConfigurationToken".to_string(), "000".to_string())]);
        assert_eq!(events[0].time.as_deref(), Some("2026-12-19T14:59:58Z"));
        assert_eq!(events[1].short_topic(), "RuleEngine/MyRuleDetector/Visitor");
        assert_eq!(events[1].operation, "Initialized");
        assert_eq!(events[1].active(), Some(false));
    }

    #[test]
    fn parses_subscription_address() {
        let xml = r#"<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsa="http://www.w3.org/2005/08/addressing"><env:Body><tev:CreatePullPointSubscriptionResponse><tev:SubscriptionReference><wsa:Address>http://192.0.2.44:8000/onvif/Subscription?Idx=3</wsa:Address></tev:SubscriptionReference></tev:CreatePullPointSubscriptionResponse></env:Body></env:Envelope>"#;
        assert_eq!(
            parse_subscription_address(xml).as_deref(),
            Some("http://192.0.2.44:8000/onvif/Subscription?Idx=3")
        );
    }

    #[test]
    fn flattens_topic_set() {
        let xml = r#"<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:wstop="http://docs.oasis-open.org/wsn/t-1" xmlns:tns1="http://www.onvif.org/ver10/topics" xmlns:tt="http://www.onvif.org/ver10/schema"><env:Body><tev:GetEventPropertiesResponse xmlns:tev="http://www.onvif.org/ver10/events/wsdl"><wstop:TopicSet>
<tns1:RuleEngine wstop:topic="false"><CellMotionDetector wstop:topic="false"><Motion wstop:topic="true"><tt:MessageDescription IsProperty="true"><tt:Data><tt:SimpleItemDescription Name="IsMotion" Type="xs:boolean"/></tt:Data></tt:MessageDescription></Motion></CellMotionDetector>
<MyRuleDetector><PeopleDetect wstop:topic="true"/><Visitor wstop:topic="true"/></MyRuleDetector></tns1:RuleEngine>
</wstop:TopicSet></tev:GetEventPropertiesResponse></env:Body></env:Envelope>"#;
        assert_eq!(
            parse_topics(xml),
            [
                "RuleEngine/CellMotionDetector/Motion",
                "RuleEngine/MyRuleDetector/PeopleDetect",
                "RuleEngine/MyRuleDetector/Visitor"
            ]
        );
    }
}
