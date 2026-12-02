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
//! - this machine's CPU-heavy jobs are suspended, not killed, and are continued when the stop
//!   ends. The list of them is [`LocalJob`]: the worker writes an entry when it starts an
//!   engine and removes it when the run ends;
//! - no new work is claimed, whatever lane it would run in ([`holds`] is what the worker's
//!   gate asks before a claim, and what a lane asks before a grant).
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
//!
//! # Why the CPU jobs are a local list and not the channel's heartbeats
//!
//! A heartbeat already carries the engine's pid, and reading it here would need no new file.
//! It is also unsigned and travels between machines, so its pid is a claim: honouring it on a
//! fleet machine would let anyone who can write to the channel name any local process and
//! have it suspended. The list below is machine-local truth, written by the process that did
//! the spawn, and every entry is checked against the process's real start time, so a reused
//! pid is never mistaken for the job.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use ferryman_channel::ledger::LedgerEntry;
use ferryman_channel::{AgentIdentity, ProjectRoute};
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
    /// Whether the process still exists.
    ///
    /// A suspended job that finished on its own - it was resumed by hand, or the worker
    /// restarted - needs no continuation and must not be reported as a failure to continue.
    /// Defaults to true, so a test double need not know about processes at all.
    fn running(&self, _pid: u32) -> bool {
        true
    }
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

    fn running(&self, pid: u32) -> bool {
        crate::agent::process_alive(pid)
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

/// Whether a full stop holds right now.
///
/// What the worker's claim gate and any lane asks before granting: no new heavy work starts
/// on this machine while it is true.
#[must_use]
pub fn holds() -> bool {
    current(crate::gpu::now()).is_some()
}

/// One heavy job this machine started: an engine process running an order.
///
/// The worker writes this when it spawns the engine and removes it when the run ends. It is
/// local truth, so a stop can suspend exactly what this machine started and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LocalJob {
    pub pid: u32,
    pub order_id: String,
    pub agent: String,
    pub project: String,
    /// When the process started, as the operating system reports it (seconds since the
    /// epoch). A pid reused by an unrelated process does not match this, so a stale entry
    /// can never suspend a stranger.
    pub started_at: u64,
}

/// Where the jobs are listed: `<machine state>/heavy-jobs/`.
#[must_use]
pub fn jobs_dir() -> Option<PathBuf> {
    ferryman_channel::licensing::machine_state_dir().map(|dir| dir.join("heavy-jobs"))
}

/// Note a job this machine has just started, so a full stop can find it.
///
/// # Errors
/// The list cannot be written.
pub fn note_job(job: &LocalJob) -> Result<()> {
    let dir = jobs_dir().context("no machine state directory on this machine")?;
    note_job_at(&dir, job)
}

/// [`note_job`] in an explicit directory.
///
/// # Errors
/// The list cannot be written.
pub fn note_job_at(dir: &Path, job: &LocalJob) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(format!("{}.json", job.pid));
    let tmp = dir.join(format!("{}.json.tmp", job.pid));
    std::fs::write(&tmp, serde_json::to_vec_pretty(job)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// The job ended: forget it. Best effort, because the run has already finished.
pub fn forget_job(pid: u32) {
    if let Some(dir) = jobs_dir() {
        let _ = std::fs::remove_file(dir.join(format!("{pid}.json")));
    }
}

/// The jobs this machine started that are still running.
#[must_use]
pub fn jobs() -> Vec<LocalJob> {
    jobs_dir().map(|dir| jobs_in(&dir)).unwrap_or_default()
}

/// [`jobs`] in an explicit directory.
#[must_use]
pub fn jobs_in(dir: &Path) -> Vec<LocalJob> {
    jobs_in_with(dir, process_start)
}

/// [`jobs_in`] with the process table supplied, so a test needs no real processes.
#[must_use]
pub fn jobs_in_with(dir: &Path, start: impl Fn(u32) -> Option<u64>) -> Vec<LocalJob> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut jobs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let named = path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.ends_with(".json"));
        if !named {
            continue;
        }
        let parsed = std::fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str::<LocalJob>(&text).ok());
        match parsed {
            Some(job) if start(job.pid) == Some(job.started_at) => jobs.push(job),
            // The run ended, or the pid now belongs to something else: the entry is stale
            // and is removed rather than kept as a file that can never match again.
            _ => {
                let _ = std::fs::remove_file(&path);
            }
        }
    }
    jobs.sort_by_key(|job| job.pid);
    jobs
}

/// When `pid` started, in seconds since the epoch, if it is running on this machine.
#[must_use]
pub fn process_start(pid: u32) -> Option<u64> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, System};
    if pid <= 1 {
        return None;
    }
    let mut system = System::new();
    let target = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::nothing(),
    );
    system.process(target).map(sysinfo::Process::start_time)
}

/// Record the stop in the channel as a signed entry, when this machine has a fleet channel.
///
/// The fleet channel is where a fact true of the whole machine belongs (ADR 0026), and the
/// machine's own identity signs it, so every member can verify who stopped what and why.
/// `Ok(None)` when there is no fleet channel here: a single-machine root still stops, it just
/// has nowhere fleet-wide to say so.
///
/// # Errors
/// The fleet channel exists but the entry cannot be written or signed.
pub fn record_for_machine(kind: &str, summary: &str) -> Result<Option<LedgerEntry>> {
    let Some(root) = ferryman_channel::ferry::find_root() else {
        return Ok(None);
    };
    record_in(&root, kind, summary)
}

/// [`record_for_machine`] in an explicit root.
///
/// # Errors
/// The fleet channel exists but the entry cannot be written or signed.
pub fn record_in(
    root: &ferryman_channel::ferry::Root,
    kind: &str,
    summary: &str,
) -> Result<Option<LedgerEntry>> {
    if !ferryman_channel::fleethome::exists(root) {
        return Ok(None);
    }
    let identity = crate::fleethome::machine_identity(root)?;
    let route = ferryman_channel::fleethome::route(root);
    record(&route, &identity, kind, summary).map(Some)
}

/// Append a signed ledger entry for this stop, by `identity`, to `route`'s channel.
///
/// # Errors
/// The ledger cannot be written.
pub fn record(
    route: &ProjectRoute,
    identity: &AgentIdentity,
    kind: &str,
    summary: &str,
) -> Result<LedgerEntry> {
    ferryman_channel::ledger::append_ledger_entry(
        route,
        identity,
        kind,
        identity.name(),
        summary,
        None,
    )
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
        // A job that ended while it was suspended needs nothing, and saying it "could not be
        // continued" would send the operator looking for a process that is already gone.
        if !suspend.running(pid) {
            continue;
        }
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

    /// Records what it was asked. `refuse` are the pids it cannot suspend; `gone` are the
    /// pids whose process has ended.
    #[derive(Default)]
    struct Fake {
        refuse: Vec<u32>,
        gone: Vec<u32>,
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

        fn running(&self, pid: u32) -> bool {
            !self.gone.contains(&pid)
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

    #[test]
    fn a_suspended_job_that_ended_by_itself_is_not_reported_on_resume() {
        let path = scratch("gone");
        engage_at(&path, 0, "meeting", &[5], &Fake::default()).unwrap();
        let gone = Fake {
            gone: vec![5],
            ..Fake::default()
        };
        let (stop, problems) = end_at(&path, &gone).unwrap().unwrap();
        assert_eq!(stop.suspended, [5]);
        assert!(problems.is_empty(), "{problems:?}");
        assert!(
            gone.log.borrow().is_empty(),
            "a job that is already gone is not signalled, and not called a problem"
        );
    }

    fn job(pid: u32, started_at: u64) -> LocalJob {
        LocalJob {
            pid,
            order_id: format!("order-{pid}"),
            agent: "an-agent".into(),
            project: "a-project".into(),
            started_at,
        }
    }

    #[test]
    fn a_noted_job_is_found_while_it_runs_and_gone_once_it_ends() {
        let dir = tempfile::tempdir().unwrap();
        let noted = job(4242, 1_000);
        note_job_at(dir.path(), &noted).unwrap();
        let running = |pid: u32| (pid == 4242).then_some(1_000u64);
        assert_eq!(jobs_in_with(dir.path(), running), [noted]);
        // The run ended: the entry is dropped, and so is its file, so nothing can act on it.
        assert!(jobs_in_with(dir.path(), |_| None).is_empty());
        assert!(!dir.path().join("4242.json").exists());
    }

    #[test]
    fn a_pid_reused_by_another_process_is_never_taken_for_the_job() {
        let dir = tempfile::tempdir().unwrap();
        note_job_at(dir.path(), &job(7, 1_000)).unwrap();
        // The same number, started at a different time: a stranger, not our job.
        assert!(jobs_in_with(dir.path(), |_| Some(9_000)).is_empty());
        assert!(!dir.path().join("7.json").exists());
    }

    #[test]
    fn a_full_stop_suspends_what_this_machine_listed_and_ends_within_five_seconds() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fullstop.json");
        let jobs_dir = dir.path().join("heavy-jobs");
        note_job_at(&jobs_dir, &job(11, 1_000)).unwrap();
        note_job_at(&jobs_dir, &job(12, 1_000)).unwrap();
        let pids: Vec<u32> = jobs_in_with(&jobs_dir, |_| Some(1_000))
            .into_iter()
            .map(|job| job.pid)
            .collect();
        let fake = Fake::default();
        let start = std::time::Instant::now();
        let (stop, problems) = engage_at(&path, 2_000, "meeting", &pids, &fake).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(stop.suspended, [11, 12]);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        // Resume continues both, in the order they were suspended.
        end_at(&path, &fake).unwrap().unwrap();
        assert_eq!(
            *fake.log.borrow(),
            ["stop 11", "stop 12", "cont 11", "cont 12"]
        );
    }

    /// The real thing, on Linux: a real child process is suspended by the button and
    /// continued by resume, both within five seconds. The fake above proves the wiring; this
    /// proves the `kill -STOP` / `kill -CONT` shell calls actually do what the trait claims.
    #[cfg(unix)]
    #[test]
    fn the_real_os_suspend_stops_a_real_process_and_resume_continues_it() {
        use std::process::{Command, Stdio};

        fn state(pid: u32) -> Option<char> {
            let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
            // `pid (comm) S ...`: comm may hold spaces or brackets, so read after the last ')'.
            let after = stat.rsplit_once(')')?.1;
            after.split_whitespace().next()?.chars().next()
        }

        let mut child = Command::new("sleep")
            .arg("30")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("start a child to suspend");
        let pid = child.id();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("fullstop.json");
        let started_at = process_start(pid).expect("the OS knows when the child started");
        note_job_at(
            &dir.path().join("heavy-jobs"),
            &LocalJob {
                pid,
                order_id: "order".into(),
                agent: "agent".into(),
                project: "project".into(),
                started_at,
            },
        )
        .unwrap();

        let pressed = std::time::Instant::now();
        let (stop, problems) = engage_at(&path, 1_000, "meeting", &[pid], &Os).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(stop.suspended, [pid]);
        while state(pid) != Some('T') {
            assert!(
                pressed.elapsed() < std::time::Duration::from_secs(5),
                "the child must be suspended within five seconds"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        end_at(&path, &Os).unwrap().unwrap();
        let resumed = std::time::Instant::now();
        while state(pid) == Some('T') {
            assert!(
                resumed.elapsed() < std::time::Duration::from_secs(5),
                "resume must continue the child within five seconds"
            );
            std::thread::sleep(std::time::Duration::from_millis(50));
        }

        let _ = child.kill();
        let _ = child.wait();
    }

    #[test]
    fn the_stop_is_recorded_as_a_signed_entry_in_the_channel() {
        let dir = tempfile::tempdir().unwrap();
        ferryman_channel::licensing::use_machine_state_dir_per_thread(dir.path().join("machine"));
        let root = ferryman_channel::ferry::Root {
            path: dir.path().to_path_buf(),
        };
        std::fs::create_dir_all(root.fleet_dir()).unwrap();
        std::fs::write(root.fleet_dir().join("master.json"), "{}").unwrap();
        let identity = crate::fleethome::machine_identity(&root).unwrap();

        let entry = record_in(&root, "full-stop", "pressed: meeting")
            .unwrap()
            .unwrap();
        assert_eq!(entry.kind, "full-stop");
        assert_eq!(entry.signed_by.as_deref(), Some(identity.name()));
        assert!(entry.signature.is_some());

        // Verified the way another machine would: the roster pins the signer's key.
        let mut route = ferryman_channel::fleethome::route(&root);
        route.agents = vec![ferryman_channel::AgentRoute {
            name: identity.name().to_owned(),
            role: "machine".into(),
            capabilities: Vec::new(),
            public_key: Some(identity.public_key_hex()),
            encryption_key: None,
        }];
        let log = ferryman_channel::ledger::read_ledger(&route).unwrap();
        assert!(log.intact, "the stop's entry must verify: {log:?}");
        assert_eq!(log.entries.len(), 1);
        assert_eq!(log.entries[0].summary, "pressed: meeting");
    }

    #[test]
    fn a_root_with_no_fleet_channel_has_nowhere_to_record_and_still_stops() {
        let dir = tempfile::tempdir().unwrap();
        let root = ferryman_channel::ferry::Root {
            path: dir.path().to_path_buf(),
        };
        assert!(
            record_in(&root, "full-stop", "pressed").unwrap().is_none(),
            "no fleet channel means no fleet entry, not an error"
        );
    }
}
