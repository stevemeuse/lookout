//! Finding cameras on the local network with ONVIF WS-Discovery.
//!
//! A SOAP Probe for `NetworkVideoTransmitter` devices is multicast to
//! 239.255.255.250:3702. Each ONVIF camera answers with a ProbeMatch that
//! carries its endpoint id, its device service URLs (XAddrs) and scopes such
//! as its name and hardware model.
//!
//! Limitation: the probe goes out on the default multicast interface only.
//! Machines with several networks will need one probe per interface.

use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const WS_DISCOVERY_ADDR: (Ipv4Addr, u16) = (Ipv4Addr::new(239, 255, 255, 250), 3702);

/// How long to wait for replies. Cameras answer within a few hundred ms.
pub const DEFAULT_TIMEOUT: Duration = Duration::from_secs(3);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredDevice {
    /// Stable device id from the reply (usually `urn:uuid:...`).
    pub endpoint: String,
    /// The IP address the reply came from.
    pub host: IpAddr,
    /// ONVIF device service URLs, the one on `host` first.
    pub xaddrs: Vec<String>,
    /// From the `onvif://www.onvif.org/name/...` scope.
    pub name: Option<String>,
    /// From the `onvif://www.onvif.org/hardware/...` scope.
    pub hardware: Option<String>,
}

impl DiscoveredDevice {
    /// The URL to use for ONVIF calls to this device.
    pub fn device_service_url(&self) -> Option<&str> {
        self.xaddrs.first().map(String::as_str)
    }

    /// Reolink cameras all report the placeholder name "IPC-BO", so the
    /// hardware model says more. Real names come later from the camera.
    pub fn display_name(&self) -> String {
        self.name
            .clone()
            .filter(|n| n != "IPC-BO")
            .or_else(|| self.hardware.clone())
            .unwrap_or_else(|| "ONVIF camera".into())
    }
}

/// Probe the local network and collect the replies, sorted by IP address.
/// Blocks for `timeout`: call it off the GTK main thread.
pub fn discover(timeout: Duration) -> std::io::Result<Vec<DiscoveredDevice>> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    // Stay on the local network.
    socket.set_multicast_ttl_v4(1)?;
    // UDP can drop packets: send the probe twice. Replies are deduplicated.
    for _ in 0..2 {
        let probe = probe_message(&uuid::Uuid::new_v4().to_string());
        socket.send_to(probe.as_bytes(), WS_DISCOVERY_ADDR)?;
    }

    let deadline = Instant::now() + timeout;
    let mut found: Vec<DiscoveredDevice> = Vec::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        socket.set_read_timeout(Some(remaining))?;
        match socket.recv_from(&mut buf) {
            Ok((len, from)) => {
                let Ok(text) = std::str::from_utf8(&buf[..len]) else { continue };
                for device in parse_probe_matches(text, from) {
                    if !found.iter().any(|d| d.endpoint == device.endpoint) {
                        found.push(device);
                    }
                }
            }
            Err(err)
                if matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) =>
            {
                break
            }
            Err(err) => return Err(err),
        }
    }
    found.sort_by_key(|d| d.host);
    Ok(found)
}

fn probe_message(message_id: &str) -> String {
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<e:Envelope xmlns:e="http://www.w3.org/2003/05/soap-envelope" xmlns:w="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:d="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:dn="http://www.onvif.org/ver10/network/wsdl">
<e:Header>
<w:MessageID>uuid:{message_id}</w:MessageID>
<w:To e:mustUnderstand="true">urn:schemas-xmlsoap-org:ws:2005:04:discovery</w:To>
<w:Action e:mustUnderstand="true">http://schemas.xmlsoap.org/ws/2005/04/discovery/Probe</w:Action>
</e:Header>
<e:Body><d:Probe><d:Types>dn:NetworkVideoTransmitter</d:Types></d:Probe></e:Body>
</e:Envelope>"#
    )
}

/// Parse a ProbeMatches reply. Element prefixes vary between vendors, so
/// elements are matched by local name only.
fn parse_probe_matches(xml: &str, from: SocketAddr) -> Vec<DiscoveredDevice> {
    let Ok(doc) = roxmltree::Document::parse(xml) else { return Vec::new() };
    let host = from.ip();

    doc.descendants()
        .filter(|n| n.tag_name().name() == "ProbeMatch")
        .filter_map(|m| {
            let text = |name: &str| {
                m.descendants()
                    .find(|n| n.tag_name().name() == name)
                    .and_then(|n| n.text())
                    .map(str::trim)
                    .unwrap_or_default()
            };
            let types = text("Types");
            let scopes: Vec<&str> = text("Scopes").split_whitespace().collect();
            let is_camera = types.contains("NetworkVideoTransmitter")
                || scopes.iter().any(|s| s.starts_with("onvif://www.onvif.org/"));
            if !is_camera {
                return None;
            }

            let mut xaddrs: Vec<String> = text("XAddrs").split_whitespace().map(String::from).collect();
            // Devices often list several addresses (IPv6, other NICs):
            // put the one we actually heard from first.
            let host_marker = format!("//{host}");
            xaddrs.sort_by_key(|x| !x.contains(&host_marker));

            let endpoint = match text("Address") {
                "" => host.to_string(),
                address => address.to_string(),
            };
            Some(DiscoveredDevice {
                endpoint,
                host,
                xaddrs,
                name: scope_value(&scopes, "name"),
                hardware: scope_value(&scopes, "hardware"),
            })
        })
        .collect()
}

/// The decoded value of an `onvif://www.onvif.org/<key>/<value>` scope.
pub(crate) fn scope_value(scopes: &[&str], key: &str) -> Option<String> {
    let prefix = format!("onvif://www.onvif.org/{key}/");
    scopes
        .iter()
        .find_map(|s| s.strip_prefix(prefix.as_str()))
        .map(percent_decode)
        .filter(|v| !v.is_empty())
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hex = |b: u8| (b as char).to_digit(16);
            if let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2])) {
                out.push((hi * 16 + lo) as u8);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    // A ProbeMatches reply in the usual shape (written for this test, not
    // captured from a device): vendor-specific prefixes, several XAddrs and
    // percent-encoded scopes.
    const REPLY: &str = r#"<?xml version="1.0" encoding="UTF-8"?>
<SOAP-ENV:Envelope xmlns:SOAP-ENV="http://www.w3.org/2003/05/soap-envelope" xmlns:wsa="http://schemas.xmlsoap.org/ws/2004/08/addressing" xmlns:wsdd="http://schemas.xmlsoap.org/ws/2005/04/discovery" xmlns:tdn="http://www.onvif.org/ver10/network/wsdl">
<SOAP-ENV:Body>
<wsdd:ProbeMatches>
<wsdd:ProbeMatch>
<wsa:EndpointReference><wsa:Address>urn:uuid:00000000-0000-4000-8000-000000000001</wsa:Address></wsa:EndpointReference>
<wsdd:Types>tdn:NetworkVideoTransmitter</wsdd:Types>
<wsdd:Scopes>onvif://www.onvif.org/type/video_encoder onvif://www.onvif.org/name/Front%20Door onvif://www.onvif.org/hardware/RLC-810A onvif://www.onvif.org/location/</wsdd:Scopes>
<wsdd:XAddrs>http://[fe80::1]:8000/onvif/device_service http://192.0.2.37:8000/onvif/device_service</wsdd:XAddrs>
<wsdd:MetadataVersion>1</wsdd:MetadataVersion>
</wsdd:ProbeMatch>
</wsdd:ProbeMatches>
</SOAP-ENV:Body>
</SOAP-ENV:Envelope>"#;

    fn from() -> SocketAddr {
        "192.0.2.37:3702".parse().unwrap()
    }

    #[test]
    fn parses_probe_match() {
        let devices = parse_probe_matches(REPLY, from());
        assert_eq!(devices.len(), 1);
        let d = &devices[0];
        assert_eq!(d.endpoint, "urn:uuid:00000000-0000-4000-8000-000000000001");
        assert_eq!(d.host, "192.0.2.37".parse::<IpAddr>().unwrap());
        assert_eq!(d.name.as_deref(), Some("Front Door"));
        assert_eq!(d.hardware.as_deref(), Some("RLC-810A"));
        assert_eq!(
            d.device_service_url(),
            Some("http://192.0.2.37:8000/onvif/device_service")
        );
    }

    #[test]
    fn ignores_non_camera_devices() {
        let printer = REPLY
            .replace("tdn:NetworkVideoTransmitter", "wprt:PrintDeviceType")
            .replace("onvif://www.onvif.org/", "ldap:///");
        assert!(parse_probe_matches(&printer, from()).is_empty());
    }

    #[test]
    fn ignores_malformed_xml() {
        assert!(parse_probe_matches("<not xml", from()).is_empty());
    }

    #[test]
    fn decodes_percent_escapes() {
        assert_eq!(percent_decode("Front%20Door"), "Front Door");
        assert_eq!(percent_decode("Caf%C3%A9"), "Café");
        assert_eq!(percent_decode("100%"), "100%");
        assert_eq!(percent_decode("bad%zz"), "bad%zz");
        assert_eq!(percent_decode("%é1"), "%é1");
    }
}
