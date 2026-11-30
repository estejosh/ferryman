//! Syncthing only while iroh is down.
//!
//! iroh is the primary transport for channels; Syncthing is the fallback. This decides
//! whether the managed Syncthing should be running on this machine right now:
//!
//! - `[iroh] enabled = false`: always wanted (the behaviour before the fallback existed);
//! - no good iroh exchange has ever happened here: wanted, so a new machine can bootstrap
//!   (its transports records have not reached its peers yet);
//! - otherwise wanted only while iroh has been unhealthy for
//!   `syncthing_fallback_after_minutes`, and it stops once iroh has been healthy again for
//!   that same period.
//!
//! "Healthy" is read from the same status `ferry lane iroh status` reports
//! ([`health::exchange_healthy`]). The timers are kept in `syncthing-fallback.json` beside
//! the iroh key, so a restart of the worker or the supervisor does not reset them.

use std::path::Path;

use chrono::{DateTime, Duration, Utc};
use serde::{Deserialize, Serialize};

use crate::{STATUS_FILE, config::IrohConfig, health, lane::Status};

/// The timers, in the machine state directory.
pub const STATE_FILE: &str = "syncthing-fallback.json";

/// What the decision remembers between readings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct State {
    /// First unhealthy reading of the current unhealthy streak.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unhealthy_since: Option<DateTime<Utc>>,
    /// First healthy reading of the current healthy streak (only kept while the fallback
    /// is on, since that is the only time it matters).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub healthy_since: Option<DateTime<Utc>>,
    /// When the fallback started (the start of the unhealthy streak that triggered it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fallback_since: Option<DateTime<Utc>>,
    /// Whether this machine has ever had a good iroh exchange. Until it has, Syncthing
    /// stays on for the bootstrap.
    #[serde(default)]
    pub ever_synced: bool,
}

/// Advance the timers with one reading. Returns whether the fallback is active afterwards.
pub fn step(state: &mut State, healthy: bool, now: DateTime<Utc>, after: Duration) -> bool {
    if healthy {
        state.unhealthy_since = None;
        let since = *state.healthy_since.get_or_insert(now);
        if state.fallback_since.is_some() && now - since >= after {
            state.fallback_since = None;
            state.healthy_since = None;
        }
    } else {
        state.healthy_since = None;
        let since = *state.unhealthy_since.get_or_insert(now);
        if state.fallback_since.is_none() && now - since >= after {
            state.fallback_since = Some(since);
        }
    }
    state.fallback_since.is_some()
}

/// What to do about Syncthing now, and why in a sentence a person can read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Decision {
    pub want: bool,
    pub reason: String,
}

/// The decision for the root's `ferry.toml`, with the machine's state directory. Never
/// fails: where something cannot be read, Syncthing stays on, as it was before.
#[must_use]
pub fn decide(root: &Path, now: DateTime<Utc>) -> Decision {
    let config = IrohConfig::load(root);
    match crate::machine_dir() {
        Ok(machine) => decide_with(&config, &machine, now),
        Err(_) => Decision {
            want: true,
            reason: "no machine state directory, so Syncthing stays on".into(),
        },
    }
}

/// [`decide`] with the configuration and the machine directory given.
#[must_use]
pub fn decide_with(config: &IrohConfig, machine: &Path, now: DateTime<Utc>) -> Decision {
    if !config.enabled {
        return Decision {
            want: true,
            reason: "[iroh] is off on this machine, so Syncthing is always on".into(),
        };
    }
    let after =
        Duration::try_minutes(i64::try_from(config.syncthing_fallback_after_minutes).unwrap_or(0))
            .unwrap_or(Duration::MAX);
    let status = Status::read(&machine.join(STATUS_FILE));
    let file = machine.join(STATE_FILE);
    let mut state: State = std::fs::read(&file)
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default();
    let before = state.clone();
    let healthy = status
        .as_ref()
        .is_some_and(|s| health::exchange_healthy(s, now, after));
    if status
        .as_ref()
        .is_some_and(|s| s.peers.values().any(|peer| peer.last_sync.is_some()))
    {
        state.ever_synced = true;
    }
    step(&mut state, healthy, now, after);
    if state != before
        && let Ok(bytes) = serde_json::to_vec_pretty(&state)
    {
        let temp = file.with_extension("json.tmp");
        if std::fs::write(&temp, bytes).is_ok() {
            let _ = std::fs::rename(&temp, &file);
        }
    }
    let minutes = config.syncthing_fallback_after_minutes;
    if !state.ever_synced {
        return Decision {
            want: true,
            reason: "no iroh exchange has completed on this machine yet, so Syncthing stays on \
                     to bootstrap"
                .into(),
        };
    }
    if let Some(since) = state.fallback_since {
        return Decision {
            want: true,
            reason: format!(
                "Syncthing fallback active since {} (iroh unhealthy for {minutes} minute(s) or \
                 more; it stops after iroh is healthy for {minutes} minute(s))",
                since.to_rfc3339()
            ),
        };
    }
    let reason = match state.unhealthy_since {
        Some(since) => format!(
            "iroh is unhealthy since {} but has not been for {minutes} minute(s) yet",
            since.to_rfc3339()
        ),
        None => "iroh is healthy; Syncthing is not needed".into(),
    };
    Decision {
        want: false,
        reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lane::PeerStatus;

    fn at(minute: i64) -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000 + minute * 60, 0).unwrap()
    }

    fn after() -> Duration {
        Duration::minutes(10)
    }

    #[test]
    fn healthy_lane_never_starts_the_fallback() {
        let mut s = State::default();
        for minute in 0..60 {
            assert!(!step(&mut s, true, at(minute), after()));
        }
        assert!(s.fallback_since.is_none());
    }

    #[test]
    fn down_under_the_threshold_is_not_a_fallback_but_past_it_is_since_the_first_bad_reading() {
        let mut s = State::default();
        assert!(!step(&mut s, false, at(0), after()));
        assert!(!step(&mut s, false, at(9), after()));
        assert!(step(&mut s, false, at(10), after()));
        assert_eq!(
            s.fallback_since,
            Some(at(0)),
            "since the streak began, not since it counted"
        );
    }

    #[test]
    fn recovery_takes_the_full_period_and_a_blip_restarts_it() {
        let mut s = State::default();
        step(&mut s, false, at(0), after());
        step(&mut s, false, at(10), after());
        assert!(step(&mut s, true, at(20), after()));
        assert!(
            step(&mut s, true, at(29), after()),
            "not yet healthy for 10 minutes"
        );
        // A bad reading in the middle restarts the healthy count.
        assert!(step(&mut s, false, at(30), after()));
        assert!(step(&mut s, true, at(31), after()));
        assert!(
            step(&mut s, true, at(40), after()),
            "only 9 minutes since the restart"
        );
        assert!(
            !step(&mut s, true, at(41), after()),
            "healthy for 10 minutes: stops"
        );
        assert!(s.fallback_since.is_none());
    }

    fn config(enabled: bool) -> IrohConfig {
        IrohConfig {
            enabled,
            ..Default::default()
        }
    }

    fn healthy_status(now: DateTime<Utc>) -> Status {
        Status {
            endpoint_id: "e".into(),
            relay_connected: true,
            updated: Some(now),
            ..Default::default()
        }
    }

    fn write_status(machine: &Path, status: &Status) {
        std::fs::write(
            machine.join(STATUS_FILE),
            serde_json::to_vec(status).unwrap(),
        )
        .unwrap();
    }

    #[test]
    fn iroh_off_keeps_syncthing_on() {
        let dir = tempfile::tempdir().unwrap();
        let d = decide_with(&config(false), dir.path(), at(0));
        assert!(d.want);
        assert!(!dir.path().join(STATE_FILE).exists(), "nothing is recorded");
    }

    #[test]
    fn lane_healthy_after_a_first_exchange_means_no_syncthing() {
        let dir = tempfile::tempdir().unwrap();
        let mut status = healthy_status(at(0));
        status.peers.insert(
            "peer".into(),
            PeerStatus {
                last_sync: Some(at(0)),
                ..Default::default()
            },
        );
        write_status(dir.path(), &status);
        let d = decide_with(&config(true), dir.path(), at(0));
        assert!(!d.want, "{}", d.reason);
    }

    #[test]
    fn a_machine_that_never_synced_keeps_syncthing_to_bootstrap() {
        let dir = tempfile::tempdir().unwrap();
        write_status(dir.path(), &healthy_status(at(0)));
        assert!(decide_with(&config(true), dir.path(), at(0)).want);
    }

    #[test]
    fn lane_down_past_the_threshold_starts_and_recovery_stops_it() {
        let dir = tempfile::tempdir().unwrap();
        let mut synced = healthy_status(at(0));
        synced.relay_connected = false;
        synced.peers.insert(
            "peer".into(),
            PeerStatus {
                last_sync: Some(at(0)),
                ..Default::default()
            },
        );
        // Healthy and synced once, so the bootstrap rule is out of the way.
        write_status(dir.path(), &synced);
        assert!(!decide_with(&config(true), dir.path(), at(0)).want);

        // Down: no relay, and the last exchange is older than the threshold.
        let down = Status {
            updated: Some(at(30)),
            ..synced.clone()
        };
        write_status(dir.path(), &down);
        assert!(
            !decide_with(&config(true), dir.path(), at(30)).want,
            "just went down"
        );
        let d = decide_with(&config(true), dir.path(), at(41));
        assert!(d.want, "{}", d.reason);
        assert!(d.reason.contains("fallback active"), "{}", d.reason);

        // Recovered: relay back, and healthy for the full period.
        write_status(dir.path(), &healthy_status(at(50)));
        assert!(
            decide_with(&config(true), dir.path(), at(50)).want,
            "healthy, not yet"
        );
        // The lane rewrites its status every pass, so the reading at minute 61 is fresh.
        write_status(dir.path(), &healthy_status(at(61)));
        assert!(
            !decide_with(&config(true), dir.path(), at(61)).want,
            "healthy 10 minutes: stopped"
        );
    }

    #[test]
    fn a_stale_status_counts_as_down() {
        let dir = tempfile::tempdir().unwrap();
        let mut synced = healthy_status(at(0));
        synced.peers.insert(
            "peer".into(),
            PeerStatus {
                last_sync: Some(at(0)),
                ..Default::default()
            },
        );
        write_status(dir.path(), &synced);
        let _ = decide_with(&config(true), dir.path(), at(0));
        // Status file last written at minute 0; the lane is gone. Stale from minute 30 on,
        // so the fallback starts ten minutes later, not at once.
        assert!(!decide_with(&config(true), dir.path(), at(30)).want);
        let d = decide_with(&config(true), dir.path(), at(41));
        assert!(d.want, "{}", d.reason);
    }
}
