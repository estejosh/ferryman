//! `ferry channel gate <id>`: the project's quality gate, run on a code hand-in that never
//! had one (handed in before workers ran the gate), the way the worker runs it
//! (`evidence::project_gate`, `run_check`, `fails_at`), in a scratch work copy that is
//! removed afterwards. Charon calls it, one hand-in at a time, before its fault review.
//!
//! The change comes from the commits the worker's evidence names, when this checkout has
//! them, or else from the order's signed hand-in patch applied onto its base. Nothing is
//! written to the channel: the answer is printed as JSON for the caller.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

use ferryman_channel::evidence::{self, CheckRun, Evidence};
use ferryman_channel::{ProjectRoute, SignatureCheck, handin, worktree};
use serde::Serialize;

/// A lock older than this is from a run that died: taken over.
const STALE_LOCK: Duration = Duration::from_secs(3 * 3600);

#[derive(Debug, Default, Serialize)]
pub struct GateRun {
    /// Whether the project's gate ran to an answer. When false, `why` says why not.
    pub ran: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Where the change came from: `commits` or `patch`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    pub checks: Vec<CheckRun>,
    pub files: Vec<String>,
    /// `git diff` from the base to the change, at most `diff_cap` + 1 characters, so a
    /// caller can tell a diff over its cap from one at it.
    pub diff: String,
}

impl GateRun {
    fn not_run(why: impl Into<String>) -> Self {
        Self {
            why: Some(why.into()),
            ..Self::default()
        }
    }
}

fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Held while a gate runs, so only one runs at a time under one scratch folder.
struct Lock(PathBuf);

impl Lock {
    fn take(scratch: &Path) -> Option<Self> {
        let path = scratch.join("gate.lock");
        let stale = fs::metadata(&path)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|at| SystemTime::now().duration_since(at).ok())
            .is_some_and(|age| age > STALE_LOCK);
        if stale {
            let _ = fs::remove_file(&path);
        }
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .ok()
            .map(|_| Self(path))
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// The scratch work copy: removed, with its build output, however the run ends.
struct Tree<'a> {
    repo: &'a Path,
    path: PathBuf,
}

impl Drop for Tree<'_> {
    fn drop(&mut self) {
        let path = self.path.to_string_lossy().to_string();
        let _ = git(self.repo, &["worktree", "remove", "--force", &path]);
        let _ = fs::remove_dir_all(&self.path);
        let _ = git(self.repo, &["worktree", "prune"]);
    }
}

fn newest_evidence(route: &ProjectRoute, id: &str) -> Option<Evidence> {
    let task = ferryman_channel::read_task(route, id).ok()?;
    let result = task.results.iter().max_by_key(|r| r.revision)?;
    serde_json::from_value(result.payload.get("evidence")?.clone()).ok()
}

/// Run the gate for order `id` in a work copy under `scratch`, each check for at most
/// `limit`, and return what it found.
#[must_use]
pub fn run(
    route: &ProjectRoute,
    id: &str,
    scratch: &Path,
    limit: Duration,
    diff_cap: usize,
) -> GateRun {
    let repo = route.workspace.as_path();
    if !worktree::is_git_repo(repo) {
        return GateRun::not_run(format!("{} is not a git checkout", repo.display()));
    }
    if fs::create_dir_all(scratch).is_err() {
        return GateRun::not_run(format!("cannot make {}", scratch.display()));
    }
    let Some(_lock) = Lock::take(scratch) else {
        return GateRun::not_run("another gate run is in progress");
    };
    let tree = Tree {
        repo,
        path: scratch.join(format!("gate-{}", std::process::id())),
    };
    let _ = fs::remove_dir_all(&tree.path);
    let tree_arg = tree.path.to_string_lossy().to_string();

    // The change: the worker's own commits when they are here, else its signed patch.
    let commits = newest_evidence(route, id).and_then(|ev| {
        let before = worktree::commit_of(repo, ev.head_before.as_deref()?)?;
        let after = worktree::commit_of(repo, ev.head_after.as_deref()?)?;
        (before != after).then_some((before, after))
    });
    let (base, source) = if let Some((before, after)) = commits {
        if git(
            repo,
            &["worktree", "add", "--detach", "-q", &tree_arg, &after],
        )
        .is_none()
        {
            return GateRun::not_run("could not make a work copy at the hand-in's commit");
        }
        (before, "commits")
    } else {
        let folder = match handin::find(route, id) {
            Ok(Some(folder)) => folder,
            Ok(None) => {
                return GateRun::not_run(
                    "the hand-in's commits are not on this machine and there is no hand-in patch",
                );
            }
            Err(error) => return GateRun::not_run(format!("{error:#}")),
        };
        let (manifest, check, patch) = match handin::read(route, &folder) {
            Ok(read) => read,
            Err(error) => return GateRun::not_run(format!("{error:#}")),
        };
        if check != SignatureCheck::Valid {
            return GateRun::not_run("the hand-in's signature does not check out");
        }
        if worktree::commit_of(repo, &manifest.base).is_none() {
            let _ = git(repo, &["fetch", "--quiet"]);
        }
        let Some(base) = worktree::commit_of(repo, &manifest.base) else {
            return GateRun::not_run("the hand-in's base commit is not here");
        };
        if git(
            repo,
            &["worktree", "add", "--detach", "-q", &tree_arg, &base],
        )
        .is_none()
        {
            return GateRun::not_run("could not make a work copy at the hand-in's base");
        }
        let patch_file = scratch.join(format!("gate-{}.patch", std::process::id()));
        let applied = fs::write(&patch_file, &patch).is_ok()
            && git(
                &tree.path,
                &[
                    "-c",
                    "user.name=charon-gate",
                    "-c",
                    "user.email=charon-gate@ferryman.invalid",
                    "-c",
                    "commit.gpgsign=false",
                    "am",
                    "--quiet",
                    &patch_file.to_string_lossy(),
                ],
            )
            .is_some();
        let _ = fs::remove_file(&patch_file);
        if !applied {
            return GateRun::not_run("the hand-in patch does not apply onto its base");
        }
        (base, "patch")
    };

    let mut found = GateRun {
        base: Some(base.clone()),
        source: Some(source.to_string()),
        ..GateRun::default()
    };
    let range = format!("{base}..HEAD");
    let diff = git(&tree.path, &["diff", "--no-color", &range]).unwrap_or_default();
    found.diff = diff.chars().take(diff_cap + 1).collect();
    found.files = git(&tree.path, &["diff", "--name-only", &range])
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect();

    // As the worker does it: a project's own gate file is strict; the default gate blames
    // the change only for what it broke; stop at the first real failure.
    let strict = evidence::has_gate_file(&tree.path, &base);
    let gate = match evidence::project_gate(&tree.path, &base) {
        Ok(gate) if gate.is_empty() => {
            found.why = Some("the project has no gate to run".into());
            return found;
        }
        Ok(gate) => gate,
        Err(error) => {
            found.why = Some(format!("the project's gate file is broken: {error}"));
            return found;
        }
    };
    for argv in gate {
        let mut check = evidence::run_check(&tree.path, &argv, limit);
        check.gate = true;
        let mut failed = check.exit_code != Some(0);
        if failed && !strict && check.exit_code.is_some() {
            check.already_failing = evidence::fails_at(&tree.path, &base, &argv, limit);
            failed = !check.already_failing;
        }
        found.checks.push(check);
        if failed {
            break;
        }
    }
    found.ran = true;
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_gate_at_a_time_and_a_dead_runs_lock_is_taken_over() {
        let dir = tempfile::tempdir().unwrap();
        let first = Lock::take(dir.path()).unwrap();
        assert!(Lock::take(dir.path()).is_none(), "a second run waits");
        drop(first);
        assert!(Lock::take(dir.path()).is_some(), "released on drop");
        let old = SystemTime::now() - STALE_LOCK - Duration::from_secs(60);
        let path = dir.path().join("gate.lock");
        fs::write(&path, "").unwrap();
        fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(old)
            .unwrap();
        assert!(
            Lock::take(dir.path()).is_some(),
            "a dead run's lock is taken over"
        );
    }

    #[test]
    fn a_workspace_that_is_not_a_checkout_runs_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let route = ProjectRoute {
            project_id: "p".into(),
            workspace: dir.path().join("none"),
            attachment: dir.path().join("a"),
            communications: dir.path().join("c"),
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        let got = run(
            &route,
            "o-1",
            &dir.path().join("s"),
            Duration::from_secs(5),
            100,
        );
        assert!(!got.ran && got.why.unwrap().contains("not a git checkout"));
    }
}
