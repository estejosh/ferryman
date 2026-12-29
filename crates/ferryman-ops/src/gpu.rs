//! The `gpu` lane of the machine scheduler (ADR 0033): who may use the card, in one line.
//!
//! [`crate::sched::Lane`] is the engine; this is the card-shaped part around it:
//!
//! - the `[gpu]` config from `<root>/ferry.toml` (width, memory budget, tenants);
//! - the lane's state, kept on disk under a file lock so that the worker, `ferry gpu run`,
//!   `ferry gpu acquire` and `ferry gpu status` in different processes see one line;
//! - the executor for tenant servers (start when a grant needs one, stop when idle);
//! - a lease that the holder renews ([`Hold`]);
//! - what is holding video memory without a grant.
//!
//! No daemon: whoever touches the lane drives it ([`Gpu::step`]). The worker steps it once
//! per pass, so idle tenants are stopped even when nobody is asking.
//!
//! Nothing here is specific to a machine, a vendor tool or a project. Tenants, their
//! start and stop commands and the memory budget all come from config. See
//! `docs/GPU_SCHEDULER.md`.

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::governor;
use crate::sched::{Cap, Lane, Limits, Request, Row, TenantAction};

/// A managed server. Started with the first grant that names it, stopped when idle.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct Tenant {
    /// Shell command that launches the server and returns. Safe to run when it is up.
    pub start: String,
    /// Shell command that stops it. Empty means Ferryman cannot stop it and says so.
    pub stop: String,
    /// Part of the server's process name, so its memory is not reported as unmanaged.
    pub process: String,
}

/// `[gpu]` in `<root>/ferry.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GpuConfig {
    /// Grants at once. 1 on a single card.
    pub width: usize,
    /// Megabytes of video memory Ferryman may hand out at once. 0 means no budget.
    pub vram_mb: u64,
    pub lease_secs: u64,
    pub idle_secs: u64,
    /// Seconds waited per point of priority gained.
    pub age_secs: u64,
    /// Process names (a part is enough) that are never reported: the desktop, games.
    pub keep: Vec<String>,
    pub tenants: BTreeMap<String, Tenant>,
    /// Input within this many seconds means someone is at the machine ("active"). Longer
    /// without input is "away", when heavy work gets the whole card. See [`Light`].
    pub active_secs: u64,
    /// Video memory light work may use while someone is active, to begin with.
    pub light_start_mb: u64,
    /// How much the light budget rises each day, and drops on a complaint.
    pub light_step_mb: u64,
    /// Process names (a part is enough) that are a foreground GPU app, such as a game. While
    /// one runs, no light work is admitted.
    pub foreground: Vec<String>,
    /// Engines (by their name in `agent.toml`) that run on this card, such as a local model
    /// server. The worker routes to one like any other engine, beside the cloud ones, but
    /// only when the lane grants it the card at once; otherwise the order goes to the next
    /// engine. See [`GpuEngine`].
    pub engines: BTreeMap<String, GpuEngine>,
    /// What says someone is at the machine. `input` (the default): keyboard and mouse
    /// alone, when they can be read. `full`: also a full-screen window, a call, snifrig.
    pub presence: String,
}

/// `[gpu.engines.<name>]`: what an engine needs from the card while it runs an order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default)]
pub struct GpuEngine {
    /// Video memory it needs, MB. Over the light budget, it gets the card only while the
    /// person is away; under it, also while they are at the machine.
    pub vram_mb: u64,
    /// Its place in the lane. Lower than every booked job (the default, -10, is below the
    /// lowest order priority), so it only fills time the card has nothing else to do.
    pub priority: Option<i64>,
    /// The `[gpu.tenants]` server it needs (started with the grant, stopped when idle or in
    /// the way of the next job). Empty means the engine's own name.
    pub tenant: String,
    /// Only while nobody is at the machine, whatever the light budget allows. For a model
    /// big enough to crowd out the person's own apps (Josh, 1 Dec: big jobs never while he
    /// is using the PC).
    pub away_only: bool,
}

impl GpuEngine {
    /// Whether it may ask for the card now, given whether the person is away.
    #[must_use]
    pub fn may_ask(&self, away: bool) -> bool {
        away || !self.away_only
    }
}

impl GpuEngine {
    /// The default lane priority of a GPU engine: under every booked job.
    pub const PRIORITY: i64 = -10;

    #[must_use]
    pub fn priority(&self) -> i64 {
        self.priority.unwrap_or(Self::PRIORITY)
    }
}

impl Default for GpuConfig {
    fn default() -> Self {
        let limits = Limits::default();
        Self {
            width: limits.width,
            vram_mb: limits.budget,
            lease_secs: limits.lease_secs,
            idle_secs: limits.idle_secs,
            age_secs: limits.age_secs,
            keep: Vec::new(),
            tenants: BTreeMap::new(),
            active_secs: 20 * 60,
            light_start_mb: 8 * 1024,
            light_step_mb: 2 * 1024,
            foreground: Vec::new(),
            engines: BTreeMap::new(),
            presence: "input".into(),
        }
    }
}

impl GpuConfig {
    /// `[gpu]` from `<root>/ferry.toml`; the defaults when there is none.
    ///
    /// # Errors
    /// The file exists and its `[gpu]` table is not valid. A lane that guessed would hand
    /// out the card on a width nobody chose.
    pub fn load(root: &Path) -> Result<Self> {
        #[derive(Deserialize, Default)]
        struct Doc {
            #[serde(default)]
            gpu: Option<GpuConfig>,
        }
        let path = root.join("ferry.toml");
        let Ok(text) = fs::read_to_string(&path) else {
            return Ok(Self::default());
        };
        let doc: Doc =
            toml::from_str(&text).with_context(|| format!("[gpu] in {}", path.display()))?;
        let config = doc.gpu.unwrap_or_default();
        if config.width == 0 {
            bail!(
                "[gpu] width is 0 in {}: nothing could ever run",
                path.display()
            );
        }
        Ok(config)
    }

    #[must_use]
    pub fn limits(&self) -> Limits {
        Limits {
            width: self.width,
            budget: self.vram_mb,
            lease_secs: self.lease_secs,
            idle_secs: self.idle_secs,
            age_secs: self.age_secs,
            cap: None,
        }
    }
}

/// One day, in seconds: the light budget rises by one step per day since the last raise.
pub const DAY_SECS: u64 = 86_400;

/// How often the machine is sensed. Every pass of the lane asks; this is what keeps a
/// waiting `ferry gpu run` from asking the OS about input once a second.
pub const SENSE_EVERY_SECS: u64 = 30;

/// What the machine shows right now.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Sense {
    /// Seconds since the last keyboard or mouse input. None when it cannot be asked.
    pub input_idle_secs: Option<u64>,
    /// A foreground GPU app (a game, say) is running.
    pub foreground: bool,
    /// The program of a full-screen window in front (a game, a video): someone is watching.
    pub fullscreen: Option<String>,
    /// A call or meeting: the microphone is in use.
    pub call: bool,
    /// Snifrig's machine-state file, only when it is fresh. See [`snifrig_state`].
    pub snifrig: Option<Snifrig>,
    /// The full stop is on, with its note. See [`full_stop`].
    pub stop: Option<String>,
}

/// What snifrig last said about this machine (`<root>/state/machine/<host>.json`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Snifrig {
    pub present: bool,
    /// `input`, `fullscreen`, `call` or `away`.
    pub reason: String,
}

/// Snifrig writes its state file every 60 s; older than this, it is not running.
pub const SNIFRIG_FRESH_SECS: u64 = 120;

/// Snifrig's state file, when it was written within [`SNIFRIG_FRESH_SECS`] of `now`.
#[must_use]
pub fn snifrig_state(text: &str, now: u64) -> Option<Snifrig> {
    #[derive(Deserialize)]
    struct File {
        updated_at: f64,
        present: bool,
        #[serde(default)]
        present_reason: String,
    }
    let file: File = serde_json::from_str(text).ok()?;
    #[allow(clippy::cast_precision_loss)]
    let age = now as f64 - file.updated_at;
    #[allow(clippy::cast_precision_loss)]
    let fresh = age <= SNIFRIG_FRESH_SECS as f64;
    fresh.then_some(Snifrig {
        present: file.present,
        reason: file.present_reason,
    })
}

/// The light budget and the last sensed mode, in `<gpu dir>/light.json`.
///
/// Away: no input for `active_secs`. Then heavy work has the whole card. Active (anything
/// else, including input that cannot be read): light work only, up to the light budget.
/// The budget starts at `light_start_mb`, rises by `light_step_mb` a day until a complaint,
/// and then stays where the complaint left it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Light {
    /// None until the first sense sets it to `light_start_mb`.
    pub budget_mb: Option<u64>,
    /// When the budget last rose (or was started). The next rise is a day after this.
    pub raised_at: u64,
    /// Set by a complaint. The budget no longer rises.
    pub frozen: bool,
    /// Last sense: away. False until sensed, which is active.
    pub away: bool,
    /// Last sense: light work is paused too (a foreground GPU app, a call, a full stop).
    pub foreground: bool,
    /// Last sense: the full stop is on. Nothing is granted and tenant servers are stopped.
    #[serde(default)]
    pub stopped: bool,
    /// Last sense: why the mode is what it is, for a person.
    #[serde(default)]
    pub reason: String,
    /// Last sense: when (0 is never), and the input idle seconds seen.
    pub sensed_at: u64,
    pub input_idle_secs: Option<u64>,
}

impl Light {
    /// The light budget now, MB.
    #[must_use]
    pub fn budget(&self, config: &GpuConfig) -> u64 {
        self.budget_mb.unwrap_or(config.light_start_mb)
    }

    /// Start the budget, or raise it one step for each day since the last raise. Frozen
    /// budgets do not rise.
    fn raise(&mut self, config: &GpuConfig, now: u64) {
        match self.budget_mb {
            None => {
                self.budget_mb = Some(config.light_start_mb);
                self.raised_at = now;
            }
            Some(budget) if !self.frozen && now >= self.raised_at + DAY_SECS => {
                let days = (now - self.raised_at) / DAY_SECS;
                self.budget_mb =
                    Some(budget.saturating_add(days.saturating_mul(config.light_step_mb)));
                self.raised_at += days * DAY_SECS;
            }
            Some(_) => {}
        }
    }

    /// Record one sense at `now`: the daily rise first, then the mode.
    ///
    /// Josh's rules: a full stop halts everything. A call is present and nothing runs. A
    /// full-screen app (a game, a video) is present, input or not. Otherwise a fresh snifrig
    /// file decides present or away; without one, input idle for `active_secs` is away.
    pub fn sense(&mut self, config: &GpuConfig, sense: &Sense, now: u64) {
        self.raise(config, now);
        let said = |reason: &str| sense.snifrig.as_ref().is_some_and(|s| s.reason == reason);
        let call = sense.call || said("call");
        let fullscreen = sense
            .fullscreen
            .clone()
            .or_else(|| said("fullscreen").then(|| "(snifrig)".to_string()));
        let (present, why) = match (&sense.snifrig, sense.input_idle_secs) {
            (Some(s), _) => (s.present, format!("snifrig-state: {}", s.reason)),
            (None, Some(idle)) => (idle < config.active_secs, format!("input idle {idle}s")),
            (None, None) => (true, "input unknown".to_string()),
        };
        self.stopped = sense.stop.is_some();
        self.reason = match (&sense.stop, call, &fullscreen) {
            (Some(note), _, _) => format!("full stop: {note}"),
            (None, true, _) => "call (microphone in use)".to_string(),
            (None, false, Some(exe)) => format!("fullscreen {exe}"),
            (None, false, None) => why,
        };
        self.away = !self.stopped && !call && fullscreen.is_none() && !present;
        self.foreground = self.stopped || call || sense.foreground;
        // Josh, 20 Dec 2026: "If the mouse is not working recently, I'm not using pc." With
        // `presence = "input"` (the default) keyboard and mouse decide alone whenever they
        // can be read: no input for `active_secs` is away, whatever a full-screen window, a
        // microphone or snifrig says. Only the full stop still holds the card.
        // `presence = "full"` keeps those other signs as present too.
        if config.presence != "full"
            && let Some(idle) = sense.input_idle_secs
        {
            self.away = !self.stopped && idle >= config.active_secs;
            if !self.stopped {
                self.reason = format!("input idle {idle}s");
            }
            if self.away {
                self.foreground = false;
            }
        }
        self.input_idle_secs = sense.input_idle_secs;
        self.sensed_at = now;
    }

    /// Someone complained that light work is too heavy: the budget drops one step and stays.
    /// Returns the new budget.
    pub fn complain(&mut self, config: &GpuConfig, now: u64) -> u64 {
        self.raise(config, now);
        let budget = self.budget(config).saturating_sub(config.light_step_mb);
        self.budget_mb = Some(budget);
        self.frozen = true;
        budget
    }

    /// The cap the lane schedules under: None while away (the whole card), otherwise the
    /// light budget, never above the card's own budget, and paused while a foreground app runs.
    #[must_use]
    pub fn cap(&self, config: &GpuConfig) -> Option<Cap> {
        if self.away {
            return None;
        }
        let budget = self.budget(config);
        let max = if config.vram_mb > 0 {
            budget.min(config.vram_mb)
        } else {
            budget
        };
        Some(Cap {
            max,
            paused: self.foreground,
        })
    }
}

/// Seconds since the last keyboard or mouse input. None where there is no desktop to ask.
fn input_idle_secs() -> Option<u64> {
    match governor::presence() {
        governor::Presence::Active(idle) => Some(idle.as_secs()),
        governor::Presence::Unknown => None,
    }
}

/// Names of every running process, lower case.
fn process_names() -> Vec<String> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    system
        .processes()
        .values()
        .map(|p| p.name().to_string_lossy().to_ascii_lowercase())
        .collect()
}

/// Seconds since the epoch.
#[must_use]
pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Where the lane's state lives: `<machine state>/gpu`.
#[must_use]
pub fn state_dir() -> Option<PathBuf> {
    ferryman_channel::licensing::machine_state_dir().map(|dir| dir.join("gpu"))
}

/// The full stop's file in the home (`ferryman`) channel. While it is there, and does not say
/// [`LIFTED`], no GPU work runs on any machine: nothing is granted, light or heavy, and tenant
/// servers are stopped. Lifting writes the file rather than deleting it: a deleted file says
/// nothing to a machine that still has the old copy, and the iroh lane brought a lifted stop
/// back from there three minutes later (29 Dec). Of two copies the one with the later
/// time wins. One file in a synced channel, so the dashboard on one machine and Telegram on
/// another flip the same switch. Its text is the note shown in `ferry gpu status`.
// ponytail: unsigned, so anyone who can write the channel can flip it; sign it like FOCUS
// if that ever matters. Grants already held run to their end: nothing is killed.
pub const STOP_FILE: &str = "GPU_STOP";
/// What the file says once the stop is lifted.
const LIFTED: &str = "GPU FULL STOP LIFTED";

fn stop_path() -> Option<PathBuf> {
    // Tests never see the real switch: with the GPU stopped, the lane tests waited for ever
    // and every deploy timed out (24 Dec).
    if cfg!(test) {
        return None;
    }
    ferryman_channel::focus::home_channel().map(|channel| channel.join(STOP_FILE))
}

/// The full stop's note, when it is on.
#[must_use]
pub fn full_stop() -> Option<String> {
    read_stop(&stop_path()?)
}

/// The note in the stop file at `path`, when it is on. [`full_stop`] reads the home channel's.
#[must_use]
pub fn read_stop(path: &Path) -> Option<String> {
    let note = fs::read_to_string(path).ok()?;
    let note = note.trim();
    if note == LIFTED {
        return None;
    }
    Some(if note.is_empty() { "on" } else { note }.to_string())
}

/// Turn the full stop on (with a note: who, from where) or off.
///
/// # Errors
/// There is no home channel on this machine, or the file could not be written.
pub fn set_full_stop(note: Option<&str>) -> Result<()> {
    let path = stop_path().context("no ferryman channel on this machine for the GPU switch")?;
    write_stop(&path, note)
}

/// Write the stop file at `path`: on with a note, or lifted. It is always newer than the copy
/// this machine has, even one from a machine whose clock is ahead. A copy it has not received
/// yet can still win if that machine's clock is ahead, so the clocks must agree.
///
/// # Errors
/// The file could not be written.
pub fn write_stop(path: &Path, note: Option<&str>) -> Result<()> {
    let before = fs::metadata(path).and_then(|meta| meta.modified()).ok();
    let text = match note.map(str::trim) {
        Some(LIFTED) => "on",
        Some(note) => note,
        None => LIFTED,
    };
    let mut file = File::create(path)?;
    std::io::Write::write_all(&mut file, format!("{text}\n").as_bytes())?;
    if let Some(before) = before
        && file.metadata()?.modified()? <= before
    {
        file.set_modified(before + Duration::from_secs(1))?;
    }
    Ok(())
}

/// The desk: a full-screen window in front, a call. Windows only; elsewhere neither is seen.
/// This crate forbids `unsafe`, so the Win32 calls go through PowerShell and `reg`.
mod desk {
    use std::path::Path;

    /// Prints the process name of a full-screen window in front, or nothing.
    /// SHQueryUserNotificationState: 3 = exclusive full screen (D3D), 4 = presentation
    /// mode, 2 = busy, which a borderless game also shows, so then the window must cover its
    /// monitor. 1 (locked, screen saver) is never full screen. The desktop is explorer.
    #[cfg(windows)]
    const SCRIPT: &str = r#"Add-Type -Name D -Namespace Ferry -MemberDefinition @'
[DllImport("shell32.dll")] public static extern int SHQueryUserNotificationState(out int s);
[DllImport("user32.dll")] public static extern System.IntPtr GetForegroundWindow();
[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(System.IntPtr h, out uint p);
[DllImport("user32.dll")] public static extern bool GetWindowRect(System.IntPtr h, [In, Out] int[] r);
[DllImport("user32.dll")] public static extern System.IntPtr MonitorFromWindow(System.IntPtr h, uint f);
[DllImport("user32.dll")] public static extern bool GetMonitorInfoW(System.IntPtr m, [In, Out] int[] mi);
'@
$s = 0; [void][Ferry.D]::SHQueryUserNotificationState([ref]$s)
$h = [Ferry.D]::GetForegroundWindow()
if ($h -eq [System.IntPtr]::Zero) { exit }
$r = New-Object int[] 4; [void][Ferry.D]::GetWindowRect($h, $r)
$m = New-Object int[] 10; $m[0] = 40; [void][Ferry.D]::GetMonitorInfoW([Ferry.D]::MonitorFromWindow($h, 2), $m)
$covers = $r[0] -le $m[1] -and $r[1] -le $m[2] -and $r[2] -ge $m[3] -and $r[3] -ge $m[4]
if (-not ($s -eq 3 -or $s -eq 4 -or ($s -eq 2 -and $covers))) { exit }
$p = 0; [void][Ferry.D]::GetWindowThreadProcessId($h, [ref]$p)
$n = (Get-Process -Id $p -ErrorAction SilentlyContinue).ProcessName
if ($n -and $n -ne 'explorer') { "$n.exe" }
"#;

    /// The program of a full-screen window in front, if any. The script is kept in `dir`.
    #[cfg(windows)]
    pub fn fullscreen(dir: &Path) -> Option<String> {
        let script = dir.join("fullscreen.ps1");
        if std::fs::read_to_string(&script).ok().as_deref() != Some(SCRIPT) {
            std::fs::create_dir_all(dir).ok()?;
            std::fs::write(&script, SCRIPT).ok()?;
        }
        let out = ferryman_channel::proc::command("powershell")
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&script)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let name = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (!name.is_empty()).then_some(name)
    }

    #[cfg(not(windows))]
    pub fn fullscreen(_dir: &Path) -> Option<String> {
        None
    }

    /// A call: some app has the microphone open now, per Windows' privacy ConsentStore.
    // ponytail: the mic, not the call. Dictation or a recorder counts; a meeting only
    // listened to on mute does not. Known call apps, if the misses matter.
    #[cfg(windows)]
    pub fn call() -> bool {
        const KEY: &str = r"HKCU\Software\Microsoft\Windows\CurrentVersion\CapabilityAccessManager\ConsentStore\microphone";
        ferryman_channel::proc::command("reg")
            .args(["query", KEY, "/s"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .is_ok_and(|out| mic_in_use(&String::from_utf8_lossy(&out.stdout), super::now()))
    }

    #[cfg(not(windows))]
    pub fn call() -> bool {
        false
    }

    /// From `reg query <ConsentStore\microphone> /s`: an app whose LastUsedTimeStart is set and
    /// LastUsedTimeStop is 0 has the mic open. A start older than a day is an app that
    /// crashed with it open (Stop stays 0 for good), not a call.
    #[cfg_attr(not(windows), allow(dead_code))] // used by the Windows call() and by tests
    pub fn mic_in_use(reg: &str, now: u64) -> bool {
        // FILETIME: 100 ns ticks since 1601.
        let day_ago = (now.saturating_sub(86_400) + 11_644_473_600) * 10_000_000;
        let value = |line: &str| {
            let hex = line.split_whitespace().last()?.trim_start_matches("0x");
            u64::from_str_radix(hex, 16).ok()
        };
        let (mut start, mut stop) = (None, None);
        let mut open = false;
        for line in reg.lines().chain(["HKEY_END"]) {
            let line = line.trim();
            if line.starts_with("HKEY_") {
                open |= start.is_some_and(|s| s >= day_ago) && stop == Some(0);
                (start, stop) = (None, None);
            } else if line.starts_with("LastUsedTimeStart") {
                start = value(line);
            } else if line.starts_with("LastUsedTimeStop") {
                stop = value(line);
            }
        }
        open
    }
}

/// What someone asking for the card says.
#[derive(Debug, Clone)]
pub struct Ask {
    /// Unique in the lane. See [`Gpu::new_id`].
    pub id: String,
    /// Who is asking. A configured tenant name makes the server start with the grant.
    pub who: String,
    pub vram_mb: u64,
    pub priority: i64,
    /// The process that holds the grant. While it runs the grant is kept.
    pub pid: Option<u32>,
}

/// How long to wait for a grant, and how to stop waiting.
#[derive(Debug, Clone)]
pub struct Wait {
    pub timeout: Option<Duration>,
    pub poll: Duration,
    /// Set by the caller to give up (the order was dropped).
    pub cancel: Option<Arc<AtomicBool>>,
}

impl Default for Wait {
    fn default() -> Self {
        Self {
            timeout: None,
            poll: Duration::from_secs(1),
            cancel: None,
        }
    }
}

/// The lane on this machine.
#[derive(Debug, Clone)]
pub struct Gpu {
    dir: PathBuf,
    pub config: GpuConfig,
}

impl Gpu {
    #[must_use]
    pub fn new(dir: PathBuf, config: GpuConfig) -> Self {
        Self { dir, config }
    }

    /// Where the lane keeps its state.
    #[must_use]
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// This machine's lane: the config from the ferry root, the state in the per-user folder.
    ///
    /// # Errors
    /// The `[gpu]` config is not valid, or there is no per-user state folder.
    pub fn open() -> Result<Self> {
        let config = match ferryman_channel::ferry::find_root() {
            Some(root) => GpuConfig::load(&root.path)?,
            None => GpuConfig::default(),
        };
        let dir = state_dir().context("no per-user state directory on this machine")?;
        Ok(Self::new(dir, config))
    }

    /// A lane id that no other asker has: `<who>-<pid>-<n>`.
    #[must_use]
    pub fn new_id(who: &str) -> String {
        static N: AtomicU32 = AtomicU32::new(0);
        format!(
            "{who}-{}-{}",
            std::process::id(),
            N.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Run `f` on the lane and the light state with the file lock held; save what it did.
    /// The lane's cap is set from the light state first, so every caller schedules under the
    /// mode last sensed.
    fn locked<T>(&self, f: impl FnOnce(&mut Lane, &mut Light) -> T) -> Result<T> {
        fs::create_dir_all(&self.dir)?;
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(self.dir.join("lane.lock"))?;
        lock.lock_exclusive()?;
        let path = self.dir.join("lane.json");
        let mut lane: Lane = fs::read_to_string(&path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        let light_path = self.dir.join("light.json");
        let mut light: Light = fs::read_to_string(&light_path)
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        lane.limits = self.config.limits();
        lane.limits.cap = light.cap(&self.config);
        let before: Vec<crate::sched::Grant> = lane.grants().to_vec();
        let out = f(&mut lane, &mut light);
        // Every grant that ended under this lock goes in the history, the one record of
        // how much the card was used and by whom (`ferry gpu usage`).
        let ended: Vec<&crate::sched::Grant> =
            before.iter().filter(|g| !lane.holds(&g.id)).collect();
        if !ended.is_empty() {
            record_ended(&self.dir, &ended, now(), light.away);
        }
        let tmp = self.dir.join("lane.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&lane)?)?;
        fs::rename(&tmp, &path)?;
        let tmp = self.dir.join("light.json.tmp");
        fs::write(&tmp, serde_json::to_vec_pretty(&light)?)?;
        fs::rename(&tmp, &light_path)?;
        File::unlock(&lock)?;
        Ok(out)
    }

    fn with<T>(&self, f: impl FnOnce(&mut Lane) -> T) -> Result<T> {
        self.locked(|lane, _| f(lane))
    }

    /// Sense the machine, unless the last sense is newer than `every` seconds, and record
    /// what it means: away or active, the light budget (raised a day at a time), and whether
    /// light work is paused. Pass 0 to sense now.
    ///
    /// # Errors
    /// The lane's state could not be read or written.
    pub fn refresh(&self, now: u64, every: u64) -> Result<()> {
        let fresh = self.locked(|_, light| {
            light.sensed_at != 0 && now.saturating_sub(light.sensed_at) < every
        })?;
        if fresh {
            return Ok(());
        }
        let sense = self.sense_machine()?;
        self.locked(|_, light| light.sense(&self.config, &sense, now))
    }

    fn sense_machine(&self) -> Result<Sense> {
        let input_idle_secs = input_idle_secs();
        let snifrig = ferryman_channel::ferry::find_root().and_then(|root| {
            let host = hostname::get().ok()?.to_string_lossy().to_ascii_lowercase();
            let file = root
                .path
                .join("state")
                .join("machine")
                .join(format!("{host}.json"));
            snifrig_state(&fs::read_to_string(file).ok()?, now())
        });
        // The full-screen probe costs a PowerShell start, so it runs only when it can change
        // the answer: snifrig is not saying, and the input alone would call the machine away.
        let fullscreen = (snifrig.is_none()
            && input_idle_secs.is_some_and(|idle| idle >= self.config.active_secs))
        .then(|| desk::fullscreen(&self.dir))
        .flatten();
        let foreground = {
            let names = process_names();
            let wanted: Vec<String> = self
                .config
                .foreground
                .iter()
                .map(|w| w.to_ascii_lowercase())
                .collect();
            names
                .iter()
                .any(|name| wanted.iter().any(|w| !w.is_empty() && name.contains(w)))
                // Anything else holding card memory that no grant or tenant explains.
                || !self.unmanaged_now()?.is_empty()
        };
        Ok(Sense {
            input_idle_secs,
            foreground,
            fullscreen,
            call: desk::call(),
            snifrig,
            stop: full_stop(),
        })
    }

    /// Complain that light work is too heavy: the budget drops one step and stays there.
    /// Returns the new budget, MB.
    ///
    /// # Errors
    /// The lane's state could not be read or written.
    pub fn complain(&self, now: u64) -> Result<u64> {
        self.locked(|_, light| light.complain(&self.config, now))
    }

    /// The light state as last saved.
    ///
    /// # Errors
    /// The state could not be read.
    pub fn light(&self) -> Result<Light> {
        self.locked(|_, light| light.clone())
    }

    /// Take back what is gone, hand out what fits, stop what is idle. Returns what the
    /// lane wants done to tenant servers; [`Gpu::apply`] does it.
    ///
    /// # Errors
    /// The lane's state could not be read or written.
    pub fn tick(&self, now: u64, alive: impl Fn(u32) -> bool) -> Result<Vec<TenantAction>> {
        self.locked(|lane, light| {
            lane.reap(now, alive);
            let starts = lane.schedule(now);
            // A warm server in the way of the job that now has the card stops first.
            let mut actions = lane.stop_tenants_in_the_way();
            actions.extend(starts);
            actions.extend(if light.stopped {
                lane.stop_all_tenants()
            } else {
                lane.stop_idle_tenants(now)
            });
            actions
        })
    }

    /// Carry out tenant actions, outside the lock. A start that fails is forgotten, so the
    /// next request starts it again. Returns what went wrong, for the caller to say.
    pub fn apply(
        &self,
        actions: &[TenantAction],
        run: &mut dyn FnMut(&str) -> bool,
    ) -> Vec<String> {
        let mut problems = Vec::new();
        for action in actions {
            match action {
                TenantAction::Start(name) => {
                    let command = self.config.tenants.get(name).map_or("", |t| &t.start);
                    if command.is_empty() || !run(command) {
                        problems.push(format!("tenant '{name}' did not start"));
                        let _ = self.with(|lane| lane.forget_tenant(name));
                    }
                }
                TenantAction::Stop(name) => {
                    let command = self.config.tenants.get(name).map_or("", |t| &t.stop);
                    if command.is_empty() {
                        problems.push(format!("tenant '{name}' has no stop command"));
                    } else if !run(command) {
                        problems.push(format!("tenant '{name}' did not stop"));
                    }
                }
            }
        }
        problems
    }

    /// One turn of the lane: [`Gpu::tick`] then [`Gpu::apply`], with the real process table
    /// and a real shell.
    ///
    /// # Errors
    /// The lane's state could not be read or written.
    pub fn step(&self) -> Result<Vec<String>> {
        self.refresh(now(), SENSE_EVERY_SECS)?;
        let actions = self.tick(now(), crate::agent::process_alive)?;
        Ok(self.apply(&actions, &mut shell))
    }

    /// Join the line.
    ///
    /// # Errors
    /// The id is taken, the request can never fit the budget, or the state is unwritable.
    pub fn enqueue(&self, ask: &Ask, now: u64) -> Result<()> {
        let tenant = self
            .config
            .tenants
            .contains_key(&ask.who)
            .then(|| ask.who.clone());
        let request = Request {
            id: ask.id.clone(),
            cost: ask.vram_mb,
            priority: ask.priority,
            tenant,
            pid: ask.pid,
            queued_at: now,
        };
        self.with(|lane| lane.enqueue(request))?
            .map_err(anyhow::Error::msg)
    }

    /// Join the line and wait for the card. Returns the id to renew and release.
    ///
    /// Gives up (and leaves the line) at the timeout or when `wait.cancel` is set.
    ///
    /// # Errors
    /// Refused at enqueue, timed out, cancelled, or the state is unwritable.
    pub fn acquire(&self, ask: &Ask, wait: &Wait) -> Result<String> {
        self.enqueue(ask, now())?;
        let start = Instant::now();
        loop {
            self.step()?;
            if self.with(|lane| lane.holds(&ask.id))? {
                return Ok(ask.id.clone());
            }
            let cancelled = wait
                .cancel
                .as_ref()
                .is_some_and(|c| c.load(Ordering::Relaxed));
            let timed_out = wait.timeout.is_some_and(|t| start.elapsed() >= t);
            if cancelled || timed_out {
                self.with(|lane| lane.cancel(&ask.id))?;
                bail!(
                    "{} for the gpu lane: '{}' gave up its place in the line",
                    if cancelled {
                        "cancelled"
                    } else {
                        "timed out waiting"
                    },
                    ask.id
                );
            }
            std::thread::sleep(wait.poll);
        }
    }

    /// Ask for the card without waiting: granted now (the id), or None, having left the line.
    ///
    /// For work that has somewhere else to go (a local model engine next to cloud engines):
    /// it takes the card only when nothing booked is ahead of it and the mode allows it,
    /// and otherwise goes elsewhere instead of holding up the line.
    ///
    /// # Errors
    /// Refused at enqueue, or the state is unwritable.
    pub fn try_acquire(&self, ask: &Ask) -> Result<Option<String>> {
        self.enqueue(ask, now())?;
        self.step()?;
        if self.with(|lane| lane.holds(&ask.id))? {
            return Ok(Some(ask.id.clone()));
        }
        self.with(|lane| lane.cancel(&ask.id))?;
        Ok(None)
    }

    /// Give the card back (or leave the line), then let the next in line have it.
    ///
    /// # Errors
    /// The state could not be read or written.
    pub fn release(&self, id: &str) -> Result<()> {
        self.with(|lane| {
            if !lane.cancel(id) {
                lane.release(id, now());
            }
        })?;
        self.step().map(|_| ())
    }

    /// Renew a lease. False when the grant was taken back.
    ///
    /// # Errors
    /// The state could not be read or written.
    pub fn renew(&self, id: &str) -> Result<bool> {
        self.with(|lane| lane.renew(id, now()))
    }

    /// The master puts a waiting request first, or gives it a priority.
    ///
    /// # Errors
    /// The state could not be read or written.
    pub fn bump(&self, id: &str, priority: Option<i64>) -> Result<bool> {
        self.with(|lane| match priority {
            Some(p) => lane.set_priority(id, p),
            None => lane.bump(id, now()),
        })
    }

    /// The line and the tenants the lane believes are up.
    ///
    /// # Errors
    /// The state could not be read or written.
    pub fn snapshot(&self, now: u64) -> Result<(Vec<Row>, Vec<String>)> {
        self.with(|lane| {
            (
                lane.snapshot(now),
                lane.tenants().map(str::to_string).collect(),
            )
        })
    }

    /// Whatever holds video memory with no grant behind it, from the real card and the
    /// real process table. Empty when there is no `nvidia-smi` to ask.
    ///
    /// # Errors
    /// The state could not be read or written.
    pub fn unmanaged_now(&self) -> Result<Vec<GpuProc>> {
        let Some(procs) = sample_procs() else {
            return Ok(Vec::new());
        };
        let (rows, tenants) = self.snapshot(now())?;
        let granted: Vec<u32> = rows
            .iter()
            .filter(|r| r.holder)
            .filter_map(|r| r.pid)
            .collect();
        let parents = parent_map();
        Ok(unmanaged_holders(
            &self.config,
            &procs,
            &granted,
            &tenants,
            &|pid| parents.get(&pid).copied(),
        ))
    }
}

/// One ended grant in `<gpu dir>/history.jsonl`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Used {
    pub id: String,
    /// The tenant, or who asked (the id without its `-<pid>-<n>` tail).
    pub who: String,
    pub vram_mb: u64,
    pub waited_secs: u64,
    pub started: u64,
    pub ended: u64,
    /// The machine was sensed away when it ended.
    pub away: bool,
}

/// The id without the `-<pid>-<n>` that [`Gpu::new_id`] adds.
#[must_use]
pub fn who_of(id: &str) -> String {
    let mut parts: Vec<&str> = id.rsplitn(3, '-').collect();
    if parts.len() == 3
        && parts[0].chars().all(|c| c.is_ascii_digit())
        && parts[1].chars().all(|c| c.is_ascii_digit())
    {
        return parts.remove(2).to_string();
    }
    id.to_string()
}

fn record_ended(dir: &Path, ended: &[&crate::sched::Grant], now: u64, away: bool) {
    use std::io::Write as _;
    let Ok(mut file) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("history.jsonl"))
    else {
        return;
    };
    for g in ended {
        let used = Used {
            id: g.id.clone(),
            who: g.tenant.clone().unwrap_or_else(|| who_of(&g.id)),
            vram_mb: g.cost,
            waited_secs: g.waited_secs,
            started: g.granted_at,
            ended: now,
            away,
        };
        if let Ok(line) = serde_json::to_string(&used) {
            let _ = writeln!(file, "{line}");
        }
    }
}

/// The ended grants since `since` (unix seconds), oldest first. Lines that do not read are
/// skipped.
#[must_use]
pub fn history(dir: &Path, since: u64) -> Vec<Used> {
    fs::read_to_string(dir.join("history.jsonl"))
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str::<Used>(line).ok())
        .filter(|u| u.ended >= since)
        .collect()
}

/// One UTC day of card use.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Day {
    /// `YYYY-MM-DD`, UTC.
    pub day: String,
    pub grants: usize,
    /// Seconds grants were held, split over the days a grant spans. Two grants at once
    /// (a card wider than one) each count.
    pub busy_secs: u64,
    /// Busy share of the day, 0 to 1 (of the part of today that has passed).
    pub busy_share: f64,
    /// Seconds held per user of the card.
    pub by_who: BTreeMap<String, u64>,
}

/// Card use per UTC day, from `used`, for the days from `since` to `now`.
#[must_use]
pub fn usage(used: &[Used], since: u64, now: u64) -> Vec<Day> {
    let first = since - since % DAY_SECS;
    let mut days: Vec<Day> = (0..)
        .map(|n| first + n * DAY_SECS)
        .take_while(|start| *start <= now)
        .map(|start| Day {
            day: chrono::DateTime::from_timestamp(i64::try_from(start).unwrap_or(0), 0)
                .map(|t| t.format("%Y-%m-%d").to_string())
                .unwrap_or_default(),
            ..Day::default()
        })
        .collect();
    for u in used {
        for (n, day) in days.iter_mut().enumerate() {
            let start = first + n as u64 * DAY_SECS;
            let end = start + DAY_SECS;
            let from = u.started.max(start);
            let to = u.ended.min(end);
            if to > from {
                day.busy_secs += to - from;
                *day.by_who.entry(u.who.clone()).or_default() += to - from;
            }
            if (start..end).contains(&u.started) {
                day.grants += 1;
            }
        }
    }
    for (n, day) in days.iter_mut().enumerate() {
        let start = first + n as u64 * DAY_SECS;
        let span = now.saturating_sub(start).clamp(1, DAY_SECS);
        #[allow(clippy::cast_precision_loss)]
        let share = (day.busy_secs as f64 / span as f64).min(1.0);
        day.busy_share = share;
    }
    days
}

/// A grant being held: the lease is renewed until this drops, then the card is released.
/// Nothing is killed if the lease was taken back; the job just no longer owns the line.
pub struct Hold {
    gpu: Gpu,
    id: String,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl Hold {
    #[must_use]
    pub fn new(gpu: &Gpu, id: String) -> Self {
        let (stop, rx) = mpsc::channel::<()>();
        let every = Duration::from_secs((gpu.config.lease_secs / 3).max(1));
        let (renewer, renew_id) = (gpu.clone(), id.clone());
        let thread = std::thread::spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) = rx.recv_timeout(every) {
                let _ = renewer.renew(&renew_id);
            }
        });
        Self {
            gpu: gpu.clone(),
            id,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    #[must_use]
    pub fn id(&self) -> &str {
        &self.id
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let _ = self.gpu.release(&self.id);
    }
}

/// Run a command through the platform shell, waiting for it. True when it succeeded.
pub fn shell(command: &str) -> bool {
    let (program, flag) = if cfg!(windows) {
        ("cmd", "/C")
    } else {
        ("sh", "-c")
    };
    ferryman_channel::proc::command(program)
        .args([flag, command])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

/// A process holding video memory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuProc {
    pub pid: u32,
    pub name: String,
    pub vram_mb: u64,
}

/// `nvidia-smi --query-compute-apps=pid,process_name,used_memory --format=csv,noheader,nounits`.
#[must_use]
pub fn parse_smi(csv: &str) -> Vec<GpuProc> {
    csv.lines()
        .filter_map(|line| {
            let mut parts = line.split(',').map(str::trim);
            let pid = parts.next()?.parse().ok()?;
            let name = parts.next()?.to_string();
            let vram_mb = parts.next()?.parse().ok()?;
            Some(GpuProc { pid, name, vram_mb })
        })
        .collect()
}

/// The card's compute processes, or None when there is nothing to ask.
#[must_use]
pub fn sample_procs() -> Option<Vec<GpuProc>> {
    let out = ferryman_channel::proc::command("nvidia-smi")
        .args([
            "--query-compute-apps=pid,process_name,used_memory",
            "--format=csv,noheader,nounits",
        ])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| parse_smi(&String::from_utf8_lossy(&out.stdout)))
}

/// Every running process's parent, from the real process table.
#[must_use]
pub fn parent_map() -> BTreeMap<u32, u32> {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let mut system = System::new();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    system
        .processes()
        .iter()
        .filter_map(|(pid, p)| Some((pid.as_u32(), p.parent()?.as_u32())))
        .collect()
}

/// Processes holding memory that no grant, no running tenant and no `keep` entry explains.
///
/// A process is a grant's if it, or any process above it, is the pid a grant names: the job
/// `ferry gpu run` starts is a child of the holder.
#[must_use]
pub fn unmanaged_holders(
    config: &GpuConfig,
    procs: &[GpuProc],
    granted_pids: &[u32],
    running_tenants: &[String],
    parent_of: &dyn Fn(u32) -> Option<u32>,
) -> Vec<GpuProc> {
    let tenant_names: Vec<String> = running_tenants
        .iter()
        .filter_map(|name| config.tenants.get(name))
        .filter(|t| !t.process.is_empty())
        .map(|t| t.process.to_ascii_lowercase())
        .collect();
    let named = |name: &str, parts: &[String]| {
        let name = name.to_ascii_lowercase();
        parts.iter().any(|p| !p.is_empty() && name.contains(p))
    };
    let keep: Vec<String> = config.keep.iter().map(|k| k.to_ascii_lowercase()).collect();
    procs
        .iter()
        .filter(|p| p.vram_mb > 0)
        .filter(|p| !named(&p.name, &keep) && !named(&p.name, &tenant_names))
        .filter(|p| {
            let mut at = Some(p.pid);
            for _ in 0..64 {
                match at {
                    Some(pid) if granted_pids.contains(&pid) => return false,
                    Some(pid) => at = parent_of(pid),
                    None => break,
                }
            }
            true
        })
        .cloned()
        .collect()
}

/// The card for one order run on a GPU engine (`[gpu.engines.<engine>]`), without waiting.
///
/// `Ok(None)` when `engine` is not a GPU engine on this machine: it runs as any engine does.
/// `Ok(Some(None))` when it is, but the card is not free for it right now (booked work is
/// ahead, the person is at the machine and it is too big for the light budget, a full stop):
/// the order goes to the next engine. `Ok(Some(Some(hold)))` when it may run; the hold keeps
/// the grant (and the engine's server) until it drops.
///
/// # Errors
/// The lane could not be opened.
pub fn hold_for_engine(engine: &str) -> Result<Option<Option<Hold>>> {
    let gpu = Gpu::open()?;
    let Some(need) = gpu.config.engines.get(engine).cloned() else {
        return Ok(None);
    };
    if need.away_only {
        gpu.refresh(now(), SENSE_EVERY_SECS)?;
        if !need.may_ask(gpu.light()?.away) {
            return Ok(Some(None));
        }
    }
    let who = if need.tenant.is_empty() {
        engine.to_string()
    } else {
        need.tenant.clone()
    };
    let ask = Ask {
        id: Gpu::new_id(&who),
        who,
        vram_mb: need.vram_mb,
        priority: need.priority(),
        pid: Some(std::process::id()),
    };
    Ok(Some(gpu.try_acquire(&ask)?.map(|id| Hold::new(&gpu, id))))
}

/// Whether `engine` is a GPU engine on this machine (`[gpu.engines.<engine>]`).
#[must_use]
pub fn is_gpu_engine(engine: &str) -> bool {
    ferryman_channel::ferry::find_root()
        .and_then(|root| GpuConfig::load(&root.path).ok())
        .is_some_and(|config| config.engines.contains_key(engine))
}

/// What the worker calls before it starts an order that needs the card: the order's
/// `gpu_mem_gb` hint says it does. Waits in the line; the returned [`Hold`] keeps the
/// grant until the order's run ends. None when the order does not need the card.
///
/// # Errors
/// The lane could not be opened or the request was refused.
pub async fn hold_for_order(
    route: &ferryman_channel::ProjectRoute,
    order_id: &str,
) -> Result<Option<Hold>> {
    let Ok(task) = ferryman_channel::read_task(route, order_id) else {
        return Ok(None);
    };
    let Some(gb) = task
        .order
        .needs
        .as_ref()
        .and_then(|needs| needs.hints.as_ref())
        .and_then(|hints| hints.gpu_mem_gb)
    else {
        return Ok(None);
    };
    let root = ferryman_channel::ferry::find_root().map(|root| root.path);
    let config = match &root {
        Some(root) => GpuConfig::load(root)?,
        None => GpuConfig::default(),
    };
    let dir = state_dir().context("no per-user state directory on this machine")?;
    let gpu = Gpu::new(dir, config);
    let priority = match task.order.priority {
        Some(ferryman_channel::Priority::High) => 20,
        Some(ferryman_channel::Priority::Low) => 0,
        _ => 10,
    };
    let ask = Ask {
        id: Gpu::new_id(&format!("order-{order_id}")),
        who: format!("order-{order_id}"),
        vram_mb: u64::from(gb) * 1024,
        priority,
        pid: Some(std::process::id()),
    };
    // A dropped future cannot stop a blocking wait by itself; the flag does.
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Relaxed);
        }
    }
    let cancel = Cancel(Arc::new(AtomicBool::new(false)));
    let wait = Wait {
        cancel: Some(cancel.0.clone()),
        ..Wait::default()
    };
    let waiting = gpu.clone();
    let id = tokio::task::spawn_blocking(move || waiting.acquire(&ask, &wait))
        .await
        .context("the gpu wait stopped")??;
    // Granted; the flag is only read while waiting, so dropping it now cancels nothing.
    drop(cancel);
    Ok(Some(Hold::new(&gpu, id)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gpu(dir: &Path, extra: &str) -> Gpu {
        let toml = format!("[gpu]\nlease_secs = 60\nidle_secs = 300\n{extra}");
        fs::write(dir.join("ferry.toml"), toml).unwrap();
        Gpu::new(dir.join("state"), GpuConfig::load(dir).unwrap())
    }

    fn ask(id: &str, who: &str, priority: i64) -> Ask {
        Ask {
            id: id.into(),
            who: who.into(),
            vram_mb: 1000,
            priority,
            pid: None,
        }
    }

    fn holder_ids(gpu: &Gpu) -> Vec<String> {
        gpu.snapshot(now())
            .unwrap()
            .0
            .into_iter()
            .filter(|r| r.holder)
            .map(|r| r.id)
            .collect()
    }

    fn sense(idle: Option<u64>, foreground: bool) -> Sense {
        Sense {
            input_idle_secs: idle,
            foreground,
            ..Sense::default()
        }
    }

    /// (away, light paused, stopped, reason) after one sense.
    /// Under `presence = "full"`: every sign of someone at the machine counts.
    fn decide(s: &Sense) -> (bool, bool, bool, String) {
        let config = GpuConfig {
            presence: "full".into(),
            ..GpuConfig::default()
        };
        let mut light = Light::default();
        light.sense(&config, s, 100);
        let paused = light.cap(&config).is_some_and(|c| c.paused);
        (light.away, paused, light.stopped, light.reason)
    }

    #[test]
    fn a_gpu_engine_takes_the_card_only_when_it_is_free_and_never_waits() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), "");
        let engine = |id: &str| Ask {
            priority: GpuEngine::PRIORITY,
            ..ask(id, "local-model", 0)
        };
        // Free card: granted at once.
        let first = gpu.try_acquire(&engine("local-model-7-0")).unwrap();
        assert_eq!(first.as_deref(), Some("local-model-7-0"));
        // Busy card: not granted, and not left waiting in the line.
        assert_eq!(gpu.try_acquire(&engine("local-model-7-1")).unwrap(), None);
        assert_eq!(gpu.snapshot(now()).unwrap().0.len(), 1);
        gpu.release("local-model-7-0").unwrap();
        // The ended grant is in the history with who used it.
        let used = history(gpu.dir(), 0);
        assert_eq!((used.len(), used[0].who.as_str()), (1, "local-model"));
        let days = usage(&used, now() - 60, now());
        assert_eq!(days.last().unwrap().grants, 1);
    }

    #[test]
    fn an_away_only_engine_never_asks_while_someone_is_at_the_machine() {
        let config: GpuConfig = toml::from_str(
            "[engines.big]\nvram_mb = 22000\naway_only = true\n[engines.small]\nvram_mb = 4000\n",
        )
        .unwrap();
        let (big, small) = (&config.engines["big"], &config.engines["small"]);
        assert!(big.away_only && !small.away_only);
        assert!(
            !big.may_ask(false),
            "present: the big model waits for the person to leave"
        );
        assert!(big.may_ask(true));
        assert!(small.may_ask(false) && small.may_ask(true));
    }

    #[test]
    fn usage_splits_a_grant_over_the_days_it_spans() {
        let used = [Used {
            id: "natv-1-0".into(),
            who: "natv".into(),
            vram_mb: 0,
            waited_secs: 0,
            started: DAY_SECS - 3_600,
            ended: DAY_SECS + 7_200,
            away: true,
        }];
        let days = usage(&used, 0, 2 * DAY_SECS - 1);
        assert_eq!(days.len(), 2);
        assert_eq!((days[0].busy_secs, days[0].grants), (3_600, 1));
        assert_eq!((days[1].busy_secs, days[1].grants), (7_200, 0));
        assert_eq!(days[1].by_who["natv"], 7_200);
        assert_eq!(who_of("idleish-art-1234-0"), "idleish-art");
        assert_eq!(who_of("plain"), "plain");
    }

    #[test]
    fn by_default_only_keyboard_and_mouse_say_someone_is_at_the_machine() {
        // Josh, 20 Dec 2026: "If the mouse is not working recently, I'm not using pc."
        let config = GpuConfig::default();
        let idle = Some(config.active_secs);
        let check = |s: &Sense| {
            let mut light = Light::default();
            light.sense(&config, s, 100);
            (light.away, light.stopped)
        };
        for sign in [
            Sense {
                fullscreen: Some("video.exe".into()),
                ..sense(idle, false)
            },
            Sense {
                call: true,
                ..sense(idle, false)
            },
            Sense {
                snifrig: Some(Snifrig {
                    present: true,
                    reason: "fullscreen".into(),
                }),
                ..sense(idle, true)
            },
        ] {
            assert_eq!(check(&sign), (true, false), "{sign:?}");
        }
        assert_eq!(check(&sense(Some(5), false)), (false, false));
        // The full stop still holds the card.
        let stop = Sense {
            stop: Some("meeting".into()),
            ..sense(idle, false)
        };
        assert_eq!(check(&stop), (false, true));
        // Input that cannot be read falls back to the other signs.
        assert!(
            !check(&Sense {
                call: true,
                ..sense(None, false)
            })
            .0
        );
    }

    #[test]
    fn presence_follows_joshs_rules() {
        let idle = Some(GpuConfig::default().active_secs);
        let away = sense(idle, false);
        assert_eq!(
            decide(&away),
            (true, false, false, "input idle 1200s".into())
        );
        assert_eq!(
            decide(&sense(Some(5), false)),
            (false, false, false, "input idle 5s".into())
        );
        // A full-screen game or video with no input: present, light work only.
        let game = Sense {
            fullscreen: Some("game.exe".into()),
            ..away.clone()
        };
        assert_eq!(
            decide(&game),
            (false, false, false, "fullscreen game.exe".into())
        );
        // A call: present, and nothing at all runs.
        let call = Sense {
            call: true,
            ..away.clone()
        };
        assert_eq!(
            decide(&call),
            (false, true, false, "call (microphone in use)".into())
        );
        // A fresh snifrig file decides present or away, whatever the input says.
        let fresh = |present: bool, reason: &str| Sense {
            snifrig: Some(Snifrig {
                present,
                reason: reason.into(),
            }),
            ..sense(Some(0), false)
        };
        assert_eq!(
            decide(&fresh(false, "away")),
            (true, false, false, "snifrig-state: away".into())
        );
        assert!(decide(&fresh(true, "call")).1, "snifrig's call pauses too");
        assert!(!decide(&fresh(true, "fullscreen")).0);
        // The full stop beats everything, away included.
        let stop = Sense {
            stop: Some("josh via dashboard".into()),
            ..away
        };
        assert_eq!(
            decide(&stop),
            (false, true, true, "full stop: josh via dashboard".into())
        );
    }

    #[test]
    fn snifrig_is_trusted_only_while_fresh() {
        let text = r#"{"updated_at":1000,"present":false,"present_reason":"away","idle_secs":9.5}"#;
        let got = snifrig_state(text, 1000 + SNIFRIG_FRESH_SECS).unwrap();
        assert_eq!((got.present, got.reason.as_str()), (false, "away"));
        assert!(
            snifrig_state(text, 1001 + SNIFRIG_FRESH_SECS).is_none(),
            "stale"
        );
        assert!(snifrig_state("not json", 1000).is_none());
    }

    #[test]
    fn the_mic_is_in_use_when_an_app_started_it_and_has_not_stopped() {
        let now = 1_796_500_000;
        let ft = |unix: u64| format!("{:#x}", (unix + 11_644_473_600) * 10_000_000);
        let reg = |start: u64, stop: &str| {
            [
                "HKEY_CURRENT_USER/x/microphone".to_string(),
                "    Value    REG_SZ    Allow".to_string(),
                String::new(),
                "HKEY_CURRENT_USER/x/microphone/NonPackaged/C:#zoom.exe".to_string(),
                format!("    LastUsedTimeStart    REG_QWORD    {}", ft(start)),
                format!("    LastUsedTimeStop    REG_QWORD    {stop}"),
            ]
            .join(
                "
",
            )
        };
        assert!(desk::mic_in_use(&reg(now - 60, "0x0"), now));
        assert!(
            !desk::mic_in_use(&reg(now - 60, &ft(now - 5)), now),
            "stopped"
        );
        assert!(
            !desk::mic_in_use(&reg(now - 90_000, "0x0"), now),
            "crashed a day ago"
        );
        assert!(!desk::mic_in_use("", now));
    }

    #[test]
    fn a_lifted_stop_stays_on_file_and_is_newer_than_what_it_replaces() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(STOP_FILE);
        assert_eq!(read_stop(&path), None, "never stopped");
        write_stop(&path, Some("josh")).unwrap();
        assert_eq!(read_stop(&path).as_deref(), Some("josh"));
        // Written by a machine whose clock is an hour ahead.
        let ahead = SystemTime::now() + Duration::from_secs(3600);
        let file = fs::File::options().write(true).open(&path).unwrap();
        file.set_modified(ahead).unwrap();
        drop(file);
        write_stop(&path, None).unwrap();
        assert_eq!(read_stop(&path), None);
        assert!(fs::metadata(&path).unwrap().modified().unwrap() > ahead);
        write_stop(&path, Some("")).unwrap();
        assert_eq!(read_stop(&path).as_deref(), Some("on"));
        // A stop whose note is the lifted text is still a stop.
        write_stop(&path, Some(LIFTED)).unwrap();
        assert!(read_stop(&path).is_some());
    }

    #[test]
    fn a_full_stop_grants_nothing_and_stops_every_tenant() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(
            dir.path(),
            "[gpu.tenants.llm]
start = \"start-llm\"
stop = \"stop-llm\"
",
        );
        gpu.enqueue(&ask("a", "llm", 1), 0).unwrap();
        assert_eq!(
            gpu.tick(0, |_| true).unwrap(),
            [TenantAction::Start("llm".into())]
        );
        gpu.enqueue(&ask("b", "x", 1), 1).unwrap();
        let stop = Sense {
            stop: Some("test".into()),
            ..Sense::default()
        };
        gpu.locked(|_, light| light.sense(&gpu.config, &stop, 2))
            .unwrap();
        assert_eq!(
            gpu.tick(3, |_| true).unwrap(),
            [TenantAction::Stop("llm".into())]
        );
        // Released straight in the lane: `release` senses the real machine.
        gpu.with(|lane| lane.release("a", 4)).unwrap();
        gpu.tick(4, |_| true).unwrap();
        assert!(holder_ids(&gpu).is_empty(), "b waits while stopped");
        gpu.locked(|_, light| light.sense(&gpu.config, &Sense::default(), 5))
            .unwrap();
        gpu.tick(6, |_| true).unwrap();
        assert_eq!(holder_ids(&gpu), ["b"]);
    }

    #[test]
    fn the_light_budget_starts_rises_a_step_a_day_and_stays_after_a_complaint() {
        let config = GpuConfig::default();
        let (mut light, t0) = (Light::default(), 1_000_000);
        light.sense(&config, &sense(Some(0), false), t0);
        assert_eq!(light.budget(&config), 8192);
        light.sense(&config, &sense(Some(0), false), t0 + DAY_SECS - 1);
        assert_eq!(light.budget(&config), 8192, "no rise before a day");
        light.sense(&config, &sense(Some(0), false), t0 + DAY_SECS);
        assert_eq!(light.budget(&config), 10240);
        // Three days in all: two steps are owed for the days since the last rise.
        light.sense(&config, &sense(Some(0), false), t0 + 3 * DAY_SECS + 5);
        assert_eq!(light.budget(&config), 14336);
        assert_eq!(light.complain(&config, t0 + 3 * DAY_SECS + 6), 12288);
        light.sense(&config, &sense(Some(0), false), t0 + 10 * DAY_SECS);
        assert_eq!(light.budget(&config), 12288, "frozen after a complaint");
        assert!(light.frozen);
    }

    #[test]
    fn away_gives_the_whole_card_and_active_work_is_capped_and_paused_by_a_foreground_app() {
        let config = GpuConfig {
            vram_mb: 24_000,
            ..GpuConfig::default()
        };
        let mut light = Light::default();
        let idle_long = config.active_secs;
        light.sense(&config, &sense(Some(idle_long), false), 10);
        assert_eq!(light.cap(&config), None, "away: no cap, the whole card");
        light.sense(&config, &sense(Some(60), false), 20);
        assert_eq!(
            light.cap(&config),
            Some(Cap {
                max: 8192,
                paused: false
            })
        );
        light.sense(&config, &sense(None, false), 30);
        assert_eq!(
            light.cap(&config).map(|c| c.max),
            Some(8192),
            "unknown input is active"
        );
        light.sense(&config, &sense(Some(60), true), 40);
        assert!(light.cap(&config).is_some_and(|c| c.paused));
        // The card's own budget is the ceiling for the light budget.
        let small = GpuConfig {
            vram_mb: 6_000,
            ..GpuConfig::default()
        };
        assert_eq!(light.cap(&small).map(|c| c.max), Some(6_000));
    }

    #[test]
    fn the_light_settings_come_from_ferry_toml() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(
            dir.path(),
            "active_secs = 60\nlight_start_mb = 4096\nlight_step_mb = 1024\nforeground = [\"game.exe\"]\n",
        );
        assert_eq!(gpu.config.active_secs, 60);
        assert_eq!(gpu.config.light_start_mb, 4096);
        assert_eq!(gpu.config.light_step_mb, 1024);
        assert_eq!(gpu.config.foreground, ["game.exe"]);
    }

    #[test]
    fn a_complaint_sets_the_budget_the_lane_schedules_under() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), "");
        assert_eq!(
            gpu.complain(now()).unwrap(),
            6144,
            "8192 MB less one 2048 MB step"
        );
        assert!(gpu.light().unwrap().frozen);
        let cap = gpu.locked(|lane, _| lane.limits.cap).unwrap();
        assert_eq!(cap.map(|c| c.max), Some(6144));
    }

    #[test]
    fn config_reads_tenants_and_refuses_a_zero_width() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(
            dir.path(),
            "width = 2\nvram_mb = 24000\nkeep = [\"desktop\"]\n[gpu.tenants.llm]\nstart = \"s\"\nstop = \"t\"\nprocess = \"server\"\n",
        );
        assert_eq!(gpu.config.width, 2);
        assert_eq!(gpu.config.tenants["llm"].stop, "t");
        fs::write(dir.path().join("ferry.toml"), "[gpu]\nwidth = 0\n").unwrap();
        assert!(GpuConfig::load(dir.path()).is_err());
        fs::remove_file(dir.path().join("ferry.toml")).unwrap();
        assert_eq!(GpuConfig::load(dir.path()).unwrap().width, 1);
    }

    #[test]
    fn two_orders_and_a_run_are_granted_one_at_a_time_in_priority_order() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), "");
        // Two queued orders and one `ferry gpu run`, asked in the wrong order.
        gpu.enqueue(&ask("order-1", "order-1", 10), 1_000).unwrap();
        gpu.enqueue(&ask("run-1", "tool", 20), 1_001).unwrap();
        gpu.enqueue(&ask("order-2", "order-2", 0), 1_002).unwrap();
        let mut served = Vec::new();
        for _ in 0..3 {
            let actions = gpu.tick(1_010, |_| true).unwrap();
            assert!(actions.is_empty());
            let held = holder_ids(&gpu);
            assert_eq!(held.len(), 1, "one at a time: {held:?}");
            served.push(held[0].clone());
            gpu.release(&held[0]).unwrap();
        }
        assert_eq!(served, ["run-1", "order-1", "order-2"]);
    }

    #[test]
    fn a_lapsed_lease_is_taken_back_unless_the_holder_is_running() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), "");
        gpu.enqueue(&ask("quiet", "x", 1), 0).unwrap();
        gpu.tick(0, |_| true).unwrap();
        gpu.tick(30, |_| true).unwrap();
        assert_eq!(holder_ids(&gpu), ["quiet"]);
        gpu.tick(100_000_000_000, |_| true).unwrap();
        assert!(
            holder_ids(&gpu).is_empty(),
            "no process, lease lapsed: taken back"
        );
    }

    #[test]
    fn an_idle_tenant_is_stopped_after_its_idle_time_and_started_again_when_needed() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(
            dir.path(),
            "[gpu.tenants.llm]\nstart = \"start-llm\"\nstop = \"stop-llm\"\n",
        );
        let ran = std::cell::RefCell::new(Vec::<String>::new());
        let mut run = |c: &str| {
            ran.borrow_mut().push(c.to_string());
            true
        };
        gpu.enqueue(&ask("a", "llm", 1), 0).unwrap();
        let actions = gpu.tick(0, |_| true).unwrap();
        assert!(gpu.apply(&actions, &mut run).is_empty());
        gpu.with(|lane| lane.release("a", 10)).unwrap();
        assert!(gpu.tick(100, |_| true).unwrap().is_empty());
        let actions = gpu.tick(310, |_| true).unwrap();
        assert!(gpu.apply(&actions, &mut run).is_empty());
        assert_eq!(*ran.borrow(), ["start-llm", "stop-llm"]);
        gpu.enqueue(&ask("b", "llm", 1), 400).unwrap();
        let actions = gpu.tick(400, |_| true).unwrap();
        gpu.apply(&actions, &mut run);
        assert_eq!(*ran.borrow(), ["start-llm", "stop-llm", "start-llm"]);
    }

    #[test]
    fn a_tenant_that_fails_to_start_is_reported_and_tried_again() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), "[gpu.tenants.llm]\nstart = \"x\"\n");
        gpu.enqueue(&ask("a", "llm", 1), 0).unwrap();
        let actions = gpu.tick(0, |_| true).unwrap();
        let problems = gpu.apply(&actions, &mut |_| false);
        assert_eq!(problems, ["tenant 'llm' did not start"]);
        gpu.enqueue(&ask("b", "llm", 1), 1).unwrap();
        gpu.with(|lane| lane.release("a", 1)).unwrap();
        assert_eq!(
            gpu.tick(2, |_| true).unwrap(),
            [TenantAction::Start("llm".into())]
        );
    }

    #[test]
    fn bump_and_the_snapshot_work_through_the_shared_state() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), "");
        gpu.enqueue(&ask("a", "x", 9), 0).unwrap();
        gpu.enqueue(&ask("b", "x", 1), 0).unwrap();
        gpu.enqueue(&ask("c", "x", 1), 0).unwrap();
        assert!(gpu.bump("c", None).unwrap());
        assert!(!gpu.bump("nobody", None).unwrap());
        let (rows, _) = gpu.snapshot(10).unwrap();
        let order: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(order, ["c", "a", "b"]);
        assert_eq!(rows[0].position, Some(1));
    }

    #[test]
    fn acquire_waits_its_turn_and_a_hold_releases_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let gpu = gpu(dir.path(), "");
        let wait = Wait {
            poll: Duration::from_millis(10),
            ..Wait::default()
        };
        let id = gpu.acquire(&ask("first", "x", 1), &wait).unwrap();
        let hold = Hold::new(&gpu, id);
        let timed = Wait {
            timeout: Some(Duration::from_millis(100)),
            ..wait.clone()
        };
        let err = gpu.acquire(&ask("second", "x", 1), &timed).unwrap_err();
        assert!(err.to_string().contains("timed out"), "{err}");
        assert_eq!(holder_ids(&gpu), ["first"]);
        assert!(
            gpu.snapshot(now())
                .unwrap()
                .0
                .iter()
                .all(|r| r.id != "second")
        );
        drop(hold);
        assert!(gpu.acquire(&ask("third", "x", 1), &wait).is_ok());
    }

    #[test]
    fn smi_output_parses_and_memory_without_a_grant_is_reported() {
        let procs = parse_smi(
            "101, /usr/bin/model-server, 13000\n202, desktop-shell, 300\n303, job, 5000\n404, child-of-job, 100\nbad line\n",
        );
        assert_eq!(procs.len(), 4);
        let config = GpuConfig {
            keep: vec!["Desktop".into()],
            tenants: BTreeMap::from([(
                "llm".to_string(),
                Tenant {
                    process: "model-server".into(),
                    ..Tenant::default()
                },
            )]),
            ..GpuConfig::default()
        };
        let parent = |pid| (pid == 404).then_some(303);
        // 101 is a running tenant, 202 is kept, 303 holds a grant, 404 is under it.
        let held = unmanaged_holders(&config, &procs, &[303], &["llm".into()], &parent);
        assert!(held.is_empty(), "{held:?}");
        // The tenant is not up and nothing is granted: only the kept process is exempt.
        let held = unmanaged_holders(&config, &procs, &[], &[], &parent);
        let pids: Vec<u32> = held.iter().map(|p| p.pid).collect();
        assert_eq!(pids, [101, 303, 404]);
    }
}
