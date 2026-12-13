//! The local wake signal (Josh, 13 Dec): the moment ferry writes something a waiting agent should
//! act on - a hand-in's result, a message, the master's answer - it tells whoever on this machine
//! asked to be woken, so nobody has to poll for it.
//!
//! A listener registers by writing `<machine state>/wake/<name>.port`, holding one UDP port on
//! 127.0.0.1 (see [`register`]; Charon writes the same file from Python). Each write then sends one
//! small JSON datagram to every registered port:
//!
//! ```json
//! {"kind": "result", "project": "hone", "id": "o-123", "at": "2026-12-13T16:00:00Z"}
//! ```
//!
//! `kind` is `result`, `message` or `answer`. It is a nudge, not the event itself: a listener reads
//! the channel as usual to see what changed, and a missed datagram costs only latency, because the
//! files are still there. So sending is fire-and-forget: it never blocks, never fails the write it
//! follows, and a stale port file (nobody listening) costs nothing. Writes that arrive by sync from
//! another machine send nothing here; a listener that cares keeps a slow check of its own.
//!
//! Built for any agent: an idle worker can register a port and sleep until a signal for its
//! project arrives. Only Charon listens today.

use std::net::{Ipv4Addr, UdpSocket};
use std::path::PathBuf;

use anyhow::{Context, Result, bail};

/// Where listeners register: `wake/` in this machine's state directory.
#[must_use]
pub fn dir() -> Option<PathBuf> {
    crate::licensing::machine_state_dir().map(|state| state.join("wake"))
}

/// Ask to be woken: write `wake/<name>.port` holding `port`. Replaces an earlier registration
/// under the same name.
///
/// # Errors
/// The name is not a safe file name, or there is no machine state directory to write in.
pub fn register(name: &str, port: u16) -> Result<PathBuf> {
    if !crate::is_safe_component(name) {
        bail!("{name:?} is not a listener name");
    }
    let dir = dir().context("no machine state directory for wake listeners")?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(format!("{name}.port"));
    let tmp = dir.join(format!(".{name}.port.tmp"));
    std::fs::write(&tmp, port.to_string())?;
    std::fs::rename(&tmp, &path)?;
    Ok(path)
}

/// The ports registered now.
fn ports() -> Vec<u16> {
    let Some(dir) = dir() else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".port"))
        .filter_map(|e| std::fs::read_to_string(e.path()).ok())
        .filter_map(|text| text.trim().parse().ok())
        .filter(|port| *port != 0)
        .collect()
}

/// Tell every registered listener that `kind` happened to `id` in `project`. Never fails and
/// never blocks: a wake signal must not cost the write it follows.
pub fn signal(kind: &str, project: &str, id: &str) {
    let ports = ports();
    if ports.is_empty() {
        return;
    }
    let Ok(socket) = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)) else {
        return;
    };
    let body = serde_json::json!({
        "kind": kind,
        "project": project,
        "id": id,
        "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
    })
    .to_string();
    for port in ports {
        let _ = socket.send_to(body.as_bytes(), (Ipv4Addr::LOCALHOST, port));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn listener(name: &str) -> UdpSocket {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        register(name, socket.local_addr().unwrap().port()).unwrap();
        socket
    }

    fn next(socket: &UdpSocket) -> serde_json::Value {
        let mut buf = [0u8; 2048];
        let n = socket.recv(&mut buf).expect("a wake signal");
        serde_json::from_slice(&buf[..n]).unwrap()
    }

    #[test]
    fn every_registered_listener_hears_each_signal() {
        let (a, b) = (listener("charon"), listener("a-worker"));
        signal("result", "hone", "o-123");
        for socket in [&a, &b] {
            let got = next(socket);
            assert_eq!(
                (
                    got["kind"].as_str(),
                    got["project"].as_str(),
                    got["id"].as_str()
                ),
                (Some("result"), Some("hone"), Some("o-123"))
            );
            assert!(got["at"].as_str().is_some_and(|at| at.ends_with('Z')));
        }
    }

    #[test]
    fn nobody_listening_costs_nothing_and_a_bad_name_is_refused() {
        // A registration with no socket behind it, and none at all: neither fails the caller.
        register("gone", 9).unwrap();
        signal("message", "p", "m-1");
        assert!(register("../escape", 1).is_err());
    }
}
