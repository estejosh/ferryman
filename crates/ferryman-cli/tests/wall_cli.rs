//! The client wall, through the real `ferry` binary: one worker, two open projects and one
//! walled one. The engine writes down which process started it, where and when. The open
//! projects run beside each other in the worker; the walled one runs in a process of its own,
//! in its own folder, and nothing of it reaches the others.

use ferryman_channel::ferry::Root;
use ferryman_channel::{AgentIdentity, AgentRoute, Order, ProjectRoute};
use serde_json::json;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

/// What the engine runs: note the start, take a while, note the end, answer.
#[cfg(windows)]
fn engine(dir: &Path, log: &Path) -> (String, String) {
    let script = dir.join("engine.ps1");
    fs::write(
        &script,
        format!(
            "$prompt = Get-Content -Raw $args[0]\n\
             $log = '{}'\n\
             $up = (Get-CimInstance Win32_Process -Filter \"ProcessId=$PID\").ParentProcessId\n\
             $id = [regex]::Match($prompt, 'secret-of-[a-z-]+').Value\n\
             $others = [regex]::Matches($prompt, 'secret-of-[a-z-]+').Value | Sort-Object -Unique\n\
             $start = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()\n\
             Start-Sleep -Seconds 4\n\
             $end = [DateTimeOffset]::UtcNow.ToUnixTimeMilliseconds()\n\
             Set-Content \"$log\\$id.$PID\" \"$id|$up|$start|$end|$($others -join ',')|$pwd\"\n\
             'no changes made, nothing to change'\n",
            log.display()
        ),
    )
    .unwrap();
    (
        "powershell.exe".into(),
        format!(
            "[\"-NoProfile\",\"-ExecutionPolicy\",\"Bypass\",\"-File\",\"{}\",\"{{prompt_file}}\"]",
            script.display().to_string().replace('\\', "/")
        ),
    )
}

#[cfg(not(windows))]
fn engine(dir: &Path, log: &Path) -> (String, String) {
    let script = dir.join("engine.sh");
    fs::write(
        &script,
        format!(
            "ids=$(grep -o 'secret-of-[a-z-]*' \"$1\" | sort -u | paste -sd, -)\n\
             id=${{ids%%,*}}; now() {{ python3 -c 'import time;print(int(time.time()*1000))'; }}\n\
             start=$(now); sleep 4\n\
             echo \"$id|$PPID|$start|$(now)|$ids|$PWD\" > \"{}/$id.$$\"\n\
             echo 'no changes made, nothing to change'\n",
            log.display()
        ),
    )
    .unwrap();
    (
        "/bin/sh".into(),
        format!("[\"{}\",\"{{prompt_file}}\"]", script.display()),
    )
}

fn project(
    root: &Root,
    id: &str,
    boss: &AgentIdentity,
    worker: &AgentIdentity,
    orders: usize,
) -> PathBuf {
    let workspace = root.repos().join(id);
    let attachment = workspace.join(".ferryman");
    let channel = root.comms_home(id);
    fs::create_dir_all(&attachment).unwrap();
    fs::create_dir_all(&channel).unwrap();
    let mut route = ProjectRoute {
        project_id: id.into(),
        workspace: workspace.clone(),
        attachment: attachment.clone(),
        communications: channel.clone(),
        shared_remote: format!("{id}-ferryman"),
        git_remote: String::new(),
        git_visibility: String::new(),
        agents: Vec::new(),
    };
    for (who, role) in [(boss, "operator"), (worker, "worker")] {
        let entry = AgentRoute {
            name: who.name().into(),
            role: role.into(),
            capabilities: Vec::new(),
            public_key: Some(who.public_key_hex()),
            encryption_key: None,
        };
        ferryman_channel::register_agent(&route, &entry).unwrap();
        route.agents.push(entry);
    }
    ferryman_channel::master::initialize_master(&route, boss, boss.name()).unwrap();
    worker.seat_in(&attachment).unwrap();
    let path = |p: &Path| p.display().to_string().replace('\\', "/");
    fs::write(
        attachment.join("bridge.toml"),
        format!(
            "project = \"{id}\"\nworkspace = \"{}\"\nattachment = \"{}\"\ncommunications = \"{}\"\n",
            path(&workspace),
            path(&attachment),
            path(&channel)
        ),
    )
    .unwrap();
    root.adopt(id, &channel, Some(&workspace)).unwrap();
    for n in 1..=orders {
        let mut order: Order = serde_json::from_value(json!({
            "id": format!("{id}-{n}"),
            "project_id": id,
            "issued_by": boss.name(),
            "assigned_to": worker.name(),
            "created_at": "2026-12-16T00:00:00Z",
            "payload": { "task": format!("look at secret-of-{id}, part {n}") },
            "requires_review": false,
            "requires_approval": false,
            "needs": { "kind": "chore" },
        }))
        .unwrap();
        boss.sign_order(&mut order);
        ferryman_channel::issue_order(&route, &order).unwrap();
    }
    workspace
}

/// One test at a time: the machine's ferry root is one per process.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// One worker's world: two open projects with an order each, a walled one with two.
struct World {
    dir: tempfile::TempDir,
    root: Root,
    home: PathBuf,
    client: PathBuf,
}

fn world() -> World {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path().join("world");
    let (state, log) = (base.join("state"), base.join("log"));
    fs::create_dir_all(&state).unwrap();
    fs::create_dir_all(&log).unwrap();
    ferryman_channel::licensing::use_machine_state_dir_per_thread(state.clone());
    let root = Root::create_with_layout(&base.join("ferry"), 1).unwrap();
    let boss = AgentIdentity::from_seed("boss", [7; 32]);
    let worker = AgentIdentity::from_seed("worker", [9; 32]);
    let home = project(&root, "open-a", &boss, &worker, 1);
    project(&root, "open-b", &boss, &worker, 1);
    let client = project(&root, "client", &boss, &worker, 2);
    fs::write(
        root.comms_home("client")
            .join(ferryman_channel::wall::WALLED),
        "",
    )
    .unwrap();
    let (command, args) = engine(&base, &log);
    fs::write(
        home.join(".ferryman/agent.toml"),
        format!(
            "agent = \"worker\"\ncommand = \"{command}\"\nargs = {args}\nmax_parallel = \"4\"\n\
             pause_while_active = \"false\"\nmin_free_ram_mb = \"0\"\npoll_secs = \"1\"\n"
        ),
    )
    .unwrap();
    World {
        dir,
        root,
        home,
        client,
    }
}

impl World {
    fn base(&self) -> PathBuf {
        self.dir.path().join("world")
    }

    fn worker(&self, program: &Path) -> Command {
        let (base, state) = (self.base(), self.base().join("state"));
        let mut worker = Command::new(program);
        worker
            .args(["agent", "run", "--all-projects", "--allow-second-worker"])
            .arg("--workspace")
            .arg(&self.home)
            .current_dir(&self.home)
            .env("FERRYMAN_ROOT", &self.root.path)
            .env("FERRYMAN_STATE_DIR", &state)
            .env("LOCALAPPDATA", &state)
            .env("HOME", &base)
            .env("USERPROFILE", &base)
            .env("FERRYMAN_NO_AUTO_UPDATE", "1")
            .env("FERRYMAN_SUPERVISED", "task");
        worker
    }

    /// Each run the engine wrote down: project, parent process, start, end, names seen, folder.
    fn runs(&self) -> Vec<Vec<String>> {
        fs::read_dir(self.base().join("log"))
            .unwrap()
            .flatten()
            .filter_map(|e| fs::read_to_string(e.path()).ok())
            .map(|line| line.trim().split('|').map(str::to_string).collect())
            .filter(|run: &Vec<String>| run.len() == 6)
            .collect()
    }
}

/// An update put in place while orders run: they finish, then the worker stops to be started
/// again on the new build, and the walled project's process goes with it.
#[test]
fn a_new_build_is_taken_once_running_orders_finish() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let world = world();
    let program = world
        .base()
        .join(format!("ferry-copy{}", std::env::consts::EXE_SUFFIX));
    fs::copy(env!("CARGO_BIN_EXE_ferry"), &program).unwrap();
    let mut worker = world
        .worker(&program)
        .stdout(fs::File::create(world.base().join("out")).unwrap())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(120);
    let said = || fs::read_to_string(world.base().join("out")).unwrap();
    while !said().contains(": running ") {
        assert!(std::time::Instant::now() < until, "nothing ran: {}", said());
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    // The walled project is worked while its worker stays up, not only as it ends.
    while world.runs().iter().all(|run| run[0] != "secret-of-client") {
        assert!(
            std::time::Instant::now() < until,
            "the walled project was not worked: {}",
            said()
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    // The way each machine's updater does it: a running program is renamed away on Windows,
    // and replaced in one step elsewhere.
    let mut bytes = fs::read(&program).unwrap();
    bytes.push(0);
    let new = world.base().join("ferry-new");
    fs::write(&new, bytes).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&new, fs::metadata(&program).unwrap().permissions()).unwrap();
    #[cfg(windows)]
    fs::rename(&program, world.base().join("ferry-old")).unwrap();
    fs::rename(&new, &program).unwrap();

    while !said().contains("restarting after the update") {
        assert!(
            std::time::Instant::now() < until,
            "the worker never took the new build: {}",
            said()
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    if cfg!(windows) {
        let status = worker.wait().unwrap();
        assert_eq!(status.code(), Some(75), "stopped to be started again");
    } else {
        // It became the new build where it stands.
        let started = format!("restarting after the update: {}\n", program.display());
        assert!(said().contains(&started), "{}", said());
        worker.kill().unwrap();
        worker.wait().unwrap();
    }
    // The walled project's process ends by itself: its lock can be taken again.
    while ferryman_ops::agent::WorkerLock::take(&world.client.join(".ferryman"), "worker")
        .unwrap()
        .is_none()
    {
        assert!(
            std::time::Instant::now() < until,
            "the walled project's process stayed behind"
        );
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    for project in ["open-a", "open-b", "client"] {
        let claimed = fs::read_dir(world.root.comms_home(project).join("tasks"))
            .unwrap()
            .flatten()
            .filter(|task| {
                let has = |what: &str| {
                    fs::read_dir(task.path())
                        .unwrap()
                        .flatten()
                        .any(|f| f.file_name().to_string_lossy().starts_with(what))
                };
                has("claim") && !has("result")
            })
            .count();
        assert_eq!(claimed, 0, "{project}: an order was cut off");
    }
}

#[test]
fn a_walled_project_runs_in_its_own_process_and_open_ones_run_side_by_side() {
    let _alone = ALONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let world = world();
    let child = world
        .worker(Path::new(env!("CARGO_BIN_EXE_ferry")))
        .arg("--once")
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let main = child.id();
    let out = child.wait_with_output().unwrap();
    let said = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let runs = world.runs();
    let of = |id: &str| -> Vec<&Vec<String>> {
        runs.iter()
            .filter(|run| run[0] == format!("secret-of-{id}"))
            .collect()
    };
    let (a, b, walled) = (of("open-a"), of("open-b"), of("client"));
    assert_eq!((a.len(), b.len()), (1, 1), "{runs:?}\n{said}");
    assert!(
        !walled.is_empty(),
        "the walled project is worked too: {runs:?}\n{said}"
    );
    let time = |run: &[String], at: usize| run[at].parse::<u64>().unwrap();
    assert!(
        time(a[0], 2) < time(b[0], 3) && time(b[0], 2) < time(a[0], 3),
        "one open project waited for the other: {runs:?}\n{said}"
    );
    for open in [a[0], b[0]] {
        assert_eq!(open[1], main.to_string(), "the worker itself runs these");
    }
    for run in &walled {
        assert_ne!(
            run[1],
            main.to_string(),
            "run by the shared worker: {run:?}"
        );
        assert_eq!(run[1], walled[0][1], "one process for the project");
        let folder = world
            .client
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(run[5].contains(&folder), "{run:?}");
    }
    for (n, one) in walled.iter().enumerate() {
        for two in &walled[n + 1..] {
            assert!(
                time(one, 3) <= time(two, 2) || time(two, 3) <= time(one, 2),
                "a walled project runs one order at a time: {runs:?}"
            );
        }
    }
    // Each prompt names its own project's secret and no other's.
    for run in &runs {
        assert_eq!(run[4], run[0], "another project's words were in the prompt");
    }
}
