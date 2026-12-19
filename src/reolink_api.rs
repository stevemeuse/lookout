//! Reolink's JSON web API (`/api.cgi`), over pinned HTTPS (see `https`).
//!
//! Requests are `[{"cmd": ..., "action": ..., "param": {...}}]`, replies
//! `[{"cmd": ..., "code": 0, "value": {...}, "range": {...}, "initial": {...}}]`
//! or `{"code": 1, "error": {"rspCode": ..., "detail": ...}}`.
//! A session starts with Login (which returns a token) and must end with
//! Logout: cameras allow only a few sessions at once.
//!
//! Blocking: call it off the GTK main thread.

use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};

use crate::camera::Credentials;
use crate::https;
use crate::onvif::NotAuthorized;

pub const HTTPS_PORT: u16 = 443;

/// One command's reply.
#[derive(Debug, Clone)]
pub struct Reply {
    pub value: Value,
    /// Allowed values, when asked for with `action: 1`.
    pub range: Option<Value>,
}

pub struct Session {
    host: String,
    token: String,
    pin: String,
    logged_out: bool,
}

impl Session {
    /// Log in. `pin` is the remembered certificate fingerprint (None the
    /// first time); `Session::fingerprint` gives the one to remember.
    pub fn login(host: &str, credentials: &Credentials, pin: Option<&str>) -> Result<Self> {
        let body = json!([{
            "cmd": "Login",
            "param": {"User": {
                "Version": "0",
                "userName": credentials.username,
                "password": credentials.password,
            }}
        }]);
        let response =
            https::post(host, HTTPS_PORT, "/api.cgi?cmd=Login", "application/json", &body.to_string(), pin)?;
        let reply = parse_reply(&response.body, response.status, "Login").map_err(|err| {
            // Reolink reports a bad login as a command error, not HTTP 401.
            if err.to_string().to_ascii_lowercase().contains("login") {
                anyhow::Error::new(NotAuthorized)
            } else {
                err
            }
        })?;
        let token = reply.value["Token"]["name"]
            .as_str()
            .context("the camera's login reply has no token")?
            .to_string();
        Ok(Self { host: host.to_string(), token, pin: response.fingerprint, logged_out: false })
    }

    /// The certificate fingerprint of this connection, to remember.
    pub fn fingerprint(&self) -> &str {
        &self.pin
    }

    /// Read a setting (`action: 0`), or with `with_range` also its allowed
    /// values (`action: 1`).
    pub fn get(&self, cmd: &str, param: Value, with_range: bool) -> Result<Reply> {
        self.command(cmd, param, if with_range { 1 } else { 0 })
    }

    /// Change a setting.
    pub fn set(&self, cmd: &str, param: Value) -> Result<Reply> {
        self.command(cmd, param, 0)
    }

    fn command(&self, cmd: &str, param: Value, action: u8) -> Result<Reply> {
        let body = json!([{ "cmd": cmd, "action": action, "param": param }]);
        let path = format!("/api.cgi?cmd={cmd}&token={}", self.token);
        let response = https::post(
            &self.host,
            HTTPS_PORT,
            &path,
            "application/json",
            &body.to_string(),
            Some(&self.pin),
        )?;
        parse_reply(&response.body, response.status, cmd)
    }

    pub fn logout(mut self) -> Result<()> {
        self.logged_out = true;
        self.command("Logout", json!({}), 0).map(|_| ())
    }
}

impl Drop for Session {
    /// Best effort, so an early return cannot leak one of the camera's
    /// few sessions.
    fn drop(&mut self) {
        if !self.logged_out {
            let _ = self.command("Logout", json!({}), 0);
        }
    }
}

fn parse_reply(body: &str, status: u16, cmd: &str) -> Result<Reply> {
    let parsed: Value = serde_json::from_str(body)
        .with_context(|| format!("the camera's reply to {cmd} is not JSON (HTTP {status})"))?;
    // Normally an array with one entry per command; errors may be bare.
    let entry = match &parsed {
        Value::Array(items) => items.first().cloned().context("empty reply")?,
        other => other.clone(),
    };
    if entry["code"].as_i64() != Some(0) {
        let detail = entry["error"]["detail"].as_str().unwrap_or("unknown error");
        let code = &entry["error"]["rspCode"];
        bail!("the camera rejected {cmd}: {detail} (rspCode {code})");
    }
    Ok(Reply {
        value: entry.get("value").cloned().ok_or_else(|| anyhow!("{cmd} reply has no value"))?,
        range: entry.get("range").cloned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // Replies written for these tests in the documented shape.

    #[test]
    fn parses_success_with_range() {
        let reply = parse_reply(
            r#"[{"cmd":"GetImage","code":0,"value":{"Image":{"bright":128}},"range":{"Image":{"bright":{"min":0,"max":255}}}}]"#,
            200,
            "GetImage",
        )
        .unwrap();
        assert_eq!(reply.value["Image"]["bright"], 128);
        assert_eq!(reply.range.unwrap()["Image"]["bright"]["max"], 255);
    }

    #[test]
    fn reports_errors() {
        let err = parse_reply(
            r#"[{"cmd":"GetImage","code":1,"error":{"detail":"please login first","rspCode":-6}}]"#,
            200,
            "GetImage",
        )
        .unwrap_err();
        assert!(err.to_string().contains("please login first"));
        assert!(err.to_string().contains("-6"));
        assert!(parse_reply("<html>", 404, "GetImage").unwrap_err().to_string().contains("HTTP 404"));
    }
}
