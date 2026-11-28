//! Fleet plumbing health: named services that must be up, scheduled jobs that must have
//! run recently, mounts that must be present. `[health]` in `<root>/ferry.toml` names them;
//! nothing here knows a machine, a path or a service.
//!
//! The worker runs [`Health::pass`] on a timer. A check that fails raises one notice to the
//! operator (through `ferry notify`); when it passes again, one recovery notice. A mount
//! with a `heal` command is healed first, and `ferry health heal` runs the same step for
//! wrapper scripts before a container job, so no wrapper carries its own copy.
//!
//! ```toml
//! [[health.service]]
//! name = "sync"
//! check = "systemctl --user is-active --quiet sync"   # exit 0 = up
//!
//! [[health.job]]
//! name = "hourly-import"
//! marker = "/var/lib/import/last-ok"                   # touched by every good run
//! max_gap_secs = 10800
//!
//! [[health.mount]]
//! name = "data"
//! path = "/mnt/data"
//! heal = "umount -l /mnt/data; mount /mnt/data"        # optional, for a stale mount
//! ```

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime},
};

use anyhow::{Context, Result};
use chrono::Utc;
use ferryman_channel::notices::{self, Level, Notice};
use serde::Deserialize;

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Service {
    pub name: String,
    /// Shell command; exit 0 means up.
    pub check: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Job {
    pub name: String,
    /// A file every good run touches; its modification time is the last run.
    pub marker: PathBuf,
    pub max_gap_secs: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Mount {
    pub name: String,
    pub path: PathBuf,
    /// Shell command that repairs a stale or missing mount. Optional.
    pub heal: String,
}

/// `[health]` in `ferry.toml`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Config {
    #[serde(rename = "service")]
    pub services: Vec<Service>,
    #[serde(rename = "job")]
    pub jobs: Vec<Job>,
    #[serde(rename = "mount")]
    pub mounts: Vec<Mount>,
}

impl Config {
    /// # Errors
    /// `ferry.toml` exists but its `[health]` table is not valid.
    pub fn load(root: &Path) -> Result<Self> {
        #[derive(Deserialize, Default)]
        struct Doc {
            #[serde(default)]
            health: Config,
        }
        let path = root.join("ferry.toml");
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(Self::default());
        };
        let doc: Doc =
            toml::from_str(&text).with_context(|| format!("[health] in {}", path.display()))?;
        Ok(doc.health)
    }

    fn is_empty(&self) -> bool {
        self.services.is_empty() && self.jobs.is_empty() && self.mounts.is_empty()
    }
}

/// Run a command through the platform shell; true when it exits 0.
pub use crate::gpu::shell;

/// A mount is present when its folder lists and has something in it. A stale mount fails
/// the listing (`Transport endpoint is not connected`, `Stale file handle`); an unmounted
/// mount point lists empty.
fn mount_ok(path: &Path) -> bool {
    fs::read_dir(path).is_ok_and(|mut d| d.next().is_some())
}

/// Heal every failing mount that has a `heal` command. Returns what it did.
pub fn heal_mounts(config: &Config, run: &dyn Fn(&str) -> bool) -> Vec<String> {
    let mut done = Vec::new();
    for m in config.mounts.iter().filter(|m| !m.heal.is_empty()) {
        if !mount_ok(&m.path) {
            let ran = run(&m.heal);
            let back = ran && mount_ok(&m.path);
            done.push(format!(
                "{}: heal ran, {}",
                m.name,
                if back { "back" } else { "still down" }
            ));
        }
    }
    done
}

/// Every check, as (name, problem). `None` is healthy. Mounts are healed first.
pub fn check(
    config: &Config,
    run: &dyn Fn(&str) -> bool,
    now: SystemTime,
) -> Vec<(String, Option<String>)> {
    heal_mounts(config, run);
    let mut out = Vec::new();
    for s in &config.services {
        let bad = (!run(&s.check)).then(|| format!("service {} is down", s.name));
        out.push((format!("service {}", s.name), bad));
    }
    for j in &config.jobs {
        let age = fs::metadata(&j.marker)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| now.duration_since(t).ok());
        let bad = match age {
            Some(a) if a.as_secs() <= j.max_gap_secs => None,
            Some(a) => Some(format!(
                "job {} last ran {} min ago (limit {} min)",
                j.name,
                a.as_secs() / 60,
                j.max_gap_secs / 60
            )),
            None => Some(format!("job {} has no record of running", j.name)),
        };
        out.push((format!("job {}", j.name), bad));
    }
    for m in &config.mounts {
        let bad = (!mount_ok(&m.path)).then(|| format!("mount {} is missing or stale", m.name));
        out.push((format!("mount {}", m.name), bad));
    }
    out
}

/// What the worker keeps between passes: which checks were failing.
pub struct Health {
    config: Config,
    dir: PathBuf,
    failing: BTreeMap<String, bool>,
    last: Option<Instant>,
}

impl Health {
    /// None when nothing is configured or this machine has no notices folder.
    #[must_use]
    pub fn for_worker(root: &Path) -> Option<Self> {
        let config = Config::load(root).ok().filter(|c| !c.is_empty())?;
        Some(Self::new(config, notices::dir()?))
    }

    #[must_use]
    pub fn new(config: Config, dir: PathBuf) -> Self {
        Self {
            config,
            dir,
            failing: BTreeMap::new(),
            last: None,
        }
    }

    /// At most once a minute, from the worker's loop.
    pub fn pass(&mut self) {
        if self
            .last
            .is_some_and(|t| t.elapsed() < Duration::from_secs(60))
        {
            return;
        }
        self.last = Some(Instant::now());
        self.evaluate(&crate::gpu::shell, SystemTime::now());
    }

    /// One notice when a check starts failing, one when it recovers. A check already
    /// known to fail says nothing again.
    pub fn evaluate(&mut self, run: &dyn Fn(&str) -> bool, now: SystemTime) {
        for (subject, problem) in check(&self.config, run, now) {
            let was_failing = self.failing.get(&subject).copied().unwrap_or(false);
            // Both are `act`: an `info` notice goes only to the digest, and the operator must
            // see the recovery in chat. The ledger edits the failure message to say it is back.
            let (state, level, text) = match (&problem, was_failing) {
                (Some(p), false) => ("down", Level::Act, p.clone()),
                (None, true) => ("up", Level::Act, format!("{subject} is back")),
                _ => continue,
            };
            self.failing.insert(subject.clone(), problem.is_some());
            let _ = notices::submit(
                &self.dir,
                &Notice {
                    source: "health".into(),
                    subject,
                    state: state.into(),
                    level,
                    text,
                    at: Utc::now(),
                },
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn inbox(dir: &Path) -> Vec<Notice> {
        notices::take_inbox(dir).0
    }

    /// The failure that went unnoticed for nine days: a background service died.
    #[test]
    fn a_stopped_service_raises_one_notice_and_one_recovery() {
        let dir = tempfile::tempdir().unwrap();
        let up = AtomicBool::new(true);
        let run = |cmd: &str| cmd == "probe" && up.load(Ordering::SeqCst);
        let config = Config {
            services: vec![Service {
                name: "sync".into(),
                check: "probe".into(),
            }],
            ..Config::default()
        };
        let mut h = Health::new(config, dir.path().into());
        // What the worker's notices pass does with each notice: it must reach chat, not
        // only the digest, or the operator never hears about it.
        let rules = notices::Rules::default();
        let mut ledger = notices::Ledger::default();
        let mut chat = |n: &Notice| -> notices::Action {
            let action = ledger.decide(n, &rules, Utc::now());
            ledger.sent(n, Some(1), Utc::now());
            action
        };

        h.evaluate(&run, SystemTime::now());
        assert!(inbox(dir.path()).is_empty());

        up.store(false, Ordering::SeqCst);
        h.evaluate(&run, SystemTime::now());
        h.evaluate(&run, SystemTime::now()); // still down: silent
        let got = inbox(dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].state, "down");
        assert!(matches!(chat(&got[0]), notices::Action::Send { .. }));

        up.store(true, Ordering::SeqCst);
        h.evaluate(&run, SystemTime::now());
        h.evaluate(&run, SystemTime::now());
        let got = inbox(dir.path());
        assert_eq!(got.len(), 1);
        assert_eq!(got[0].state, "up");
        assert_eq!(got[0].level, Level::Act);
        // Edits the failure message to say it is back: one message in chat, not two.
        assert!(matches!(chat(&got[0]), notices::Action::Update { .. }));
    }

    #[test]
    fn a_job_past_its_gap_fails() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("ok");
        fs::write(&marker, "").unwrap();
        let config = Config {
            jobs: vec![Job {
                name: "hourly".into(),
                marker,
                max_gap_secs: 3 * 3600,
            }],
            ..Config::default()
        };
        let now = SystemTime::now();
        assert!(check(&config, &|_| true, now)[0].1.is_none());
        let later = now + Duration::from_secs(4 * 3600);
        assert!(check(&config, &|_| true, later)[0].1.is_some());
    }

    /// The stale mount: heal runs before the check, and the check then passes.
    #[test]
    fn a_missing_mount_is_healed_before_it_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("data");
        let config = Config {
            mounts: vec![Mount {
                name: "data".into(),
                path: path.clone(),
                heal: "heal".into(),
            }],
            ..Config::default()
        };
        let run = |cmd: &str| {
            assert_eq!(cmd, "heal");
            fs::create_dir_all(&path).unwrap();
            fs::write(path.join("f"), "").unwrap();
            true
        };
        assert!(check(&config, &run, SystemTime::now())[0].1.is_none());
    }
}
