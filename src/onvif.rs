//! Minimal ONVIF client: just enough to learn a camera's identity and its
//! RTSP stream URLs, so they come from the camera instead of guessed paths.
//!
//! Calls (SOAP 1.2 over HTTP, blocking: run them off the GTK main thread):
//! 1. GetSystemDateAndTime (no auth) to correct for camera clock skew,
//!    which would otherwise make the password digest fail
//! 2. GetCapabilities to find the media service
//! 3. GetDeviceInformation
//! 4. GetProfiles, then GetStreamUri for each video profile
//!
//! Authentication is WS-UsernameToken with PasswordDigest. Cameras that
//! only accept HTTP digest auth are not handled yet, and neither is HTTPS.

use std::fmt;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{anyhow, bail, Context, Result};
use base64::Engine as _;
use roxmltree::Node;
use sha1::{Digest, Sha1};

use crate::camera::{Credentials, StreamKind};

/// Generous: a busy camera (e.g. while all grid tiles start) can be slow.
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

/// The camera rejected the credentials.
#[derive(Debug)]
pub struct NotAuthorized;

impl fmt::Display for NotAuthorized {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("the camera refused the user name or password")
    }
}

impl std::error::Error for NotAuthorized {}

#[derive(Debug, Clone, Default)]
pub struct DeviceInfo {
    pub manufacturer: String,
    pub model: String,
    pub firmware: String,
    pub serial: String,
    /// The name set on the camera (Reolink: the same as its video overlay
    /// and the name in the Reolink app), from the `odm:name:` scope.
    pub name: Option<String>,
    /// From the `onvif://www.onvif.org/hardware/` scope, e.g. "E1Zoom"
    /// where the model is "E1 Zoom".
    pub hardware: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct StreamProfile {
    pub token: String,
    pub name: String,
    /// e.g. "H264" or "H265".
    pub encoding: String,
    pub width: u32,
    pub height: u32,
    pub uri: String,
    /// The lens (ONVIF video source) it shows, from 0.
    pub lens: usize,
}

#[derive(Debug, Clone)]
pub struct CameraStreams {
    pub info: DeviceInfo,
    pub profiles: Vec<StreamProfile>,
}

impl CameraStreams {
    /// How many lenses the camera has.
    pub fn lenses(&self) -> usize {
        self.profiles.iter().map(|p| p.lens + 1).max().unwrap_or(0)
    }

    /// Main = the lens's highest resolution profile, Sub = its lowest.
    pub fn stream(&self, lens: usize, kind: StreamKind) -> Option<&StreamProfile> {
        let pixels = |p: &&StreamProfile| u64::from(p.width) * u64::from(p.height);
        let lens = lens.min(self.lenses().saturating_sub(1));
        let profiles = self.profiles.iter().filter(|p| p.lens == lens);
        match kind {
            StreamKind::Main => profiles.max_by_key(pixels),
            StreamKind::Sub => profiles.min_by_key(pixels),
        }
    }
}

/// Ask the camera at `device_url` (its ONVIF device service) for its
/// identity and stream URLs. Blocks for up to a few seconds per call.
pub fn get_streams(device_url: &str, credentials: &Credentials) -> Result<CameraStreams> {
    let mut client = Client::new(credentials.clone());
    client.sync_clock(device_url);

    let caps = client.call(device_url, GET_MEDIA_CAPABILITIES, true)?;
    let media_url = parse_media_xaddr(&caps).unwrap_or_else(|| device_url.to_string());

    let mut info = parse_device_info(&client.call(device_url, GET_DEVICE_INFORMATION, true)?)?;
    // Optional: the streams work without it.
    if let Ok(scopes) = client.call(device_url, GET_SCOPES, true) {
        (info.name, info.hardware) = parse_scopes(&scopes);
    }

    let mut profiles = parse_profiles(&client.call(&media_url, GET_PROFILES, true)?)?;
    if profiles.is_empty() {
        bail!("the camera has no video profiles");
    }
    for profile in &mut profiles {
        let response = client.call(&media_url, &get_stream_uri(&profile.token), true)?;
        profile.uri = parse_stream_uri(&response)
            .with_context(|| format!("no stream URL for profile {}", profile.name))?;
    }
    Ok(CameraStreams { info, profiles })
}

pub(crate) struct Client {
    agent: ureq::Agent,
    credentials: Credentials,
    /// Camera clock minus our clock, in seconds.
    clock_offset: i64,
}

impl Client {
    pub(crate) fn new(credentials: Credentials) -> Self {
        Self::with_timeout(credentials, HTTP_TIMEOUT)
    }

    /// For long-polling calls (PullMessages), which wait on the camera.
    pub(crate) fn with_timeout(credentials: Credentials, timeout: Duration) -> Self {
        let agent = ureq::Agent::config_builder()
            .timeout_global(Some(timeout))
            // SOAP faults come with 400/500 status codes: read their bodies.
            .http_status_as_error(false)
            .build()
            .into();
        Self { agent, credentials, clock_offset: 0 }
    }

    /// Best effort: on failure the local clock is used as is.
    pub(crate) fn sync_clock(&mut self, device_url: &str) {
        if let Some(camera_time) =
            self.call(device_url, GET_SYSTEM_DATE_AND_TIME, false).ok().and_then(|r| parse_utc_time(&r))
        {
            self.clock_offset = camera_time - unix_now();
        }
    }

    pub(crate) fn call(&self, url: &str, body: &str, authenticate: bool) -> Result<String> {
        self.call_with_headers(url, body, authenticate, "")
    }

    /// `extra_headers`: e.g. WS-Addressing Action/To, which event
    /// subscriptions need.
    pub(crate) fn call_with_headers(
        &self,
        url: &str,
        body: &str,
        authenticate: bool,
        extra_headers: &str,
    ) -> Result<String> {
        let mut header = if authenticate {
            let created = format_utc(unix_now() + self.clock_offset);
            let nonce = uuid::Uuid::new_v4().into_bytes();
            security_header(&self.credentials, &created, &nonce)
        } else {
            String::new()
        };
        header.push_str(extra_headers);
        let request = envelope(&header, body);

        let mut response = self
            .agent
            .post(url)
            .header("Content-Type", "application/soap+xml; charset=utf-8")
            .send(request.as_str())
            .with_context(|| format!("could not reach {url}"))?;
        let status = response.status();
        let text = response.body_mut().read_to_string()?;

        // Before the fault check: some cameras (e.g. the Reolink doorbell)
        // send HTTP 401 with a fault code that is not NotAuthorized.
        if status == 401 {
            return Err(NotAuthorized.into());
        }
        if let Some(fault) = soap_fault(&text) {
            return Err(fault);
        }
        if !status.is_success() {
            bail!("the camera answered HTTP {status}");
        }
        Ok(text)
    }
}

// ---- Requests ----

pub(crate) const GET_SYSTEM_DATE_AND_TIME: &str = "<tds:GetSystemDateAndTime/>";
const GET_MEDIA_CAPABILITIES: &str =
    "<tds:GetCapabilities><tds:Category>Media</tds:Category></tds:GetCapabilities>";
const GET_DEVICE_INFORMATION: &str = "<tds:GetDeviceInformation/>";
const GET_PROFILES: &str = "<trt:GetProfiles/>";
const GET_SCOPES: &str = "<tds:GetScopes/>";

fn get_stream_uri(profile_token: &str) -> String {
    format!(
        "<trt:GetStreamUri><trt:StreamSetup><tt:Stream>RTP-Unicast</tt:Stream>\
         <tt:Transport><tt:Protocol>RTSP</tt:Protocol></tt:Transport></trt:StreamSetup>\
         <trt:ProfileToken>{}</trt:ProfileToken></trt:GetStreamUri>",
        xml_escape(profile_token)
    )
}

fn envelope(header: &str, body: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:timg="http://www.onvif.org/ver20/imaging/wsdl" xmlns:tev="http://www.onvif.org/ver10/events/wsdl" xmlns:wsnt="http://docs.oasis-open.org/wsn/b-2" xmlns:wsa="http://www.w3.org/2005/08/addressing"><s:Header>{header}</s:Header><s:Body>{body}</s:Body></s:Envelope>"#
    )
}

/// WS-UsernameToken: digest = base64(sha1(nonce + created + password)).
fn security_header(credentials: &Credentials, created: &str, nonce: &[u8]) -> String {
    let mut hasher = Sha1::new();
    hasher.update(nonce);
    hasher.update(created.as_bytes());
    hasher.update(credentials.password.as_bytes());
    let b64 = base64::engine::general_purpose::STANDARD;
    let digest = b64.encode(hasher.finalize());
    let nonce = b64.encode(nonce);
    format!(
        r#"<wsse:Security s:mustUnderstand="1" xmlns:wsse="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-secext-1.0.xsd" xmlns:wsu="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-wssecurity-utility-1.0.xsd"><wsse:UsernameToken><wsse:Username>{user}</wsse:Username><wsse:Password Type="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-username-token-profile-1.0#PasswordDigest">{digest}</wsse:Password><wsse:Nonce EncodingType="http://docs.oasis-open.org/wss/2004/01/oasis-200401-wss-soap-message-security-1.0#Base64Binary">{nonce}</wsse:Nonce><wsu:Created>{created}</wsu:Created></wsse:UsernameToken></wsse:Security>"#,
        user = xml_escape(&credentials.username),
    )
}

pub(crate) fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

// ---- Responses (elements matched by local name: prefixes vary by vendor) ----

pub(crate) fn child<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.children().find(|n| n.tag_name().name() == name)
}

pub(crate) fn descendant<'a, 'i>(node: Node<'a, 'i>, name: &str) -> Option<Node<'a, 'i>> {
    node.descendants().find(|n| n.tag_name().name() == name)
}

/// Text of the element at `path` below `node`, e.g. `["Resolution", "Width"]`.
pub(crate) fn text_at(node: Node, path: &[&str]) -> Option<String> {
    let mut current = node;
    for name in path {
        current = child(current, name)?;
    }
    current.text().map(|t| t.trim().to_string())
}

fn parse(xml: &str) -> Result<roxmltree::Document<'_>> {
    roxmltree::Document::parse(xml).context("the camera sent invalid XML")
}

fn soap_fault(xml: &str) -> Option<anyhow::Error> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let fault = descendant(doc.root(), "Fault")?;
    let codes: String = fault
        .descendants()
        .filter(|n| n.tag_name().name() == "Value")
        .filter_map(|n| n.text())
        .collect::<Vec<_>>()
        .join(" ");
    if codes.contains("NotAuthorized") || codes.contains("FailedAuthentication") {
        return Some(NotAuthorized.into());
    }
    let reason = descendant(fault, "Text")
        .and_then(|n| n.text())
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .unwrap_or(codes.as_str());
    Some(anyhow!("the camera returned an error: {reason}"))
}

fn parse_media_xaddr(xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let media = descendant(doc.root(), "Media")?;
    text_at(media, &["XAddr"]).filter(|x| !x.is_empty())
}

fn parse_device_info(xml: &str) -> Result<DeviceInfo> {
    let doc = parse(xml)?;
    let response = descendant(doc.root(), "GetDeviceInformationResponse")
        .context("no device information in the reply")?;
    let field = |name: &str| text_at(response, &[name]).unwrap_or_default();
    Ok(DeviceInfo {
        manufacturer: field("Manufacturer"),
        model: field("Model"),
        firmware: field("FirmwareVersion"),
        serial: field("SerialNumber"),
        name: None,
        hardware: None,
    })
}

/// (name, hardware) from a GetScopes reply. Each scope is one ScopeItem, so
/// names keep their spaces ("odm:name:Back Door").
fn parse_scopes(xml: &str) -> (Option<String>, Option<String>) {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return (None, None) };
    let items: Vec<String> = doc
        .descendants()
        .filter(|n| n.tag_name().name() == "ScopeItem")
        .filter_map(|n| n.text().map(|t| t.trim().to_string()))
        .collect();
    let name = items
        .iter()
        .find_map(|s| s.strip_prefix("odm:name:"))
        .map(|n| n.trim().to_string())
        .filter(|n| !n.is_empty());
    let refs: Vec<&str> = items.iter().map(String::as_str).collect();
    (name, crate::discovery::scope_value(&refs, "hardware"))
}

/// Video profiles, without their URIs (those need one call each).
fn parse_profiles(xml: &str) -> Result<Vec<StreamProfile>> {
    let doc = parse(xml)?;
    // Lenses are numbered as their video sources first appear.
    let mut sources: Vec<String> = Vec::new();
    Ok(doc
        .descendants()
        .filter(|n| n.tag_name().name() == "Profiles")
        .filter_map(|p| {
            let token = p.attribute("token")?.to_string();
            let encoder = child(p, "VideoEncoderConfiguration")?;
            let dimension =
                |name| text_at(encoder, &["Resolution", name]).and_then(|t| t.parse::<u32>().ok());
            let (width, height) = (dimension("Width")?, dimension("Height")?);
            let source = text_at(p, &["VideoSourceConfiguration", "SourceToken"]).unwrap_or_default();
            let lens = sources.iter().position(|s| *s == source).unwrap_or_else(|| {
                sources.push(source);
                sources.len() - 1
            });
            Some(StreamProfile {
                name: text_at(p, &["Name"]).unwrap_or_else(|| token.clone()),
                token,
                encoding: text_at(encoder, &["Encoding"]).unwrap_or_default(),
                width,
                height,
                uri: String::new(),
                lens,
            })
        })
        .collect())
}

fn parse_stream_uri(xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let media_uri = descendant(doc.root(), "MediaUri")?;
    text_at(media_uri, &["Uri"]).filter(|u| !u.is_empty())
}

/// The camera's UTC time, as Unix seconds.
fn parse_utc_time(xml: &str) -> Option<i64> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    let utc = descendant(doc.root(), "UTCDateTime")?;
    let num = |path: &[&str]| text_at(utc, path)?.parse::<i64>().ok();
    let days = days_from_civil(num(&["Date", "Year"])?, num(&["Date", "Month"])?, num(&["Date", "Day"])?);
    Some(
        days * 86_400
            + num(&["Time", "Hour"])? * 3600
            + num(&["Time", "Minute"])? * 60
            + num(&["Time", "Second"])?,
    )
}

// ---- UTC time without a date library ----

fn unix_now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

/// `2026-12-19T13:05:00Z` from Unix seconds.
fn format_utc(unix: i64) -> String {
    let (days, secs) = (unix.div_euclid(86_400), unix.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z", secs / 3600, secs % 3600 / 60, secs % 60)
}

// Howard Hinnant's algorithms for the proleptic Gregorian calendar.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_name_and_hardware_scopes() {
        // The doorbell's GetScopes reply (trimmed).
        let xml = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><tds:GetScopesResponse>
<tds:Scopes><tt:ScopeDef>Fixed</tt:ScopeDef><tt:ScopeItem>onvif://www.onvif.org/name/IPC-BO</tt:ScopeItem></tds:Scopes>
<tds:Scopes><tt:ScopeDef>Fixed</tt:ScopeDef><tt:ScopeItem>onvif://www.onvif.org/hardware/ReolinkVideoDoorbell</tt:ScopeItem></tds:Scopes>
<tds:Scopes><tt:ScopeDef>Configurable</tt:ScopeDef><tt:ScopeItem>odm:name:Front door</tt:ScopeItem></tds:Scopes>
</tds:GetScopesResponse></s:Body></s:Envelope>"#;
        assert_eq!(parse_scopes(xml), (Some("Front door".into()), Some("ReolinkVideoDoorbell".into())));
        // The Tapo has no odm:name.
        let tapo = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><GetScopesResponse><Scopes><tt:ScopeItem>onvif://www.onvif.org/name/C121</tt:ScopeItem></Scopes><Scopes><tt:ScopeItem>onvif://www.onvif.org/hardware/C121</tt:ScopeItem></Scopes></GetScopesResponse></s:Body></s:Envelope>"#;
        assert_eq!(parse_scopes(tapo), (None, Some("C121".into())));
    }

    // Replies below are written for these tests in the usual ONVIF shape,
    // not captured from a device.

    fn creds(password: &str) -> Credentials {
        Credentials { username: "admin".into(), password: password.into() }
    }

    #[test]
    fn password_digest_matches_reference() {
        // Reference values computed with Python's hashlib and base64.
        let nonce: Vec<u8> = (0..16).collect();
        let header = security_header(&creds("secret"), "2026-12-19T13:05:00Z", &nonce);
        assert!(header.contains(">TcgMO6Ch9Z00KsuK3eY5yyK2MIo=<"));
        assert!(header.contains(">AAECAwQFBgcICQoLDA0ODw==<"));
    }

    #[test]
    fn escapes_username() {
        let c = Credentials { username: "a<b&c".into(), password: String::new() };
        assert!(security_header(&c, "x", b"n").contains("<wsse:Username>a&lt;b&amp;c</wsse:Username>"));
    }

    #[test]
    fn utc_round_trip() {
        // Reference values computed with Python's calendar.timegm.
        for (text, unix) in [
            ("2026-12-19T13:05:00Z", 1_797_685_500),
            ("2000-02-29T23:59:59Z", 951_868_799),
            ("1970-01-01T00:00:00Z", 0),
        ] {
            assert_eq!(format_utc(unix), text);
            let (y, m, d) = (&text[0..4], &text[5..7], &text[8..10]);
            let days = days_from_civil(y.parse().unwrap(), m.parse().unwrap(), d.parse().unwrap());
            assert_eq!(days, unix.div_euclid(86_400));
        }
    }

    #[test]
    fn parses_camera_time() {
        let xml = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tt="http://www.onvif.org/ver10/schema" xmlns:tds="http://www.onvif.org/ver10/device/wsdl"><s:Body><tds:GetSystemDateAndTimeResponse><tds:SystemDateAndTime><tt:UTCDateTime><tt:Time><tt:Hour>13</tt:Hour><tt:Minute>5</tt:Minute><tt:Second>0</tt:Second></tt:Time><tt:Date><tt:Year>2026</tt:Year><tt:Month>12</tt:Month><tt:Day>19</tt:Day></tt:Date></tt:UTCDateTime></tds:SystemDateAndTime></tds:GetSystemDateAndTimeResponse></s:Body></s:Envelope>"#;
        assert_eq!(parse_utc_time(xml), Some(1_797_685_500));
    }

    #[test]
    fn parses_profiles_and_picks_main_and_sub() {
        let xml = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><trt:GetProfilesResponse>
<trt:Profiles token="000" fixed="true"><tt:Name>mainStream</tt:Name><tt:VideoEncoderConfiguration token="v0"><tt:Name>enc0</tt:Name><tt:Encoding>H264</tt:Encoding><tt:Resolution><tt:Width>3840</tt:Width><tt:Height>2160</tt:Height></tt:Resolution></tt:VideoEncoderConfiguration></trt:Profiles>
<trt:Profiles token="001" fixed="true"><tt:Name>subStream</tt:Name><tt:VideoEncoderConfiguration token="v1"><tt:Encoding>H264</tt:Encoding><tt:Resolution><tt:Width>640</tt:Width><tt:Height>360</tt:Height></tt:Resolution></tt:VideoEncoderConfiguration></trt:Profiles>
<trt:Profiles token="audio"><tt:Name>audioOnly</tt:Name></trt:Profiles>
</trt:GetProfilesResponse></s:Body></s:Envelope>"#;
        let profiles = parse_profiles(xml).unwrap();
        assert_eq!(profiles.len(), 2, "the audio-only profile is skipped");
        let streams = CameraStreams { info: DeviceInfo::default(), profiles };
        assert_eq!(streams.stream(0, StreamKind::Main).unwrap().token, "000");
        assert_eq!(streams.stream(0, StreamKind::Sub).unwrap().token, "001");
        assert_eq!(streams.stream(0, StreamKind::Main).unwrap().width, 3840);
    }

    #[test]
    fn main_and_sub_come_from_the_same_lens() {
        // The OMVI 3i PoE: a panorama and a pan/tilt lens. The most pixels
        // are the panorama's, the fewest the other lens's.
        let profile = |token: &str, source: &str, w: u32, h: u32| {
            format!(
                r#"<Profiles token="{token}"><Name>{token}</Name><VideoSourceConfiguration><SourceToken>{source}</SourceToken></VideoSourceConfiguration><VideoEncoderConfiguration><Encoding>H264</Encoding><Resolution><Width>{w}</Width><Height>{h}</Height></Resolution></VideoEncoderConfiguration></Profiles>"#
            )
        };
        let xml = format!(
            "<r>{}{}{}{}</r>",
            profile("wide-main", "a", 5120, 1920),
            profile("wide-sub", "a", 1920, 720),
            profile("pt-main", "b", 3840, 2160),
            profile("pt-sub", "b", 896, 512)
        );
        let streams = CameraStreams { info: DeviceInfo::default(), profiles: parse_profiles(&xml).unwrap() };
        assert_eq!(streams.lenses(), 2);
        let token = |lens, kind| streams.stream(lens, kind).unwrap().token.as_str();
        assert_eq!(token(0, StreamKind::Main), "wide-main");
        assert_eq!(token(0, StreamKind::Sub), "wide-sub");
        assert_eq!(token(1, StreamKind::Main), "pt-main");
        assert_eq!(token(1, StreamKind::Sub), "pt-sub");
        assert_eq!(token(7, StreamKind::Sub), "pt-sub", "a lens it does not have: the last one");
    }

    #[test]
    fn parses_stream_uri_and_media_xaddr() {
        let uri = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:trt="http://www.onvif.org/ver10/media/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><trt:GetStreamUriResponse><trt:MediaUri><tt:Uri>rtsp://192.0.2.37:554/Preview_01_main</tt:Uri><tt:InvalidAfterConnect>false</tt:InvalidAfterConnect></trt:MediaUri></trt:GetStreamUriResponse></s:Body></s:Envelope>"#;
        assert_eq!(parse_stream_uri(uri).as_deref(), Some("rtsp://192.0.2.37:554/Preview_01_main"));

        let caps = r#"<s:Envelope xmlns:s="http://www.w3.org/2003/05/soap-envelope" xmlns:tds="http://www.onvif.org/ver10/device/wsdl" xmlns:tt="http://www.onvif.org/ver10/schema"><s:Body><tds:GetCapabilitiesResponse><tds:Capabilities><tt:Media><tt:XAddr>http://192.0.2.37:8000/onvif/media_service</tt:XAddr></tt:Media></tds:Capabilities></tds:GetCapabilitiesResponse></s:Body></s:Envelope>"#;
        assert_eq!(parse_media_xaddr(caps).as_deref(), Some("http://192.0.2.37:8000/onvif/media_service"));
    }

    #[test]
    fn recognizes_auth_fault_and_other_faults() {
        let fault = |code: &str, text: &str| {
            format!(
                r#"<env:Envelope xmlns:env="http://www.w3.org/2003/05/soap-envelope" xmlns:ter="http://www.onvif.org/ver10/error"><env:Body><env:Fault><env:Code><env:Value>env:Sender</env:Value><env:Subcode><env:Value>{code}</env:Value></env:Subcode></env:Code><env:Reason><env:Text xml:lang="en">{text}</env:Text></env:Reason></env:Fault></env:Body></env:Envelope>"#
            )
        };
        let auth = soap_fault(&fault("ter:NotAuthorized", "Sender not Authorized")).unwrap();
        assert!(auth.downcast_ref::<NotAuthorized>().is_some());

        let other = soap_fault(&fault("ter:InvalidArgVal", "No such profile")).unwrap();
        assert!(other.downcast_ref::<NotAuthorized>().is_none());
        assert!(other.to_string().contains("No such profile"));

        assert!(soap_fault("<ok/>").is_none());
    }
}
