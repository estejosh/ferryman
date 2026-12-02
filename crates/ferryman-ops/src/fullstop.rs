//! Full stop: one switch that stops the machine's heavy local work for a meeting.
//!
//! Josh (1 Dec 2026): he must have a button that stops everything heavy at once, and he does
//! not use a command line, so the tray has the button and `ferry sched stop` / `resume` are
//! for scripts. While a full stop holds:
//!
//! - the GPU lane grants nothing new, and every tenant server it has up is stopped, so the
//!   card's memory is free ([`crate::gpu::Gpu::step_at`] does this on every turn);
//! - every GPU job holding a grant is stopped. This is the one place Ferryman kills a running
//!   job, and only because Josh asked for it on this button. ADR 0033's no-kill rule covers
//!   every other path. A checkpointed unit may be lost;
//! - CPU jobs handed to [`engage`] are suspended, not killed, and are continued when the stop
//!   ends.
//!
//! Remote and central-engine work keeps running: only this machine's heavy work stops.
//!
//! The stop lasts until [`end`] (`ferry sched resume`, or the tray's Resume) or
//! [`LIMIT_SECS`], whichever comes first, so a forgotten stop does not cost the night. The
//! worker calls [`enforce`] on every pass, so an expired stop resumes its CPU jobs even when
//! no GPU lane exists.
//!
//! The state is one file in the machine's state directory, written atomically. A file that
//! cannot be read counts as no stop; that is the only way a stop can end without anyone
//! asking, so it is named here rather than hidden.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// How long a full stop lasts unless it is resumed first: three hours.
pub const LIMIT_SECS: u64 = 3 * 60 * 60;

/// A full stop in force, or the record of one that ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stop {
    /// Seconds since the epoch, when it was pressed.
    pub since: u64,
    /// When it ends if nobody resumes it first.
    pub until: u64,
    /// Why it was pressed, as the person who pressed it typed it (or "pressed from the tray").
    pub reason: String,
    /// CPU jobs this stop suspended. They are continued when the stop ends.
    #[serde(default)]
    pub suspended: Vec<u32>,
}

impl Stop {
    #[must_use]
    pub fn in_force(&self, now: u64) -> bool {
        now < self.until
    }
}

/// Stop and continue a process. A trait so tests can use fake jobs; [`Os`] is the real one.
pub trait Suspend {
    /// True when the process was suspended.
    fn suspend(&self, pid: u32) -> bool;
    /// True when the process was continued.
    fn resume(&self, pid: u32) -> bool;
}

/// The real process control. Unix only: a stopped process is `SIGSTOP`ped and continued with
/// `SIGCONT`. Windows has no safe way to suspend another process from here (the call is
/// `NtSuspendProcess`, and this crate forbids `unsafe`), so there every suspend reports
/// that it failed, and [`engage`] says so. That is a real gap on Windows machines.
pub struct Os;

impl Suspend for Os {
    fn suspend(&self, pid: u32) -> bool {
        signal(pid, "STOP")
    }

    fn resume(&self, pid: u32) -> bool {
        signal(pid, "CONT")
    }
}

#[cfg(unix)]
fn signal(pid: u32, sig: &str) -> bool {
    ferryman_channel::proc::command("kill")
        .arg(format!("-{sig}"))
        .arg(pid.to_string())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(not(unix))]
fn signal(_pid: u32, _sig: &str) -> bool {
    false
}

/// Where the stop is recorded: `<machine state>/fullstop.json`.
#[must_use]
pub fn state_path() -> Option<PathBuf> {
    ferryman_channel::licensing::machine_state_dir().map(|dir| dir.join("fullstop.json"))
}

/// The full stop in force at `now`, if there is one.
#[must_use]
pub fn current(now: u64) -> Option<Stop> {
    read(&state_path()?).filter(|stop| stop.in_force(now))
}

/// Press the button: suspend the CPU jobs given and start the stop. A stop already in force
/// is left alone: pressing again does not extend it. Returns the stop and what went wrong.
///
/// # Errors
/// The state cannot be written.
pub fn engage(
    now: u64,
    reason: &str,
    cpu_jobs: &[u32],
    suspend: &dyn Suspend,
) -> Result<(Stop, Vec<String>)> {
    let path = state_path().context("no machine state directory on this machine")?;
    engage_at(&path, now, reason, cpu_jobs, suspend)
}

/// [`engage`] at an explicit path.
///
/// # Errors
/// The state cannot be written.
pub fn engage_at(
    path: &Path,
    now: u64,
    reason: &str,
    cpu_jobs: &[u32],
    suspend: &dyn Suspend,
) -> Result<(Stop, Vec<String>)> {
    // An expired stop still on disk is ended first, so its jobs are continued before a new
    // stop records its own.
    enforce_at(path, now, suspend)?;
    if let Some(stop) = read(path).filter(|stop| stop.in_force(now)) {
        return Ok((
            stop,
            vec!["already in a full stop; it keeps its end time".into()],
        ));
    }
    let mut problems = Vec::new();
    let mut suspended = Vec::new();
    for &pid in cpu_jobs {
        if suspend.suspend(pid) {
            suspended.push(pid);
        } else {
            problems.push(format!(
                "process {pid} could not be suspended on this machine, so it keeps running"
            ));
        }
    }
    let stop = Stop {
        since: now,
        until: now + LIMIT_SECS,
        reason: reason.to_string(),
        suspended,
    };
    write(path, &stop)?;
    Ok((stop, problems))
}

/// Resume the stop: continue its suspended jobs and remove it. `None` when there was no stop.
///
/// # Errors
/// The state cannot be removed.
pub fn end(suspend: &dyn Suspend) -> Result<Option<(Stop, Vec<String>)>> {
    let Some(path) = state_path() else {
        return Ok(None);
    };
    end_at(&path, suspend)
}

/// [`end`] at an explicit path.
///
/// # Errors
/// The state cannot be removed.
pub fn end_at(path: &Path, suspend: &dyn Suspend) -> Result<Option<(Stop, Vec<String>)>> {
    let Some(stop) = read(path) else {
        return Ok(None);
    };
    let mut problems = Vec::new();
    for &pid in &stop.suspended {
        if !suspend.resume(pid) {
            problems.push(format!(
                "process {pid} could not be continued; resume it by hand"
            ));
        }
    }
    std::fs::remove_file(path).with_context(|| format!("remove {}", path.display()))?;
    Ok(Some((stop, problems)))
}

/// End the stop if its time is up. The worker calls this on every pass. `None` when nothing
/// expired.
///
/// # Errors
/// The state cannot be removed.
pub fn enforce(now: u64, suspend: &dyn Suspend) -> Result<Option<(Stop, Vec<String>)>> {
    let Some(path) = state_path() else {
        return Ok(None);
    };
    enforce_at(&path, now, suspend)
}

/// [`enforce`] at an explicit path.
///
/// # Errors
/// The state cannot be removed.
pub fn enforce_at(
    path: &Path,
    now: u64,
    suspend: &dyn Suspend,
) -> Result<Option<(Stop, Vec<String>)>> {
    match read(path) {
        Some(stop) if !stop.in_force(now) => end_at(path, suspend),
        _ => Ok(None),
    }
}

fn read(path: &Path) -> Option<Stop> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

fn write(path: &Path, stop: &Stop) -> Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(stop)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use super::*;

    /// Records what it was asked. `refuse` are the pids it cannot suspend.
    #[derive(Default)]
    struct Fake {
        refuse: Vec<u32>,
        log: RefCell<Vec<String>>,
    }

    impl Suspend for Fake {
        fn suspend(&self, pid: u32) -> bool {
            self.log.borrow_mut().push(format!("stop {pid}"));
            !self.refuse.contains(&pid)
        }

        fn resume(&self, pid: u32) -> bool {
            self.log.borrow_mut().push(format!("cont {pid}"));
            true
        }
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = tempfile::Builder::new()
            .prefix(&format!("fullstop-{name}-"))
            .tempdir()
            .unwrap()
            .keep();
        dir.join("fullstop.json")
    }

    #[test]
    fn engage_suspends_cpu_jobs_and_end_continues_them() {
        let path = scratch("engage");
        let fake = Fake::default();
        let (stop, problems) = engage_at(&path, 1_000, "meeting", &[41, 42], &fake).unwrap();
        assert!(problems.is_empty());
        assert_eq!(stop.until, 1_000 + LIMIT_SECS);
        assert!(read(&path).is_some_and(|s| s.in_force(1_000)));

        let ended = end_at(&path, &fake).unwrap().unwrap().0;
        assert_eq!(ended.suspended, [41, 42]);
        assert_eq!(
            *fake.log.borrow(),
            ["stop 41", "stop 42", "cont 41", "cont 42"]
        );
        assert!(!path.exists(), "ending removes the stop");
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_job_that_cannot_be_suspended_is_reported_not_hidden() {
        let path = scratch("refuse");
        let fake = Fake {
            refuse: vec![7],
            ..Fake::default()
        };
        let (stop, problems) = engage_at(&path, 0, "x", &[7], &fake).unwrap();
        assert!(stop.suspended.is_empty());
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("process 7"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn pressing_again_does_not_extend_the_stop() {
        let path = scratch("again");
        let fake = Fake::default();
        engage_at(&path, 100, "first", &[], &fake).unwrap();
        let (stop, problems) = engage_at(&path, 5_000, "second", &[], &fake).unwrap();
        assert_eq!(stop.until, 100 + LIMIT_SECS);
        assert_eq!(stop.reason, "first");
        assert_eq!(problems.len(), 1);
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn the_stop_ends_by_itself_after_three_hours_and_continues_its_jobs() {
        let path = scratch("expiry");
        let fake = Fake::default();
        engage_at(&path, 0, "meeting", &[9], &fake).unwrap();
        assert!(read(&path).unwrap().in_force(LIMIT_SECS - 1));
        assert!(enforce_at(&path, LIMIT_SECS - 1, &fake).unwrap().is_none());
        assert!(path.exists());

        let (ended, _) = enforce_at(&path, LIMIT_SECS, &fake).unwrap().unwrap();
        assert_eq!(ended.suspended, [9]);
        assert!(!path.exists());
        assert!(fake.log.borrow().contains(&"cont 9".to_string()));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn an_expired_stop_is_ended_before_a_new_one_is_pressed() {
        let path = scratch("reengage");
        let fake = Fake::default();
        engage_at(&path, 0, "old", &[3], &fake).unwrap();
        let (stop, _) = engage_at(&path, LIMIT_SECS + 10, "new", &[4], &fake).unwrap();
        assert_eq!(stop.reason, "new");
        assert!(fake.log.borrow().contains(&"cont 3".to_string()));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
