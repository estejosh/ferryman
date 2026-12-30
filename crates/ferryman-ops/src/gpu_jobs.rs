//! The GPU job queue: plain local code that keeps the card busy on its own.
//!
//! Josh, 20 Dec 2026: "it has to work, the time scheduler, even when fm is down or being
//! lazy", and "for a client downloading fm, they should be able to do the same out of the
//! box". So the work that only needs the card - a render batch, a training run, a voice
//! model, a nightly inference sweep - does not wait for a worker to claim an order, a lead
//! to answer, or any model to decide. A project (or a person, or a script) drops a job here
//! with `ferry gpu queue add`; `ferry gpu serve` runs it through the lane as soon as the lane
//! allows, by itself, with no channel, no network and no model.
//!
//! - Jobs are files under `<gpu dir>/jobs/`: `queued/`, `running/`, `done/`, and each job's
//!   output in `logs/`. Anything that can write a file can queue one.
//! - `serve` is one process per machine (a file lock makes a second one leave at once). It
//!   turns the lane every few seconds, so idle tenant servers stop and dead holders are
//!   taken back even when no worker runs.
//! - Every job waits in the lane like any other asker. The lane's rules decide when: the
//!   person's presence (light work only while they are at the machine, heavy work while
//!   they are away), the full stop, foreground apps, priority with aging.
//! - A job whose `serve` died under it goes back in the queue on the next start, up to
//!   [`MAX_ATTEMPTS`] times.
//! - Watchdogs: the operating system restarts `serve` (a systemd user unit, a launchd agent,
//!   or a Windows task every five minutes plus a logon entry; see [`install`]), and the
//!   all-projects worker checks it each pass ([`ensure`]). Each one alone is enough.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::gpu::{Ask, Gpu, Hold, Wait, now};

/// Runs of one job that may be cut short by its `serve` dying before it is given up.
pub const MAX_ATTEMPTS: u32 = 3;
/// Jobs in the lane (waiting or running) at once. One: the queue picks the next job itself,
/// so it can keep a loaded model busy and only send what may run now.
pub const PARALLEL: usize = 1;
/// A job that uses the model already loaded goes ahead of others up to this many points of
/// priority above it: a model load costs minutes, so jobs on one model are batched.
pub const BATCH_SLACK: i64 = 10;
/// A `serve` that has not written its heartbeat for this long is gone.
pub const STALE_SECS: u64 = 90;
const TURN: Duration = Duration::from_secs(5);

/// One job.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Job {
    pub id: String,
    /// Who it is for, as the lane shows it: a project or a tenant name. A name under
    /// `[gpu.tenants]` starts that server with the grant.
    pub who: String,
    /// The program and its arguments. Run directly, not through a shell.
    pub command: Vec<String>,
    #[serde(default)]
    pub cwd: Option<String>,
    /// Video memory it needs, MB. Over the light budget it runs only while the person is away.
    #[serde(default)]
    pub vram_mb: u64,
    /// Higher goes first in the lane. Orders use 0, 10 and 20.
    #[serde(default)]
    pub priority: i64,
    /// Stopped after this many seconds of running. 0 means no limit.
    #[serde(default)]
    pub max_secs: u64,
    #[serde(default)]
    pub note: String,
    /// What it loads onto the card (a language, image or video model, by any name the
    /// project uses). Jobs on the model loaded last are batched together.
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub queued_at: u64,
    #[serde(default)]
    pub attempts: u32,
}

/// How a job ended, in `done/<id>.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ended {
    pub job: Job,
    pub started: u64,
    pub ended: u64,
    pub waited_secs: u64,
    /// The program's exit code; None when it never ran or was stopped.
    pub exit: Option<i32>,
    /// One line for a person.
    pub outcome: String,
}

/// The queue's folders under the lane's state folder.
#[derive(Debug, Clone)]
pub struct Queue {
    root: PathBuf,
}

impl Queue {
    #[must_use]
    pub fn new(gpu_dir: &Path) -> Self {
        Self {
            root: gpu_dir.join("jobs"),
        }
    }

    fn dir(&self, name: &str) -> PathBuf {
        self.root.join(name)
    }

    fn file(&self, state: &str, id: &str) -> PathBuf {
        self.dir(state).join(format!("{id}.json"))
    }

    /// The job's output (stdout and stderr together).
    #[must_use]
    pub fn log(&self, id: &str) -> PathBuf {
        self.dir("logs").join(format!("{id}.log"))
    }

    fn ensure_dirs(&self) -> Result<()> {
        for name in ["queued", "running", "done", "logs"] {
            fs::create_dir_all(self.dir(name))?;
        }
        Ok(())
    }

    /// Queue a job. Fills in its id (when empty) and queue time. Returns the id.
    ///
    /// # Errors
    /// The job has no command or a bad id, or the folder is unwritable.
    pub fn add(&self, mut job: Job) -> Result<String> {
        if job.command.is_empty() || job.command[0].trim().is_empty() {
            bail!("a gpu job needs a command");
        }
        if job.who.trim().is_empty() {
            bail!("a gpu job needs a name for who it is for");
        }
        if job.id.is_empty() {
            static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            job.id = format!(
                "{}-{}-{}",
                safe(&job.who),
                now_millis(),
                N.fetch_add(1, Ordering::Relaxed)
            );
        }
        if !job
            .id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            bail!(
                "gpu job id '{}' must be letters, digits, '-' or '_'",
                job.id
            );
        }
        self.ensure_dirs()?;
        if ["queued", "running"]
            .iter()
            .any(|state| self.file(state, &job.id).exists())
        {
            bail!("gpu job '{}' is already queued or running", job.id);
        }
        if job.queued_at == 0 {
            job.queued_at = now();
        }
        write_json(&self.file("queued", &job.id), &job)?;
        Ok(job.id)
    }

    fn read_dir<T: for<'de> Deserialize<'de>>(&self, state: &str) -> Vec<T> {
        let Ok(entries) = fs::read_dir(self.dir(state)) else {
            return Vec::new();
        };
        entries
            .filter_map(Result::ok)
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| serde_json::from_str(&fs::read_to_string(e.path()).ok()?).ok())
            .collect()
    }

    /// Waiting jobs, the next one first: higher priority, then queued earlier.
    #[must_use]
    pub fn queued(&self) -> Vec<Job> {
        let mut jobs: Vec<Job> = self.read_dir("queued");
        jobs.sort_by(|a, b| {
            b.priority
                .cmp(&a.priority)
                .then(a.queued_at.cmp(&b.queued_at))
                .then(a.id.cmp(&b.id))
        });
        jobs
    }

    #[must_use]
    pub fn running(&self) -> Vec<Job> {
        self.read_dir("running")
    }

    /// Ended jobs, newest first.
    #[must_use]
    pub fn done(&self) -> Vec<Ended> {
        let mut ended: Vec<Ended> = self.read_dir("done");
        ended.sort_by_key(|e| std::cmp::Reverse(e.ended));
        ended
    }

    /// Take a waiting job out of the queue. False when it was not waiting.
    ///
    /// # Errors
    /// The file could not be removed.
    pub fn cancel(&self, id: &str) -> Result<bool> {
        let path = self.file("queued", id);
        if !path.exists() {
            return Ok(false);
        }
        fs::remove_file(path)?;
        Ok(true)
    }

    /// Jobs left in `running/` by a `serve` that is gone go back in the queue, or are given
    /// up after [`MAX_ATTEMPTS`]. Only call this holding the serve lock.
    fn recover(&self) -> Vec<String> {
        let mut said = Vec::new();
        for mut job in self.running() {
            let _ = fs::remove_file(self.file("running", &job.id));
            job.attempts += 1;
            if job.attempts >= MAX_ATTEMPTS {
                let ended = Ended {
                    outcome: format!(
                        "given up: cut short {} times by the queue stopping under it",
                        job.attempts
                    ),
                    job,
                    started: 0,
                    ended: now(),
                    waited_secs: 0,
                    exit: None,
                };
                said.push(format!("{}: {}", ended.job.id, ended.outcome));
                let _ = write_json(&self.file("done", &ended.job.id), &ended);
            } else {
                said.push(format!(
                    "{}: back in the queue (attempt {})",
                    job.id,
                    job.attempts + 1
                ));
                let _ = write_json(&self.file("queued", &job.id), &job);
            }
        }
        said
    }

    /// Move the next job to `running/`: the first in line that may run now (its memory fits
    /// under `cap`, the light budget while someone is at the machine), preferring one on
    /// `loaded`, the model last used, within [`BATCH_SLACK`]. None when nothing may run.
    fn take_next(&self, cap: Option<u64>, loaded: Option<&str>) -> Option<Job> {
        let fits: Vec<Job> = self
            .queued()
            .into_iter()
            .filter(|job| cap.is_none_or(|max| job.vram_mb <= max))
            .collect();
        let first = fits.first()?;
        let job = loaded
            .filter(|model| !model.is_empty())
            .and_then(|model| {
                fits.iter()
                    .find(|job| job.model == model && job.priority >= first.priority - BATCH_SLACK)
            })
            .unwrap_or(first)
            .clone();
        let from = self.file("queued", &job.id);
        let to = self.file("running", &job.id);
        fs::rename(&from, &to).ok()?;
        Some(job)
    }
}

/// What `serve` last said about itself, in `<gpu dir>/serve.json`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Beat {
    pub pid: u32,
    pub started: u64,
    pub at: u64,
    pub queued: usize,
    pub running: usize,
}

/// The last heartbeat, if any.
#[must_use]
pub fn beat(gpu_dir: &Path) -> Option<Beat> {
    serde_json::from_str(&fs::read_to_string(gpu_dir.join("serve.json")).ok()?).ok()
}

/// Whether a `serve` holds this machine's queue: its lock is taken.
#[must_use]
pub fn serving(gpu_dir: &Path) -> bool {
    let Ok(file) = open_lock(gpu_dir) else {
        return false;
    };
    match file.try_lock_exclusive() {
        Ok(()) => {
            let _ = File::unlock(&file);
            false
        }
        Err(_) => true,
    }
}

fn open_lock(gpu_dir: &Path) -> Result<File> {
    fs::create_dir_all(gpu_dir)?;
    Ok(OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(gpu_dir.join("serve.lock"))?)
}

/// Run the queue until `stop` is set (never, from the command line). Returns at once, with
/// a note, when another `serve` already holds this machine's queue.
///
/// # Errors
/// The state folder is unwritable.
pub fn serve(gpu: &Gpu, stop: &AtomicBool, say: &dyn Fn(&str)) -> Result<()> {
    let lock = open_lock(gpu.dir())?;
    if lock.try_lock_exclusive().is_err() {
        say("gpu queue: another `ferry gpu serve` already runs this machine's queue");
        return Ok(());
    }
    let queue = Queue::new(gpu.dir());
    queue.ensure_dirs()?;
    for line in queue.recover() {
        say(&format!("gpu queue: {line}"));
    }
    let started = now();
    let busy = Arc::new(AtomicUsize::new(0));
    let mut loaded: Option<String> = None;
    say(&format!(
        "gpu queue: serving from pid {}",
        std::process::id()
    ));
    while !stop.load(Ordering::Relaxed) {
        match gpu.step() {
            Ok(problems) => {
                for problem in problems {
                    say(&format!("gpu lane: {problem}"));
                }
            }
            Err(error) => say(&format!("gpu lane: {error:#}")),
        }
        // While someone is at the machine only light jobs go to the lane; a heavy one waits
        // here, not in the line, so it never holds up light work that could run.
        let cap = gpu
            .light()
            .ok()
            .and_then(|light| light.cap(&gpu.config))
            .map(|cap| if cap.paused { 0 } else { cap.max });
        while busy.load(Ordering::Relaxed) < PARALLEL {
            let Some(job) = queue.take_next(cap, loaded.as_deref()) else {
                break;
            };
            if !job.model.is_empty() {
                loaded = Some(job.model.clone());
            }
            say(&format!(
                "gpu queue: {} waits for the card ({})",
                job.id, job.who
            ));
            busy.fetch_add(1, Ordering::Relaxed);
            let (gpu, queue, busy) = (gpu.clone(), queue.clone(), busy.clone());
            std::thread::spawn(move || {
                let ended = run_one(&gpu, &queue, &job);
                let _ = write_json(&queue.file("done", &job.id), &ended);
                let _ = fs::remove_file(queue.file("running", &job.id));
                busy.fetch_sub(1, Ordering::Relaxed);
            });
        }
        let _ = write_json(
            &gpu.dir().join("serve.json"),
            &Beat {
                pid: std::process::id(),
                started,
                at: now(),
                queued: queue.queued().len(),
                running: busy.load(Ordering::Relaxed),
            },
        );
        std::thread::sleep(TURN);
    }
    let _ = File::unlock(&lock);
    Ok(())
}

/// Wait for the card, run the job holding it, give it back. Never panics on the job's
/// account: whatever happens is in the outcome.
fn run_one(gpu: &Gpu, queue: &Queue, job: &Job) -> Ended {
    let queued = Instant::now();
    let ended = |started: u64, waited_secs: u64, exit: Option<i32>, outcome: String| Ended {
        job: job.clone(),
        started,
        ended: now(),
        waited_secs,
        exit,
        outcome,
    };
    // A job taken out of running/ (cancelled while waiting) leaves the line.
    let cancel = Arc::new(AtomicBool::new(false));
    let watching = {
        let (cancel, path) = (cancel.clone(), queue.file("running", &job.id));
        std::thread::spawn(move || {
            while !cancel.load(Ordering::Relaxed) {
                if !path.exists() {
                    cancel.store(true, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_secs(2));
            }
        })
    };
    let ask = Ask {
        id: Gpu::new_id(&safe(&job.who)),
        who: job.who.clone(),
        vram_mb: job.vram_mb,
        priority: job.priority,
        pid: Some(std::process::id()),
    };
    let wait = Wait {
        cancel: Some(cancel.clone()),
        ..Wait::default()
    };
    let granted = gpu.acquire(&ask, &wait);
    cancel.store(true, Ordering::Relaxed);
    let _ = watching.join();
    let id = match granted {
        Ok(id) => id,
        Err(error) => {
            return ended(
                0,
                queued.elapsed().as_secs(),
                None,
                format!("never got the card: {error:#}"),
            );
        }
    };
    let waited = queued.elapsed().as_secs();
    let hold = Hold::new(gpu, id);
    let started = now();
    let outcome = run_command(queue, job, hold.id());
    drop(hold);
    match outcome {
        Ok((code, why)) => ended(started, waited, code, why),
        Err(error) => ended(started, waited, None, format!("could not run: {error:#}")),
    }
}

fn run_command(queue: &Queue, job: &Job, grant: &str) -> Result<(Option<i32>, String)> {
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(queue.log(&job.id))
        .context("open the job's log")?;
    let (program, args) = job.command.split_first().context("no command")?;
    // Any agent can queue a job, and the queue runs it outside that agent's own wall.
    let home = job.cwd.as_deref().map(std::path::Path::new);
    let (program, args) = crate::confine::confine(program, args, home.as_slice())?;
    let mut command = ferryman_channel::proc::command(&program);
    command
        .args(&args)
        .env("FERRYMAN_GPU_GRANT", grant)
        .env("FERRYMAN_GPU_VRAM_MB", job.vram_mb.to_string())
        .env("FERRYMAN_GPU_JOB", &job.id)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    if let Some(cwd) = &job.cwd {
        command.current_dir(cwd);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("start '{program}'"))?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let code = status.code();
            let why = if status.success() {
                "finished".to_string()
            } else {
                format!(
                    "exited with {}",
                    code.map_or("a signal".into(), |c| c.to_string())
                )
            };
            return Ok((code, why));
        }
        if job.max_secs > 0 && start.elapsed().as_secs() >= job.max_secs {
            let _ = child.kill();
            let _ = child.wait();
            return Ok((
                None,
                format!("stopped after its limit of {} s", job.max_secs),
            ));
        }
        std::thread::sleep(Duration::from_secs(1));
    }
}

/// Start `serve` in the background when none is running here. True when one was started.
///
/// # Errors
/// The program could not be started.
pub fn ensure(gpu_dir: &Path) -> Result<bool> {
    if serving(gpu_dir) {
        return Ok(false);
    }
    let exe = std::env::current_exe().context("find this program")?;
    // On Windows a child inherits every inheritable handle of its parent, whatever its own
    // stdio is set to, and this crate cannot call SetHandleInformation (no unsafe). So a
    // long-lived `serve` spawned straight from here would keep the caller's output pipe open,
    // and whoever captures this command's output (a script, a test, the worker) would wait
    // until `serve` exits. wscript starts it through the shell instead, which inherits no
    // handles, and exits at once. No window either way.
    #[cfg(windows)]
    let mut command = {
        use std::os::windows::process::CommandExt as _;
        fs::create_dir_all(gpu_dir)?;
        let vbs = gpu_dir.join("start-serve.vbs");
        let body = windows_start_vbs(&exe);
        if fs::read_to_string(&vbs).ok().as_deref() != Some(body.as_str()) {
            fs::write(&vbs, body)?;
        }
        let mut command = ferryman_channel::proc::command("wscript.exe");
        command
            .args(["//B", "//Nologo"])
            .arg(&vbs)
            .creation_flags(ferryman_channel::proc::CREATE_NO_WINDOW);
        command
    };
    #[cfg(not(windows))]
    let mut command = {
        let mut command = ferryman_channel::proc::command(&exe);
        command.args(["gpu", "serve"]);
        command
    };
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        command.process_group(0);
    }
    command.spawn().context("start `ferry gpu serve`")?;
    Ok(true)
}

/// What [`install`] does on this platform, for `--dry-run` and the report.
#[derive(Debug, Clone, Default)]
pub struct Installed {
    /// Files written.
    pub wrote: Vec<PathBuf>,
    /// Commands run, and whether each worked.
    pub ran: Vec<(String, bool)>,
}

/// Make the operating system keep `serve` running for this user, with no window and no
/// administrator rights: a systemd user unit (Linux), a launchd agent (macOS), or a task
/// every five minutes plus a logon entry that each run `ferry gpu serve --ensure` hidden
/// (Windows). Safe to run again.
///
/// # Errors
/// A file could not be written.
pub fn install(gpu_dir: &Path, exe: &Path) -> Result<Installed> {
    let mut done = Installed::default();
    let run = |done: &mut Installed, program: &str, args: &[&str]| {
        let ok = ferryman_channel::proc::command(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        done.ran.push((format!("{program} {}", args.join(" ")), ok));
    };
    if cfg!(windows) {
        let vbs = gpu_dir.join("serve.vbs");
        fs::create_dir_all(gpu_dir)?;
        fs::write(&vbs, windows_vbs(exe))?;
        done.wrote.push(vbs.clone());
        if let Some(startup) = std::env::var_os("APPDATA").map(|a| {
            PathBuf::from(a)
                .join(r"Microsoft\Windows\Start Menu\Programs\Startup\ferryman-gpu-queue.vbs")
        }) && fs::write(&startup, windows_vbs(exe)).is_ok()
        {
            done.wrote.push(startup);
        }
        let task = format!("wscript.exe //B //Nologo \"{}\"", vbs.display());
        run(
            &mut done,
            "schtasks",
            &[
                "/Create",
                "/F",
                "/SC",
                "MINUTE",
                "/MO",
                "5",
                "/TN",
                "Ferryman GPU queue",
                "/TR",
                &task,
            ],
        );
        let _ = ensure(gpu_dir);
    } else if cfg!(target_os = "macos") {
        let home = std::env::var_os("HOME").context("no HOME")?;
        let plist = PathBuf::from(home).join("Library/LaunchAgents/im.ferryman.gpu-queue.plist");
        fs::create_dir_all(plist.parent().unwrap_or(gpu_dir))?;
        fs::write(&plist, launchd_plist(exe))?;
        done.wrote.push(plist.clone());
        let path = plist.display().to_string();
        run(&mut done, "launchctl", &["unload", &path]);
        run(&mut done, "launchctl", &["load", "-w", &path]);
    } else {
        let base = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
            .context("no HOME")?;
        let unit = base.join("systemd/user/ferryman-gpu-queue.service");
        fs::create_dir_all(unit.parent().unwrap_or(gpu_dir))?;
        fs::write(&unit, systemd_unit(exe))?;
        done.wrote.push(unit);
        run(&mut done, "systemctl", &["--user", "daemon-reload"]);
        run(
            &mut done,
            "systemctl",
            &["--user", "enable", "--now", "ferryman-gpu-queue.service"],
        );
        if !done.ran.last().is_some_and(|(_, ok)| *ok) {
            // No user systemd (a container, WSL without it): start it the plain way.
            let _ = ensure(gpu_dir);
        }
    }
    Ok(done)
}

#[must_use]
pub fn windows_vbs(exe: &Path) -> String {
    let exe = exe.display().to_string().replace('"', "");
    format!(
        "' Ferryman GPU queue watchdog: starts `ferry gpu serve` when it is not running. No window.\r\n\
         CreateObject(\"WScript.Shell\").Run \"\"\"{exe}\"\" gpu serve --ensure\", 0, False\r\n"
    )
}

/// The script [`ensure`] runs on Windows: start `serve` hidden, through the shell, and return.
#[must_use]
pub fn windows_start_vbs(exe: &Path) -> String {
    let exe = exe.display().to_string().replace('"', "");
    format!(
        "' Ferryman: start `ferry gpu serve` with no window and none of the caller's handles.\r\n\
         CreateObject(\"WScript.Shell\").Run \"\"\"{exe}\"\" gpu serve\", 0, False\r\n"
    )
}

#[must_use]
pub fn systemd_unit(exe: &Path) -> String {
    format!(
        "[Unit]\nDescription=Ferryman GPU queue (runs queued GPU jobs through the gpu lane)\n\n\
         [Service]\nExecStart=\"{}\" gpu serve\nRestart=always\nRestartSec=10\n\n\
         [Install]\nWantedBy=default.target\n",
        exe.display()
    )
}

#[must_use]
pub fn launchd_plist(exe: &Path) -> String {
    let exe = exe
        .display()
        .to_string()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>im.ferryman.gpu-queue</string>\n\
         <key>ProgramArguments</key><array><string>{exe}</string><string>gpu</string><string>serve</string></array>\n\
         <key>RunAtLoad</key><true/>\n<key>KeepAlive</key><true/>\n\
         </dict></plist>\n"
    )
}

fn safe(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '-'
            }
        })
        .collect();
    if cleaned.is_empty() {
        "job".into()
    } else {
        cleaned
    }
}

fn now_millis() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

fn write_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_vec_pretty(value)?)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::GpuConfig;

    fn job(who: &str, command: &[&str]) -> Job {
        Job {
            id: String::new(),
            who: who.into(),
            command: command.iter().map(|s| (*s).to_string()).collect(),
            cwd: None,
            vram_mb: 0,
            priority: 0,
            max_secs: 0,
            note: String::new(),
            model: String::new(),
            queued_at: 0,
            attempts: 0,
        }
    }

    fn lane(dir: &Path) -> Gpu {
        fs::write(dir.join("ferry.toml"), "[gpu]\nlease_secs = 60\n").unwrap();
        Gpu::new(dir.join("state"), GpuConfig::load(dir).unwrap())
    }

    #[test]
    fn jobs_queue_in_priority_order_and_can_be_cancelled() {
        let dir = tempfile::tempdir().unwrap();
        let queue = Queue::new(dir.path());
        let low = queue
            .add(Job {
                priority: 0,
                ..job("natv", &["a"])
            })
            .unwrap();
        let high = queue
            .add(Job {
                priority: 20,
                ..job("art", &["b"])
            })
            .unwrap();
        let ids: Vec<String> = queue.queued().into_iter().map(|j| j.id).collect();
        assert_eq!(ids, [high.clone(), low.clone()]);
        assert!(queue.cancel(&low).unwrap());
        assert!(!queue.cancel(&low).unwrap());
        assert!(
            queue
                .add(Job {
                    id: high.clone(),
                    ..job("art", &["b"])
                })
                .is_err()
        );
        assert!(queue.add(job("art", &[])).is_err());
    }

    #[test]
    fn the_loaded_model_is_kept_busy_and_heavy_jobs_wait_while_someone_is_present() {
        let dir = tempfile::tempdir().unwrap();
        let queue = Queue::new(dir.path());
        let on = |model: &str, priority: i64, vram_mb: u64| Job {
            model: model.into(),
            priority,
            vram_mb,
            ..job("p", &["x"])
        };
        let image = queue.add(on("qwen-image", 10, 20_000)).unwrap();
        let llm = queue.add(on("qwen4", 5, 20_000)).unwrap();
        let video = queue.add(on("wan", 30, 20_000)).unwrap();
        let small = queue.add(on("tts", 0, 4_000)).unwrap();
        // Present, 8 GB light budget: only the small one may go.
        assert_eq!(
            queue.take_next(Some(8_192), Some("qwen4")).unwrap().id,
            small
        );
        // Away: qwen4 is loaded, so its job goes before the image job just above it, but
        // not before the video job far above it.
        assert_eq!(queue.take_next(None, Some("qwen4")).unwrap().id, video);
        assert_eq!(queue.take_next(None, Some("qwen4")).unwrap().id, llm);
        assert_eq!(queue.take_next(None, Some("wan")).unwrap().id, image);
        assert!(queue.take_next(None, None).is_none());
    }

    #[test]
    fn a_job_left_running_by_a_dead_serve_is_retried_then_given_up() {
        let dir = tempfile::tempdir().unwrap();
        let queue = Queue::new(dir.path());
        let id = queue.add(job("natv", &["x"])).unwrap();
        for attempt in 1..MAX_ATTEMPTS {
            assert_eq!(queue.take_next(None, None).unwrap().id, id);
            queue.recover();
            assert_eq!(queue.queued()[0].attempts, attempt);
        }
        queue.take_next(None, None).unwrap();
        queue.recover();
        assert!(queue.queued().is_empty());
        assert!(queue.done()[0].outcome.starts_with("given up"));
    }

    #[test]
    fn serve_runs_a_queued_job_through_the_lane_by_itself() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = lane(dir.path());
        let queue = Queue::new(gpu.dir());
        let (program, flag, script) = if cfg!(windows) {
            ("cmd", "/C", "echo ran %FERRYMAN_GPU_JOB%")
        } else {
            ("sh", "-c", "echo ran $FERRYMAN_GPU_JOB")
        };
        let id = queue.add(job("natv", &[program, flag, script])).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let server = {
            let (gpu, stop) = (gpu.clone(), stop.clone());
            std::thread::spawn(move || serve(&gpu, &stop, &|_| {}).unwrap())
        };
        let start = Instant::now();
        while queue.done().is_empty() && start.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(200));
        }
        // A second serve finds the queue taken and leaves.
        let said = std::sync::Mutex::new(Vec::new());
        serve(&gpu, &AtomicBool::new(false), &|line| {
            said.lock().unwrap().push(line.to_string())
        })
        .unwrap();
        assert!(said.lock().unwrap()[0].contains("already runs"));
        assert!(serving(gpu.dir()));
        stop.store(true, Ordering::Relaxed);
        server.join().unwrap();
        let done = queue.done();
        assert_eq!(done[0].job.id, id);
        assert_eq!(done[0].exit, Some(0), "{:?}", done[0]);
        let log = fs::read_to_string(queue.log(&id)).unwrap();
        assert!(log.contains(&format!("ran {id}")), "{log}");
        // The grant was given back and is in the history.
        let used = crate::gpu::history(gpu.dir(), 0);
        assert_eq!(used.len(), 1);
        assert_eq!(used[0].who, "natv");
        assert!(gpu.snapshot(now()).unwrap().0.is_empty());
        assert!(beat(gpu.dir()).is_some());
    }

    #[test]
    fn the_watchdog_files_start_serve_hidden_and_keep_it_running() {
        let exe = Path::new("/opt/ferry/ferry");
        assert!(windows_vbs(exe).contains("gpu serve --ensure\", 0, False"));
        let start = windows_start_vbs(exe);
        assert!(start.contains("gpu serve\", 0, False"), "{start}");
        assert!(!start.contains("--ensure"), "{start}");
        assert!(systemd_unit(exe).contains("Restart=always"));
        assert!(launchd_plist(exe).contains("<key>KeepAlive</key><true/>"));
    }
}
