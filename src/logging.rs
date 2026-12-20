//! A log file for runs without a terminal.
//!
//! Lookout reports problems on stderr. Started from the desktop menu, stderr
//! goes nowhere, so a crash left no message. When stderr is not a terminal,
//! it is pointed at `$XDG_STATE_HOME/lookout/lookout.log` (normally
//! `~/.local/state/lookout/lookout.log`): Lookout's own messages, GTK and
//! GStreamer warnings and Rust panic messages all end up there.

use std::fs::{self, OpenOptions};
use std::io::{IsTerminal, Write};
use std::os::fd::AsRawFd;
use std::path::PathBuf;

/// Past this size the log is moved to `lookout.log.old` at start-up.
const MAX_LOG_BYTES: u64 = 1024 * 1024;

pub fn log_path() -> PathBuf {
    // XDG base directories: $XDG_STATE_HOME if set (and absolute), else ~/.local/state.
    let state = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| gtk::glib::home_dir().join(".local").join("state"));
    state.join("lookout").join("lookout.log")
}

/// Send stderr to the log file, unless it is a terminal. Failures are
/// ignored: logging must never stop Lookout from starting.
pub fn start() {
    if std::io::stderr().is_terminal() {
        return;
    }
    let path = log_path();
    let _ = redirect_stderr(&path);
}

fn redirect_stderr(path: &PathBuf) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    if fs::metadata(path).is_ok_and(|m| m.len() > MAX_LOG_BYTES) {
        let _ = fs::rename(path, path.with_extension("log.old"));
    }
    let mut file = OpenOptions::new().create(true).append(true).open(path)?;
    let now = gtk::glib::DateTime::now_local()
        .ok()
        .and_then(|t| t.format("%Y-%m-%d %H:%M:%S").ok())
        .map(|t| t.to_string())
        .unwrap_or_default();
    writeln!(file, "--- {now} Lookout {} started (pid {})", env!("CARGO_PKG_VERSION"), std::process::id())?;
    // SAFETY: dup2 onto fd 2 only replaces where stderr writes; the file
    // stays open through the duplicate after `file` is dropped.
    if unsafe { libc::dup2(file.as_raw_fd(), libc::STDERR_FILENO) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn writes_a_start_line_and_rotates_large_logs() {
        let dir = std::env::temp_dir().join(format!("lookout-log-test-{}", std::process::id()));
        let path = dir.join("lookout.log");
        fs::create_dir_all(&dir).unwrap();
        fs::write(&path, vec![b'x'; (MAX_LOG_BYTES + 1) as usize]).unwrap();

        // Redirect a copy of stderr, not the test runner's own.
        let saved = unsafe { libc::dup(libc::STDERR_FILENO) };
        redirect_stderr(&path).unwrap();
        // Straight to fd 2, as GTK and GStreamer write (the test harness
        // captures eprintln!).
        let message = b"lookout: test message\n";
        unsafe { libc::write(libc::STDERR_FILENO, message.as_ptr().cast(), message.len()) };
        unsafe {
            libc::dup2(saved, libc::STDERR_FILENO);
            libc::close(saved);
        }

        let log = fs::read_to_string(&path).unwrap();
        assert!(log.contains("Lookout") && log.contains("started"), "{log}");
        assert!(log.contains("lookout: test message"), "{log}");
        assert_eq!(fs::metadata(path.with_extension("log.old")).unwrap().len(), MAX_LOG_BYTES + 1);
        fs::remove_dir_all(dir).unwrap();
    }
}
