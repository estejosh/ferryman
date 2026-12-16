//! A worker that is already running takes up a project another machine of the fleet created,
//! on the next pass, with no restart (ADR 0030). The loop's own steps, run the way the loop
//! runs them, against a root and a fleet folder built in a temporary directory.

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::process::Command;

use ferryman_channel::ferry::Root;
use ferryman_channel::fleethome::{self as home, Advert, Facts, WorkerId};
use ferryman_channel::{AgentIdentity, AgentRoute, ProjectRoute};
use ferryman_ops::Progress;
use ferryman_ops::agent::AgentConfig;

use super::{
    Busy, Propagation, Reevaluate, reconcile_manifest, take_newly_approved, told_at_startup,
};

fn local_project(
    root: &Root,
    dir: &Path,
    id: &str,
    master: &AgentIdentity,
    worker: &AgentIdentity,
) {
    let workspace = dir.join(id);
    let attachment = workspace.join(".ferryman");
    let channel = root.comms_home(id);
    fs::create_dir_all(&attachment).unwrap();
    fs::create_dir_all(&channel).unwrap();
    let route = ProjectRoute {
        project_id: id.into(),
        workspace: workspace.clone(),
        attachment: attachment.clone(),
        communications: channel.clone(),
        shared_remote: format!("{id}-ferryman"),
        git_remote: String::new(),
        git_visibility: String::new(),
        agents: Vec::new(),
    };
    let entry = AgentRoute {
        name: master.name().into(),
        role: "operator".into(),
        capabilities: Vec::new(),
        public_key: Some(master.public_key_hex()),
        encryption_key: None,
    };
    ferryman_channel::register_agent(&route, &entry).unwrap();
    ferryman_channel::master::initialize_master(&route, master, master.name()).unwrap();
    fs::write(attachment.join("bridge.toml"), format!(
        "project = \"{id}\"\nworkspace = \"{}\"\nattachment = \"{}\"\ncommunications = \"{}\"\n",
        workspace.display(), attachment.display(), channel.display())).unwrap();
    root.adopt(id, &channel, Some(&workspace)).unwrap();
    ferryman_ops::fleet::enrol(
        root,
        worker.name(),
        "worker",
        &worker.public_key_hex(),
        master.name(),
        &mut |_, _| Ok(AgentIdentity::from_seed("josh", [7; 32])),
    );
}

#[test]
fn running_worker_picks_up_added_and_moved_projects_on_one_pass() {
    ferryman_channel::ferry::isolate_root_search_for_this_thread();
    let dir = tempfile::tempdir().unwrap();
    ferryman_channel::licensing::use_machine_state_dir_per_thread(dir.path().join("license"));
    let root = Root::create(&dir.path().join("ferry")).unwrap();
    let master = AgentIdentity::from_seed("josh", [7; 32]);
    let worker = AgentIdentity::from_seed("worker", [22; 32]);
    let home = dir.path().join("home/.ferryman");
    fs::create_dir_all(&home).unwrap();
    worker.seat_in(&home).unwrap();
    fs::write(
        AgentConfig::path(&home),
        "agent = \"worker\"\ncommand = \"claude\"\n",
    )
    .unwrap();
    let config = AgentConfig::load(&home).unwrap();
    local_project(&root, dir.path(), "old", &master, &worker);
    let (plan, identity) = ferryman_ops::fleet::plan_worker(&root, &home, &config).unwrap();
    let mut fleet = ferryman_ops::fleet::serve(plan, &identity, &config);
    assert_eq!(fleet.served.len(), 1);
    let mut locks = std::collections::BTreeMap::new();
    let route = &fleet.served[0].0;
    locks.insert(
        route.project_id.clone(),
        ferryman_ops::agent::WorkerLock::take(&route.attachment, "worker")
            .unwrap()
            .unwrap(),
    );
    let reevaluate = Reevaluate {
        root: root.clone(),
        home,
        config,
    };
    let mut told = told_at_startup(&reevaluate, &fleet);
    let said = Said::default();

    let moved = dir.path().join("moved");
    fs::rename(dir.path().join("old"), &moved).unwrap();
    let attachment = moved.join(".ferryman");
    let channel = root.comms_home("old");
    fs::write(
        attachment.join("bridge.toml"),
        format!(
            "project = \"old\"\nworkspace = \"{}\"\nattachment = \"{}\"\ncommunications = \"{}\"\n",
            moved.display(),
            attachment.display(),
            channel.display()
        ),
    )
    .unwrap();
    let mut manifest = root.read();
    manifest
        .projects
        .iter_mut()
        .find(|entry| entry.project_id == "old")
        .unwrap()
        .repo = Some(moved.clone());
    fs::write(root.manifest_path(), serde_json::to_vec(&manifest).unwrap()).unwrap();
    local_project(&root, dir.path(), "new", &master, &worker);
    reconcile_manifest(
        &reevaluate,
        (&mut fleet, &Busy::default()),
        &mut locks,
        None,
        &said,
    );
    take_newly_approved(&reevaluate, &mut fleet, &mut locks, &mut told, None, &said);
    assert_eq!(fleet.served.len(), 2, "{:?}", said.0.borrow());
    assert!(
        fleet
            .served
            .iter()
            .any(|(route, _)| route.project_id == "old" && route.workspace == moved)
    );
    assert!(
        fleet
            .served
            .iter()
            .any(|(route, _)| route.project_id == "new")
    );
    assert_eq!(locks.len(), 2);
    assert!(said.has("old moved") && said.has("now serving new"));

    fs::write(root.manifest_path(), b"invalid").unwrap();
    reconcile_manifest(
        &reevaluate,
        (&mut fleet, &Busy::default()),
        &mut locks,
        None,
        &said,
    );
    assert_eq!(fleet.served.len(), 2);
    manifest.projects.clear();
    fs::write(root.manifest_path(), serde_json::to_vec(&manifest).unwrap()).unwrap();
    reconcile_manifest(
        &reevaluate,
        (&mut fleet, &Busy::default()),
        &mut locks,
        None,
        &said,
    );
    assert!(fleet.served.is_empty() && locks.is_empty());
    assert!(said.has("removed from the manifest"));
}

/// Collects what the worker would say.
#[derive(Default)]
struct Said(RefCell<Vec<String>>);

impl Progress for Said {
    fn info(&self, message: &str) {
        self.0.borrow_mut().push(message.to_owned());
    }
    fn warn(&self, message: &str) {
        self.0.borrow_mut().push(format!("WARN {message}"));
    }
}

impl Said {
    fn has(&self, part: &str) -> bool {
        self.0.borrow().iter().any(|line| line.contains(part))
    }
}

fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "git {args:?}");
}

fn copy_fleet(from: &Root, to: &Root) {
    fn walk(src: &Path, dst: &Path) {
        for entry in fs::read_dir(src).into_iter().flatten().flatten() {
            let name = entry.file_name();
            if name == "local" {
                continue;
            }
            let path = entry.path();
            if path.is_dir() {
                fs::create_dir_all(dst.join(&name)).unwrap();
                walk(&path, &dst.join(&name));
            } else {
                fs::create_dir_all(dst).unwrap();
                fs::copy(&path, dst.join(&name)).unwrap();
            }
        }
    }
    walk(&from.fleet_dir(), &to.fleet_dir());
}

#[tokio::test]
async fn a_project_another_machine_made_is_served_by_the_running_worker_on_the_next_pass() {
    ferryman_channel::ferry::isolate_root_search_for_this_thread();
    ferryman_channel::licensing::use_machine_state_dir_per_thread(
        std::env::temp_dir().join(format!("ferryman-cli-pickup-{}", std::process::id())),
    );
    let dir = tempfile::tempdir().unwrap();
    let josh = AgentIdentity::from_seed("josh", [7u8; 32]);
    let far_machine = AgentIdentity::from_seed("far-ferry", [11u8; 32]);
    let far_worker = AgentIdentity::from_seed("far-worker", [12u8; 32]);
    let worker = AgentIdentity::from_seed("near-worker", [22u8; 32]);

    // far: the fleet's master made the fleet folder, admitted far, and a project
    // was made there.
    let b = Root::create(&dir.path().join("far").join("ferry")).unwrap();
    home::init(&b, &josh).unwrap();
    home::enrol(&b, &far_machine).unwrap();
    home::admit(&b, &josh, "far-ferry", "far").unwrap();
    let channel = b.comms_home("snifrig");
    fs::create_dir_all(&channel).unwrap();
    let workspace = dir.path().join("far").join("snifrig");
    fs::create_dir_all(&workspace).unwrap();
    git(&workspace, &["init", "-q", "-b", "main"]);
    let master_entry = AgentRoute {
        name: "josh".into(),
        role: "operator".into(),
        capabilities: Vec::new(),
        public_key: Some(josh.public_key_hex()),
        encryption_key: None,
    };
    let route = ProjectRoute {
        project_id: "snifrig".into(),
        workspace: workspace.clone(),
        attachment: workspace.join(".ferryman"),
        communications: channel.clone(),
        shared_remote: "snifrig-ferryman".into(),
        git_remote: String::new(),
        git_visibility: String::new(),
        agents: vec![master_entry.clone()],
    };
    ferryman_channel::register_agent(&route, &master_entry).unwrap();
    ferryman_channel::master::initialize_master(&route, &josh, "josh").unwrap();
    b.adopt("snifrig", &channel, Some(&workspace)).unwrap();
    // The remote far's clone came from, where near can reach it.
    let seed = dir.path().join("seed");
    fs::create_dir_all(&seed).unwrap();
    git(&seed, &["init", "-q", "-b", "main"]);
    fs::write(seed.join("README.md"), "hi").unwrap();
    git(&seed, &["add", "-A"]);
    git(&seed, &["commit", "-q", "-m", "first"]);
    let adverts = std::collections::BTreeMap::from([(
        "snifrig".to_owned(),
        Advert {
            git_remote: Some(seed.display().to_string()),
            master: Some("josh".into()),
        },
    )]);
    home::publish_directory_with(&b, "far", &far_machine, &adverts).unwrap();
    home::publish_machine(
        &b,
        "far",
        &far_machine,
        &Facts {
            version: "0.6.2".into(),
            worker: Some(WorkerId {
                name: far_worker.name().into(),
                public_key: far_worker.public_key_hex(),
            }),
            ..Facts::default()
        },
    )
    .unwrap();

    // near: the same fleet folder arrived by sync; its all-projects worker is running
    // and serves nothing yet.
    let g = Root::create(&dir.path().join("near").join("ferry")).unwrap();
    copy_fleet(&b, &g);
    let home_dir = dir.path().join("near").join("home").join(".ferryman");
    fs::create_dir_all(&home_dir).unwrap();
    worker.seat_in(&home_dir).unwrap();
    fs::write(
        AgentConfig::path(&home_dir),
        "agent = \"near-worker\"\ncommand = \"claude\"\nmax_parallel = \"2\"\n",
    )
    .unwrap();
    let config = AgentConfig::load(&home_dir).unwrap();
    let (plan, identity) = ferryman_ops::fleet::plan_worker(&g, &home_dir, &config).unwrap();
    let mut fleet = ferryman_ops::fleet::serve(plan, &identity, &config);
    assert!(fleet.served.is_empty());
    let reevaluate = Reevaluate {
        root: g.clone(),
        home: home_dir.clone(),
        config: config.clone(),
    };
    let mut told = told_at_startup(&reevaluate, &fleet);
    let mut locks = std::collections::BTreeMap::new();
    let mut propagation = Propagation::default();
    let said = Said::default();

    // One pass of the loop's own steps: the arrival is filed and cloned, then the re-plan
    // serves it. The worker is not restarted anywhere in this.
    ferryman_ops::fleet::refresh_rosters(&mut fleet.served);
    propagation.run(&reevaluate, &said).await;
    take_newly_approved(&reevaluate, &mut fleet, &mut locks, &mut told, None, &said);

    let served: Vec<&str> = fleet
        .served
        .iter()
        .map(|(route, _)| route.project_id.as_str())
        .collect();
    assert_eq!(served, vec!["snifrig"], "said: {:?}", said.0.borrow());
    assert_eq!(locks.len(), 1);
    assert!(said.has("snifrig arrived from far: filed, cloning"));
    assert!(said.has("now serving snifrig"));
    let entry = g.read().projects.into_iter().next().unwrap();
    assert_eq!(entry.repo, Some(g.managed_clone_of("snifrig")));
    assert!(g.managed_clone_of("snifrig").join("README.md").is_file());

    // A pass later there is nothing new to say, and nothing is done twice.
    let before = said.0.borrow().len();
    propagation.run(&reevaluate, &said).await;
    take_newly_approved(&reevaluate, &mut fleet, &mut locks, &mut told, None, &said);
    assert_eq!(fleet.served.len(), 1);
    assert_eq!(said.0.borrow().len(), before, "{:?}", said.0.borrow());
}

/// A project that appears after the worker started and is not open to it is SAID, once. It
/// used to be recorded without a word, so a project the worker was not serving looked like one
/// it had not noticed.
#[test]
fn a_project_that_appears_after_the_worker_started_and_is_not_open_yet_is_named_once() {
    ferryman_channel::ferry::isolate_root_search_for_this_thread();
    ferryman_channel::licensing::use_machine_state_dir_per_thread(
        std::env::temp_dir().join(format!("ferryman-cli-pickup-said-{}", std::process::id())),
    );
    let dir = tempfile::tempdir().unwrap();
    let root = Root::create(&dir.path().join("ferry")).unwrap();
    let worker = AgentIdentity::from_seed("w-worker", [22u8; 32]);
    let home_dir = dir.path().join("home").join(".ferryman");
    fs::create_dir_all(&home_dir).unwrap();
    worker.seat_in(&home_dir).unwrap();
    fs::write(
        AgentConfig::path(&home_dir),
        "agent = \"w-worker\"\ncommand = \"claude\"\nmax_parallel = \"2\"\n",
    )
    .unwrap();
    let config = AgentConfig::load(&home_dir).unwrap();
    let (plan, identity) = ferryman_ops::fleet::plan_worker(&root, &home_dir, &config).unwrap();
    let mut fleet = ferryman_ops::fleet::serve(plan, &identity, &config);
    let reevaluate = Reevaluate {
        root: root.clone(),
        home: home_dir,
        config,
    };
    let mut told = told_at_startup(&reevaluate, &fleet);
    assert!(told.is_empty());

    // A channel is filed with no checkout.
    let channel = root.comms_home("late");
    fs::create_dir_all(&channel).unwrap();
    root.adopt("late", &channel, None).unwrap();
    let said = Said::default();
    let mut locks = std::collections::BTreeMap::new();
    take_newly_approved(&reevaluate, &mut fleet, &mut locks, &mut told, None, &said);
    assert!(
        said.has("late: not serving yet - no checkout of late"),
        "{:?}",
        said.0.borrow()
    );
    take_newly_approved(&reevaluate, &mut fleet, &mut locks, &mut told, None, &said);
    assert_eq!(said.0.borrow().len(), 1, "once: {:?}", said.0.borrow());
}
