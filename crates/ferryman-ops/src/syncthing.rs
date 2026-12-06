//! Supervising the Ferryman-managed Syncthing instance.
//!
//! Ferryman can run its own Syncthing, separate from any the person already uses, so a
//! fleet's folders never mix with a household's. That instance has a known home
//! ([`ferryman_channel::syncthing_managed_home`]) and nothing else on the machine starts
//! it, so Ferryman has to: `ferry syncthing start`, `ferry doctor --fix`, and the agent
//! loop when it notices the process is gone.
//!
//! Stopping goes through Syncthing's own shutdown endpoint, never a kill: a kill in the
//! middle of an index write is how a folder ends up needing a rescan.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail};
use ferryman_channel::{SyncthingHealth, syncthing_health, syncthing_managed_home};

/// How long to wait for a freshly started Syncthing to answer its API.
const START_DEADLINE: Duration = Duration::from_secs(20);

/// Where the `syncthing` binary is, if anywhere.
///
/// PATH first. On Windows the winget install lands under the per-user WinGet packages
/// directory and never touches PATH, so that is searched too - the version in the
/// directory name changes on every update, so it is matched by prefix, newest last.
#[must_use]
pub fn find_binary() -> Option<PathBuf> {
    if let Some(found) = crate::doctor::find_on_path("syncthing") {
        return Some(found);
    }
    // The copy Ferryman installed for this user, which is on no PATH by design: it
    // belongs to Ferryman, not to the machine, and putting it on a system path would be
    // installing software on somebody's behalf in a place they did not agree to.
    if let Some(own) = ferryman_channel::licensing::machine_state_dir() {
        let binary = own.join("syncthing").join(if cfg!(windows) {
            "syncthing.exe"
        } else {
            "syncthing"
        });
        if binary.is_file() {
            return Some(binary);
        }
    }
    if cfg!(windows) {
        let mut found = Vec::new();
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let packages = Path::new(&local)
                .join("Microsoft")
                .join("WinGet")
                .join("Packages");
            if let Ok(entries) = std::fs::read_dir(packages) {
                for entry in entries.flatten() {
                    if !entry
                        .file_name()
                        .to_string_lossy()
                        .starts_with("Syncthing.Syncthing_")
                    {
                        continue;
                    }
                    if let Ok(inner) = std::fs::read_dir(entry.path()) {
                        for dir in inner.flatten() {
                            let exe = dir.path().join("syncthing.exe");
                            if exe.is_file() {
                                found.push(exe);
                            }
                        }
                    }
                }
            }
        }
        if let Ok(program_files) = std::env::var("ProgramFiles") {
            let exe = Path::new(&program_files)
                .join("Syncthing")
                .join("syncthing.exe");
            if exe.is_file() {
                found.push(exe);
            }
        }
        found.sort();
        return found.pop();
    }
    for candidate in ["/usr/local/bin/syncthing", "/opt/homebrew/bin/syncthing"] {
        let path = Path::new(candidate);
        if path.is_file() {
            return Some(path.to_path_buf());
        }
    }
    None
}

/// Install Syncthing where a package manager makes that one command, and find it again.
///
/// Windows: winget, which is on every supported Windows and needs no elevation for a
/// per-user install. macOS: Homebrew when present. Linux: too many package managers to
/// guess at, so it says which page to visit. Never silent: the command it runs is
/// printed, because a program installing another program should say so.
fn install_binary() -> Result<PathBuf> {
    let attempt: Option<(&str, Vec<&str>)> = if cfg!(windows) {
        Some((
            "winget",
            vec![
                "install",
                "--id",
                "Syncthing.Syncthing",
                "-e",
                "--silent",
                "--accept-package-agreements",
                "--accept-source-agreements",
            ],
        ))
    } else if cfg!(target_os = "macos") && crate::doctor::find_on_path("brew").is_some() {
        Some(("brew", vec!["install", "syncthing"]))
    } else if cfg!(target_os = "linux") {
        return install_linux_release();
    } else {
        None
    };
    let Some((program, args)) = attempt else {
        bail!(
            "Syncthing is not installed; get it from https://syncthing.net/downloads/ and \
             run this again"
        );
    };
    eprintln!("installing Syncthing: {program} {}", args.join(" "));
    let status = ferryman_channel::proc::command(program)
        .args(&args)
        .status()
        .with_context(|| format!("run {program}"))?;
    if !status.success() {
        bail!(
            "{program} did not install Syncthing; install it from https://syncthing.net/downloads/ and run this again"
        );
    }
    find_binary().context("Syncthing was installed but its binary was not found; open a new terminal and run this again")
}

/// Install Syncthing on Linux from its own published release, not a package manager.
///
/// # Why not a package manager
///
/// This used to bail on Linux with "too many package managers to guess at", which reads
/// as reasonable and is the wrong answer for the case that matters: an agent following
/// the install prompt, on the platform most of this software's users are on, with nobody
/// to hand the job to. Guessing between apt, dnf, pacman, apk and zypper is genuinely
/// unwise - and unnecessary, because Syncthing publishes static binaries for exactly this.
///
/// Installed for this user, under the same directory Ferryman already uses for its own
/// state. Nothing is elevated, nothing is put on a system path, and nothing outside this
/// user's own directories is touched.
fn install_linux_release() -> Result<PathBuf> {
    let arch = match std::env::consts::ARCH {
        "x86_64" => "amd64",
        "aarch64" => "arm64",
        "arm" => "arm",
        other => bail!(
            "no published Syncthing build for this architecture ({other}); install it from \
             https://syncthing.net/downloads/ and run this again"
        ),
    };
    let home = ferryman_channel::licensing::machine_state_dir()
        .context("no per-user directory to install Syncthing into")?;
    let into = home.join("syncthing");
    std::fs::create_dir_all(&into)?;

    // `latest` rather than a pinned version: this is somebody else's software and their
    // release feed is the authority on which build is current. The archive is fetched
    // over TLS from their own domain.
    let url = format!(
        "https://github.com/syncthing/syncthing/releases/latest/download/syncthing-linux-{arch}.tar.gz"
    );
    eprintln!("installing Syncthing for this user: {url}");
    let archive = into.join("syncthing.tar.gz");
    let fetched = ferryman_channel::proc::command("curl")
        .args(["-fsSL", "-o"])
        .arg(&archive)
        .arg(&url)
        .status();
    if !fetched.is_ok_and(|status| status.success()) {
        bail!(
            "could not download Syncthing from {url}; install it from \
             https://syncthing.net/downloads/ and run this again"
        );
    }
    // --strip-components=1 because the archive holds one versioned directory, and the
    // version changes with every release - so the path cannot be written down here.
    let unpacked = ferryman_channel::proc::command("tar")
        .args(["-xzf"])
        .arg(&archive)
        .args(["--strip-components=1", "-C"])
        .arg(&into)
        .status();
    let _ = std::fs::remove_file(&archive);
    if !unpacked.is_ok_and(|status| status.success()) {
        bail!("could not unpack Syncthing into {}", into.display());
    }
    let binary = into.join("syncthing");
    if !binary.is_file() {
        bail!(
            "the Syncthing archive did not contain the binary where expected ({})",
            binary.display()
        );
    }
    Ok(binary)
}

/// Whether the managed instance is answering right now.
#[must_use]
pub fn managed_running() -> bool {
    syncthing_health().is_ok_and(|h| h.managed)
}

/// Start the managed instance if it is not already answering, and wait until it is.
///
/// Creates the managed home on first run (`syncthing generate`), so a machine that has
/// never had one gets one with no default folder and its GUI on loopback. Returns the
/// health reading once the API answers.
pub fn start() -> Result<SyncthingHealth> {
    if let Ok(health) = syncthing_health()
        && health.managed
    {
        return Ok(health);
    }
    let Some(home) = syncthing_managed_home() else {
        bail!("cannot work out where the managed Syncthing should live on this platform");
    };
    let binary = match find_binary() {
        Some(binary) => binary,
        None => install_binary()?,
    };
    if !home.join("config.xml").is_file() {
        std::fs::create_dir_all(&home).with_context(|| format!("create {}", home.display()))?;
        // Syncthing 2.x `generate` takes only --home and the GUI credentials; port
        // probing (its default) picks free GUI and listen ports, which is what lets a
        // second instance coexist with a person's own Syncthing on the same machine.
        // The default folder it creates is removed after the first start, below.
        let generated = ferryman_channel::proc::command(&binary)
            .arg("generate")
            .arg("--home")
            .arg(&home)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .context("run syncthing generate")?;
        if !generated.status.success() {
            bail!(
                "syncthing generate failed: {}",
                String::from_utf8_lossy(&generated.stderr).trim()
            );
        }
    }
    spawn_detached(&binary, &home)?;
    let started = Instant::now();
    while started.elapsed() < START_DEADLINE {
        thread::sleep(Duration::from_millis(500));
        if let Ok(health) = syncthing_health()
            && health.managed
        {
            // A fresh `generate` seeds a "Default Folder" under the home directory. A
            // Ferryman-managed instance carries channels and nothing else.
            let _ = ferryman_channel::syncthing_remove_folder("default");
            return Ok(health);
        }
    }
    bail!(
        "started Syncthing from {} with home {} but it did not answer within {}s",
        binary.display(),
        home.display(),
        START_DEADLINE.as_secs()
    )
}

/// Ask the managed instance to shut down. Refuses to touch a Syncthing that is not the
/// managed one: that is the person's own, and Ferryman has no business stopping it.
pub fn stop() -> Result<()> {
    let health = syncthing_health().context("read Syncthing")?;
    if !health.managed {
        bail!(
            "the Syncthing answering at {} is not the Ferryman-managed one; not stopping it",
            health.api_base
        );
    }
    ferryman_channel::syncthing_shutdown()
}

/// Whether this machine has a managed Syncthing home (so there is something to supervise).
#[must_use]
pub fn managed_home_exists() -> bool {
    syncthing_managed_home().is_some_and(|home| home.join("config.xml").is_file())
}

/// The file the pid of a detached Syncthing is written to, in the managed home.
#[must_use]
pub fn pidfile(home: &Path) -> PathBuf {
    home.join("ferryman-syncthing.pid")
}

/// The pid recorded when Ferryman last started the managed instance detached, if it is
/// still running. A pidfile naming a dead process reads as `None`.
#[must_use]
pub fn recorded_pid() -> Option<u32> {
    let home = syncthing_managed_home()?;
    let pid = std::fs::read_to_string(pidfile(&home))
        .ok()?
        .trim()
        .parse::<u32>()
        .ok()?;
    crate::agent::process_alive(pid).then_some(pid)
}

fn serve_args(command: &mut Command, home: &Path) {
    command
        .arg("serve")
        .arg("--home")
        .arg(home)
        .arg("--no-browser")
        .arg("--no-restart");
}

/// Run the managed Syncthing in the foreground until it exits, for a service manager to
/// supervise (`ferry syncthing run`). The worker's service and this one are separate
/// processes under separate supervision, so stopping or restarting the worker never takes
/// the sync with it. Returns Syncthing's exit status.
pub fn run_foreground() -> Result<std::process::ExitStatus> {
    let Some(home) = syncthing_managed_home() else {
        bail!("cannot work out where the managed Syncthing should live on this platform");
    };
    let binary = match find_binary() {
        Some(binary) => binary,
        None => install_binary()?,
    };
    if !home.join("config.xml").is_file() {
        std::fs::create_dir_all(&home).with_context(|| format!("create {}", home.display()))?;
        let generated = ferryman_channel::proc::command(&binary)
            .arg("generate")
            .arg("--home")
            .arg(&home)
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .output()
            .context("run syncthing generate")?;
        if !generated.status.success() {
            bail!(
                "syncthing generate failed: {}",
                String::from_utf8_lossy(&generated.stderr).trim()
            );
        }
    }
    // Two Syncthings on one home fight over its lock and its database. If one was already
    // started detached (by `ferry syncthing start`, or by a worker before this service
    // existed), this one waits behind it and takes over only when it is gone.
    while managed_running() {
        thread::sleep(Duration::from_secs(10));
    }
    let mut command = ferryman_channel::proc::command(&binary);
    serve_args(&mut command, &home);
    command.stdin(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    let mut child = command
        .spawn()
        .with_context(|| format!("start {}", binary.display()))?;
    let _ = std::fs::write(pidfile(&home), child.id().to_string());
    child.wait().context("wait for syncthing")
}

/// Start Syncthing so that it outlives this process, and say how.
///
/// Three ways, in order. Under systemd, the unit's control group is killed with the unit,
/// and a plain detached child is in it: a restart of the worker took the sync down with it.
/// So when this process is a service, Syncthing is handed to the user manager as a unit of
/// its own (`systemd-run --user`), which nothing about the worker's lifetime touches. On
/// Windows a scheduled task runs in a job object that is closed when the task ends, which
/// also ends every process in it, so the child asks to break away from the job. Anywhere
/// else, or when those are refused, it is a detached process in its own group. The pid is
/// written to a pidfile in the managed home, so `ferry doctor` and `ferry syncthing stop`
/// can find it.
fn spawn_detached(binary: &Path, home: &Path) -> Result<()> {
    #[cfg(target_os = "linux")]
    if std::env::var_os("INVOCATION_ID").is_some() {
        // When `ferry fleet setup` gave Syncthing a unit of its own, that unit is its
        // supervisor: start it rather than make a second, competing one (a transient unit
        // may not even take the name of a unit file that exists).
        if std::env::var_os("HOME")
            .map(|home| {
                PathBuf::from(home)
                    .join(".config/systemd/user")
                    .join(crate::setup::SYNCTHING_UNIT)
            })
            .is_some_and(|file| file.is_file())
            && ferryman_channel::proc::command("systemctl")
                .args(["--user", "start", crate::setup::SYNCTHING_UNIT])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|status| status.success())
        {
            return Ok(());
        }
        let mut run = ferryman_channel::proc::command("systemd-run");
        run.args([
            "--user",
            "--collect",
            "--quiet",
            "--unit=ferryman-syncthing-detached",
            "-p",
            "Restart=on-failure",
            "--",
        ])
        .arg(binary);
        serve_args(&mut run, home);
        if run
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
        {
            return Ok(());
        }
    }
    // On Windows a child inherits every inheritable handle of this process, whatever its
    // own stdio is set to - including the pipe our caller reads our output from. A
    // detached Syncthing then holds that pipe open for as long as it runs, so
    // `ferry enable --json | jq`, `$(ferry enable --json)` and an agent's shell tool
    // never see end-of-output and hang. Std has no safe way to turn inheritance off, so
    // ask WMI to create it: a process WMI makes inherits nothing from us and is in no
    // job. Fall back to a plain spawn where WMI is unavailable.
    #[cfg(windows)]
    if let Some(pid) = spawn_via_wmi(binary, home) {
        let _ = std::fs::write(pidfile(home), pid.to_string());
        return Ok(());
    }
    let attempt = |breakaway: bool| -> std::io::Result<std::process::Child> {
        let mut command = ferryman_channel::proc::command(binary);
        serve_args(&mut command, home);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            // DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW: outlives the
            // ferry process that started it and never flashes a console. With
            // CREATE_BREAKAWAY_FROM_JOB it also leaves a scheduled task's job object.
            let mut flags = 0x0000_0008 | 0x0000_0200 | 0x0800_0000;
            if breakaway {
                flags |= 0x0100_0000;
            }
            command.creation_flags(flags);
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            // Its own process group, so a Ctrl-C to ferry does not take Syncthing with it.
            // `process_group` is the safe std API for this; this crate forbids unsafe, and a
            // raw setsid was what broke every non-Windows build of 0.5.8's first cut.
            command.process_group(0);
            let _ = breakaway;
        }
        command.spawn()
    };
    // A job that does not allow breakaway refuses the flag; the plain form still works.
    let child = attempt(true)
        .or_else(|_| attempt(false))
        .with_context(|| format!("start {}", binary.display()))?;
    let _ = std::fs::write(pidfile(home), child.id().to_string());
    Ok(())
}

/// Start `syncthing serve` through WMI (`Win32_Process.Create`) with a hidden window, and
/// return its pid. `None` when PowerShell or WMI refuses, so the caller can fall back.
#[cfg(windows)]
fn spawn_via_wmi(binary: &Path, home: &Path) -> Option<u32> {
    // The command line travels in an environment variable, so no path needs quoting
    // for PowerShell; only for the Windows command line itself.
    let line = format!(
        "\"{}\" serve --home \"{}\" --no-browser --no-restart",
        binary.display(),
        home.display()
    );
    let script = "$s = New-CimInstance -ClassName Win32_ProcessStartup -ClientOnly \
        -Property @{ShowWindow = [uint16]0}; \
        $r = Invoke-CimMethod -ClassName Win32_Process -MethodName Create \
        -Arguments @{CommandLine = $env:FERRYMAN_SPAWN_LINE; ProcessStartupInformation = $s}; \
        if ($r.ReturnValue -ne 0) { exit 1 }; $r.ProcessId";
    let out = ferryman_channel::proc::command("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .env("FERRYMAN_SPAWN_LINE", line)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

/// Whether the folder a workspace reads is the folder Syncthing syncs.
///
/// A machine can hold two copies of one channel: one Syncthing syncs, one a worker
/// reads. Every write then lands in the copy that never leaves, every order sent to
/// the machine lands in the copy nobody reads, and every reading on both machines says
/// healthy. It went unnoticed for three weeks on a two-machine fleet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelSync {
    /// Syncthing syncs exactly the folder this workspace reads.
    Synced,
    /// Syncthing could not be asked, or does not know this channel's folder.
    Unknown,
    /// Syncthing syncs a different folder under this channel's id.
    Split { syncs: PathBuf },
}

/// Ask Syncthing which folder it syncs for this channel and compare.
#[must_use]
pub fn channel_sync(route: &ferryman_channel::ProjectRoute) -> ChannelSync {
    match ferryman_channel::syncthing_channel_state(route) {
        Some(state) if !state.registered_path.is_empty() && !state.syncs(&route.communications) => {
            ChannelSync::Split {
                syncs: PathBuf::from(state.registered_path),
            }
        }
        Some(_) => ChannelSync::Synced,
        None => ChannelSync::Unknown,
    }
}

/// What [`repoint_channel`] did.
#[derive(Debug, Clone)]
pub struct Repointed {
    pub from: PathBuf,
    pub to: PathBuf,
    /// Files that existed only in the folder being left, now in the synced one.
    pub copied: usize,
}

/// Make a workspace read the folder Syncthing syncs.
///
/// Copy first, repoint second, and nothing else: files that exist only in `reads` are
/// copied into `syncs` (nothing is overwritten), then `bridge.toml` is pointed at
/// `syncs`. Syncthing is never touched and nothing is deleted, so no deletion can reach
/// another machine - the failure that makes the obvious fix, re-pointing Syncthing at
/// the other folder, dangerous. The folder being left stays on disk.
///
/// Refuses unless `syncs` carries Syncthing's `.stfolder` marker: a path Syncthing
/// merely remembers is not proof that anything there syncs.
pub fn repoint_channel(attachment: &Path, reads: &Path, syncs: &Path) -> Result<Repointed> {
    if !syncs.join(".stfolder").exists() {
        bail!(
            "Syncthing lists {} for this channel but it has no .stfolder marker, so it is \
             not a folder Syncthing is syncing; left as it is",
            syncs.display()
        );
    }
    let bridge = attachment.join("bridge.toml");
    if !bridge.is_file() {
        bail!("no {} to repoint", bridge.display());
    }
    let copied = if reads.is_dir() {
        copy_missing(reads, syncs)?
    } else {
        0
    };
    set_communications(&bridge, syncs)?;
    Ok(Repointed {
        from: reads.to_path_buf(),
        to: syncs.to_path_buf(),
        copied,
    })
}

/// Copy every file under `from` that `to` does not have. Never overwrites. Leaves out
/// what is local by nature: a nested `.git`, Syncthing's own markers and temporaries,
/// sync-conflict copies, and lock files.
fn copy_missing(from: &Path, to: &Path) -> Result<usize> {
    let mut copied = 0;
    for entry in std::fs::read_dir(from).with_context(|| format!("read {}", from.display()))? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".git"
            || name == ".stfolder"
            || name.starts_with("~syncthing~")
            || name.contains(".sync-conflict-")
            || name.ends_with(".lock")
            || name.ends_with(".tmp")
        {
            continue;
        }
        let target = to.join(&name);
        if entry.file_type()?.is_dir() {
            copied += copy_missing(&entry.path(), &target)?;
        } else if !target.exists() {
            std::fs::create_dir_all(to).with_context(|| format!("create {}", to.display()))?;
            std::fs::copy(entry.path(), &target)
                .with_context(|| format!("copy {}", entry.path().display()))?;
            copied += 1;
        }
    }
    Ok(copied)
}

/// Point `bridge.toml`'s `communications` at `channel`, a line at a time: these files
/// carry Windows paths written literally, which a TOML round trip would re-escape. The
/// previous file is kept beside it as `bridge.toml.before-repoint`.
fn set_communications(bridge: &Path, channel: &Path) -> Result<()> {
    let text =
        std::fs::read_to_string(bridge).with_context(|| format!("read {}", bridge.display()))?;
    std::fs::write(bridge.with_extension("toml.before-repoint"), &text)
        .with_context(|| format!("back up {}", bridge.display()))?;
    let line = format!("communications = \"{}\"", channel.display());
    let mut found = false;
    let mut lines: Vec<String> = text
        .lines()
        .map(|l| {
            if l.trim_start().starts_with("communications") && l.contains('=') {
                found = true;
                line.clone()
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(line);
    }
    let mut out = lines.join("\n");
    out.push('\n');
    std::fs::write(bridge, out).with_context(|| format!("write {}", bridge.display()))
}

#[cfg(test)]
mod repoint_tests {
    use super::*;

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    #[test]
    fn repointing_copies_what_is_missing_and_overwrites_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let attachment = dir.path().join("ws").join(".ferryman");
        let reads = attachment.join("ferryman");
        let syncs = dir.path().join("synced");
        std::fs::create_dir_all(syncs.join(".stfolder")).unwrap();
        write(
            &attachment.join("bridge.toml"),
            "project = \"p\"\ncommunications = \"old\"\n",
        );
        // Only on the unsynced side: must arrive.
        write(&reads.join("secrets").join("KEY.json"), "sealed");
        write(&reads.join("messages").join("m1.json"), "hello");
        // On both sides with different content: the synced copy wins.
        write(&reads.join("tasks").join("t").join("order.json"), "stale");
        write(&syncs.join("tasks").join("t").join("order.json"), "current");
        // Local by nature: must not travel.
        write(&reads.join(".git").join("HEAD"), "ref");
        write(
            &reads.join("ledger.x.sync-conflict-20260101-000000-ABC.jsonl"),
            "c",
        );
        write(&reads.join("runtime").join("locks").join("ledger.lock"), "");

        let done = repoint_channel(&attachment, &reads, &syncs).unwrap();
        assert_eq!(done.copied, 2);
        assert_eq!(
            std::fs::read_to_string(syncs.join("secrets").join("KEY.json")).unwrap(),
            "sealed"
        );
        assert_eq!(
            std::fs::read_to_string(syncs.join("tasks").join("t").join("order.json")).unwrap(),
            "current",
            "never overwrites the synced copy"
        );
        assert!(!syncs.join(".git").exists());
        assert!(
            !syncs
                .join("runtime")
                .join("locks")
                .join("ledger.lock")
                .exists()
        );
        assert!(
            reads.join("messages").join("m1.json").exists(),
            "nothing is deleted"
        );

        let bridge = std::fs::read_to_string(attachment.join("bridge.toml")).unwrap();
        assert!(bridge.contains(&format!("communications = \"{}\"", syncs.display())));
        assert!(bridge.contains("project = \"p\""), "other lines untouched");
        assert!(attachment.join("bridge.toml.before-repoint").is_file());

        // A second run has nothing left to do.
        assert_eq!(
            repoint_channel(&attachment, &reads, &syncs).unwrap().copied,
            0
        );
    }

    #[test]
    fn a_folder_without_the_syncthing_marker_is_not_trusted() {
        let dir = tempfile::tempdir().unwrap();
        let attachment = dir.path().join(".ferryman");
        write(
            &attachment.join("bridge.toml"),
            "communications = \"old\"\n",
        );
        let err = repoint_channel(
            &attachment,
            &attachment.join("ferryman"),
            &dir.path().join("elsewhere"),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains(".stfolder"), "{err}");
        let bridge = std::fs::read_to_string(attachment.join("bridge.toml")).unwrap();
        assert!(bridge.contains("communications = \"old\""), "left as it is");
    }

    #[test]
    fn a_bridge_without_a_communications_line_gets_one() {
        let dir = tempfile::tempdir().unwrap();
        let attachment = dir.path().join(".ferryman");
        let syncs = dir.path().join("synced");
        std::fs::create_dir_all(syncs.join(".stfolder")).unwrap();
        write(&attachment.join("bridge.toml"), "project = \"p\"\n");
        repoint_channel(&attachment, &attachment.join("ferryman"), &syncs).unwrap();
        let bridge = std::fs::read_to_string(attachment.join("bridge.toml")).unwrap();
        assert!(bridge.contains(&format!("communications = \"{}\"", syncs.display())));
    }
}

/// One thing `ferry lane cleanup` would do to Syncthing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CleanupStep {
    /// The folder belongs to a channel that no longer exists on this machine.
    RemoveFolder { id: String },
    /// A live channel is still shared with devices the operator retired.
    Unshare {
        id: String,
        path: String,
        devices: Vec<String>,
    },
}

/// Work out what to clean up. `folders` is what Syncthing has, `retired` the device ids to
/// drop. A folder whose path is gone is a channel that no longer exists here; a folder whose
/// path is still on disk is kept (archived and placed-by-hand channels count) and only has the
/// retired devices unshared. Only `<project>-ferryman` folders are judged; the fleet folder
/// never is.
#[must_use]
pub fn plan_cleanup(
    folders: &[ferryman_channel::SyncthingFolder],
    retired: &[String],
) -> Vec<CleanupStep> {
    let mut steps = Vec::new();
    for folder in folders {
        if !folder.id.ends_with("-ferryman")
            || folder.id == ferryman_channel::licensing::FLEET_FOLDER_ID
        {
            continue;
        }
        if !std::path::Path::new(&folder.path).exists() {
            steps.push(CleanupStep::RemoveFolder {
                id: folder.id.clone(),
            });
            continue;
        }
        let devices: Vec<String> = folder
            .devices
            .iter()
            .filter(|d| retired.contains(d))
            .cloned()
            .collect();
        if !devices.is_empty() {
            steps.push(CleanupStep::Unshare {
                id: folder.id.clone(),
                path: folder.path.clone(),
                devices,
            });
        }
    }
    steps
}

#[cfg(test)]
mod cleanup_tests {
    use super::*;
    use ferryman_channel::SyncthingFolder;

    fn folder(id: &str, path: &str, devices: &[&str]) -> SyncthingFolder {
        SyncthingFolder {
            id: id.into(),
            path: path.into(),
            devices: devices.iter().map(|d| (*d).into()).collect(),
        }
    }

    #[test]
    fn retired_devices_and_dead_channels_are_listed_and_the_rest_is_left() {
        let live = std::env::temp_dir().display().to_string();
        let gone = "/nonexistent/ferry/gone-ferryman";
        let folders = [
            folder("live-ferryman", &live, &["good", "phone"]),
            folder("gone-ferryman", gone, &["good"]),
            folder("ferryman-fleet", gone, &["phone"]),
            folder("photos", gone, &["phone"]),
        ];
        let plan = plan_cleanup(&folders, &["phone".to_owned()]);
        assert_eq!(
            plan,
            vec![
                CleanupStep::Unshare {
                    id: "live-ferryman".into(),
                    path: live,
                    devices: vec!["phone".into()],
                },
                CleanupStep::RemoveFolder {
                    id: "gone-ferryman".into()
                },
            ]
        );
    }
}
