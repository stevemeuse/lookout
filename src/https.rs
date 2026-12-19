//! Minimal HTTPS POST for camera web APIs, with certificate pinning.
//!
//! Cameras use self-signed certificates (Reolink's is even an X.509 v1
//! certificate shared across devices), so normal CA validation cannot work.
//! Instead the caller remembers each camera's certificate fingerprint the
//! first time (trust on first use) and passes it back: the connection is
//! dropped before any request (with credentials) is sent if it differs.
//!
//! Note: Reolink's certificate and key are in every firmware image, so a
//! pin stops strangers, not someone who extracted that key. The ECDHE
//! cipher still protects the login from passive eavesdropping.

use std::fmt;
use std::io::{Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sha2::{Digest, Sha256};

const TIMEOUT: Duration = Duration::from_secs(8);
/// Camera API replies are small; refuse anything absurd.
const MAX_RESPONSE: u64 = 8 * 1024 * 1024;

/// The camera presented a different certificate than the remembered one.
#[derive(Debug)]
pub struct CertificateChanged {
    pub expected: String,
    pub found: String,
}

impl fmt::Display for CertificateChanged {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the camera's HTTPS certificate changed (expected {}, found {}); not sending the login",
            short(&self.expected),
            short(&self.found)
        )
    }
}

impl std::error::Error for CertificateChanged {}

fn short(fingerprint: &str) -> &str {
    &fingerprint[..fingerprint.len().min(16)]
}

pub struct Response {
    pub status: u16,
    pub body: String,
    /// SHA-256 of the server certificate, lowercase hex.
    pub fingerprint: String,
}

/// POST `body` to `https://host:port{path}`. With `pin`, the certificate
/// must have that SHA-256 fingerprint or nothing is sent.
pub fn post(host: &str, port: u16, path: &str, content_type: &str, body: &str, pin: Option<&str>) -> Result<Response> {
    let address = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("could not resolve {host}"))?
        .next()
        .with_context(|| format!("no address for {host}"))?;
    let tcp = TcpStream::connect_timeout(&address, TIMEOUT)
        .with_context(|| format!("could not connect to {host}:{port}"))?;
    tcp.set_read_timeout(Some(TIMEOUT))?;
    tcp.set_write_timeout(Some(TIMEOUT))?;

    // CA and host name checks are replaced by the fingerprint check below.
    let connector = native_tls::TlsConnector::builder()
        .danger_accept_invalid_certs(true)
        .danger_accept_invalid_hostnames(true)
        .build()?;
    let mut tls = connector
        .connect(host, tcp)
        .map_err(|e| anyhow::anyhow!("TLS handshake with {host}:{port} failed: {e}"))?;

    let certificate = tls
        .peer_certificate()?
        .context("the camera sent no certificate")?
        .to_der()?;
    let fingerprint = hex(&Sha256::digest(&certificate));
    if let Some(expected) = pin {
        if !expected.eq_ignore_ascii_case(&fingerprint) {
            return Err(CertificateChanged { expected: expected.to_string(), found: fingerprint }.into());
        }
    }

    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Type: {content_type}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    tls.write_all(request.as_bytes())?;
    tls.flush()?;

    let mut raw = Vec::new();
    match (&mut tls).take(MAX_RESPONSE).read_to_end(&mut raw) {
        Ok(_) => {}
        // Some servers close without a TLS close_notify: keep what arrived.
        Err(err) if !raw.is_empty() && err.kind() == std::io::ErrorKind::UnexpectedEof => {}
        Err(err) => return Err(err).context("reading the camera's reply failed"),
    }
    let (status, body) = parse_response(&raw)?;
    Ok(Response { status, body, fingerprint })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Split an HTTP/1.1 response into status and (de-chunked) body.
fn parse_response(raw: &[u8]) -> Result<(u16, String)> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .context("the camera sent an incomplete HTTP reply")?;
    let head = std::str::from_utf8(&raw[..split]).context("the HTTP headers are not text")?;
    let mut body = &raw[split + 4..];

    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .with_context(|| format!("bad HTTP status line: {status_line:?}"))?;

    let mut chunked = false;
    for line in lines {
        let Some((name, value)) = line.split_once(':') else { continue };
        let (name, value) = (name.trim().to_ascii_lowercase(), value.trim());
        if name == "transfer-encoding" && value.to_ascii_lowercase().contains("chunked") {
            chunked = true;
        } else if name == "content-length" {
            if let Ok(length) = value.parse::<usize>() {
                body = &body[..length.min(body.len())];
            }
        }
    }
    let body = if chunked { dechunk(body)? } else { body.to_vec() };
    Ok((status, String::from_utf8_lossy(&body).into_owned()))
}

fn dechunk(mut data: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let line_end = data
            .windows(2)
            .position(|w| w == b"\r\n")
            .context("bad chunked encoding")?;
        let size_text = std::str::from_utf8(&data[..line_end])?;
        let size_text = size_text.split(';').next().unwrap_or_default().trim();
        let size = usize::from_str_radix(size_text, 16)
            .with_context(|| format!("bad chunk size {size_text:?}"))?;
        data = &data[line_end + 2..];
        if size == 0 {
            return Ok(out);
        }
        if data.len() < size {
            bail!("truncated chunk");
        }
        out.extend_from_slice(&data[..size]);
        data = data.get(size + 2..).unwrap_or_default();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plain_response() {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 7\r\n\r\n[{\"a\"}]extra";
        let (status, body) = parse_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "[{\"a\"}]");
    }

    #[test]
    fn parses_chunked_response() {
        let raw = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\n[{\"a\r\n3;ext=1\r\n\"}]\r\n0\r\n\r\n";
        let (status, body) = parse_response(raw).unwrap();
        assert_eq!(status, 200);
        assert_eq!(body, "[{\"a\"}]");
    }

    #[test]
    fn rejects_garbage() {
        assert!(parse_response(b"not http").is_err());
        assert!(parse_response(b"HTTP/1.1 abc\r\n\r\n").is_err());
        assert!(dechunk(b"zz\r\n").is_err());
        assert!(dechunk(b"10\r\nshort").is_err());
    }

    #[test]
    fn hex_is_lowercase() {
        assert_eq!(hex(&[0xD0, 0x0f, 0xa5]), "d00fa5");
    }
}
