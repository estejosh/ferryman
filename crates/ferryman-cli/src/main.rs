#![forbid(unsafe_code)]
mod adversary;
mod choices;
mod enginepolicy;
mod fleethome;
mod fleetsetup;
mod focus;
mod gaterun;
mod gitanchor;
mod gpu;
mod hive;
mod intake;
mod lane;
mod lanes;
mod license;
mod licensor;
mod mail;
mod mcp;
mod mcp_agent;
mod mcp_client;
mod mcp_http;
mod mcp_oauth;
mod mcp_setup;
mod notify;
mod projectpath;
mod restart;
mod review;
mod route;
mod suggest;
mod telegram;
mod tgmap;
mod tgv2;
mod update;

use ferryman_ops::Progress;
use ferryman_ops::agent;
use ferryman_ops::enable;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};

/// What `ferry --version` reports: the crate version plus the commit it was built from.
///
/// The version alone was not enough, and an outside upgrade report proved it: `0.3.1` before a
/// day of changes and `0.3.1` after, so the one check the upgrade instructions asked for could
/// not distinguish the builds. Machines here build from `main`, so two builds days apart share
/// a version legitimately. The commit makes "did that machine get the new build?" answerable
/// at any moment rather than only just after a tag. See `build.rs`.
const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), env!("FERRYMAN_BUILD"));

#[derive(Parser, Clone)]
#[command(version = VERSION, about = "Private coordination for a fleet of AI agents")]
struct Cli {
    #[arg(long, default_value = "http://127.0.0.1:8787")]
    endpoint: String,
    /// Required only by commands that talk to a server. The `channel` commands read
    /// and write the synced folder directly and never need one.
    #[arg(long, env = "FERRYMAN_TOKEN")]
    token: Option<String>,
    #[arg(long, env = "FERRYMAN_MEMORY_TOKEN")]
    memory_token: Option<String>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand, Debug, Clone)]
enum RelayCommand {
    /// Serve the relay. Put it behind a TLS proxy (caddy on ferryvps); it binds where told.
    Serve {
        /// Where the blobs and the accepted key list are kept.
        #[arg(long)]
        dir: PathBuf,
        /// Address to listen on.
        #[arg(long, default_value = "127.0.0.1:7880")]
        listen: std::net::SocketAddr,
        /// The master's name: only key lists they sign are accepted.
        #[arg(long)]
        master: String,
        /// The master's operator public key (Ed25519, hex).
        #[arg(long = "master-key")]
        master_key: String,
    },
    /// A home machine's side: push the key list, seal the open asks to the phone, and file
    /// the phone's answers in their channels.
    Sync {
        /// The relay's address.
        #[arg(long, default_value = ferryman_server::relay_sync::DEFAULT_URL)]
        url: String,
        /// Keep going, one run every this many seconds; without it, run once.
        #[arg(long)]
        every: Option<u64>,
    },
}

#[derive(Subcommand, Debug, Clone)]
enum CustodyCommand {
    /// File a custody card in the fleet home. Signs nothing with the master's key.
    Ask {
        #[command(subcommand)]
        what: CustodyAsk,
    },
    /// Whether this PC keeps the master's key, and the last things it signed.
    Status,
}

#[derive(Subcommand, Debug, Clone)]
enum CustodyAsk {
    /// "Set up <project> under you": master, the fleet's workers, the phone.
    Setup { project: String },
    /// "Let <machine> also carry your questions and answers to your phone". Run it on
    /// that machine: it signs its own relay keys beside the card.
    RelayHome { machine: String },
}

/// Carrying one human identity between the machines that person works from.
#[derive(Subcommand, Clone)]
enum Operator {
    /// Create an operator identity on this machine.
    ///
    /// The person types their own password, here, at their own terminal. An agent
    /// driving this never sees it - which is why the password is prompted for rather
    /// than passed as an argument, where it would sit in shell history and in the
    /// process list for anyone on the machine to read.
    Create {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The operator name, e.g. your handle or the person's first name.
        #[arg(long, value_parser = agent_name)]
        name: String,
        /// Make this operator THIS project's, rather than the machine's. The right
        /// choice when the person operates one project here and not the others.
        #[arg(long)]
        this_project_only: bool,
    },
    /// Write your sealed identity to a file, to carry to another machine.
    ///
    /// The file is encrypted with your password. Moving it is not moving a key: without
    /// the password it is a password-cracking problem, not an identity. That is exactly
    /// why an operator does not need a separate identity per machine the way an agent
    /// does - and why a machine key, which is NOT sealed, has no equivalent command.
    Export {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Your operator name.
        #[arg(long, value_parser = agent_name)]
        name: String,
        /// Where to write it. Defaults to <name>.ferryman-operator here.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Install a sealed identity exported from another machine.
    ///
    /// Installed for the whole machine, so one import makes you yourself in every
    /// project here rather than only the one you happened to be standing in.
    Import {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The file written by `ferry operator export`.
        #[arg(long)]
        file: PathBuf,
        /// Give THIS project a different operator from the rest of the machine - a
        /// client's repository approved by that client's account, say. Rare, and
        /// deliberately not the default.
        #[arg(long)]
        this_project_only: bool,
    },
    /// Which operator identities this machine can sign as.
    List {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}

/// One machine's operator identity, derived from its seed (ADR 0016).
///
/// The seed is created by `ferry enable` on first run and shown once as a recovery
/// phrase. These two commands are the rest of that story: `show` prints the one
/// fingerprint a person verifies out of band, and `recover` brings the seed back from
/// the phrase onto a new machine.
#[derive(Subcommand, Clone)]
enum Identity {
    /// Print this machine's operator fingerprint and which agent identities derive
    /// from the seed.
    Show,
    /// Restore this machine's operator seed from its recovery phrase.
    Recover {
        /// Replace an existing seed, keeping the old one beside it as a `.bak`.
        /// Without this, `recover` asks before replacing a seed that is already
        /// present - and the phrase is always read and checked first either way, so
        /// a typo can never cost this machine the identity it has.
        #[arg(long)]
        force: bool,
    },
}

#[derive(Subcommand, Clone)]
enum Command {
    /// Point a project at Ferryman. Run it once, in the project directory.
    ///
    /// Idempotent: it never overwrites a config you have edited, so re-running it after
    /// a version bump is safe and is the intended way to repair a half-finished setup.
    Enable {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Project id. Defaults to the directory's name.
        #[arg(long)]
        project: Option<String>,
        /// This agent's name. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Name this as an unattended worker: `ichabod-<machine>-<engine>`.
        ///
        /// An agent with a human in the conversation and the same machine's agent running
        /// alone at three in the morning are two actors. Both are machines and both sign
        /// with machine keys - the difference is whether anyone was there, which is a
        /// question a ledger has to be able to answer. So the unattended one takes its
        /// own name, and the machine's plain name keeps meaning the supervised one.
        ///
        /// Generated rather than typed, because typing it is how a convention drifts.
        #[arg(long, conflicts_with = "agent")]
        headless: bool,
        /// What to call the engine in a headless name. Defaults to the CLI being run.
        ///
        /// Worth setting to what is actually running - `deepseek` rather than `cline` -
        /// because that is what the name is for. Changing it later changes the worker's
        /// identity, and its past work stays attributed to the old one.
        #[arg(long, requires = "headless")]
        engine: Option<String>,
        /// Contact email for this deployment. Free production use is conditioned on
        /// registering one (LICENSE section 3). Nothing about your code or your work is
        /// ever sent - see PRIVACY.md.
        ///
        /// Asked for at a terminal when it is not given. It was a required argument, and
        /// the first command in this repository's own AGENTS.md omitted it, so the first
        /// thing a stranger following our instructions saw was `error: the following
        /// required arguments were not provided`, exit code 2, nothing created and no
        /// explanation. The problem was never which flag: it was that the page written
        /// for the reader who has nobody to ask was wrong, in the first thirty seconds,
        /// before Ferryman had shown them anything it does well.
        #[arg(long, env = "FERRYMAN_EMAIL")]
        email: Option<String>,
        /// What this agent is here to do. Shown to every other machine in the roster.
        #[arg(long, default_value = "worker")]
        role: String,
        /// The agent CLI that does the work.
        #[arg(long, default_value = "claude")]
        command: String,
        /// How much authority a reviewing agent has: auto, confirm or off.
        ///
        /// Defaults to `confirm`, which is the cautious end. Ferryman does not decide
        /// how much you trust a model to approve work unsupervised.
        #[arg(long, default_value = "confirm")]
        review: String,
        /// Do not touch the local Syncthing. By default `enable` registers the channel
        /// folder and shares it with the devices Syncthing already trusts, because that
        /// step is otherwise a trip through a web UI that an agent cannot make.
        #[arg(long)]
        no_syncthing: bool,
        /// Share the channel folder with only these Syncthing device ids, instead of
        /// every device Syncthing already trusts. Repeatable. Use this when one project
        /// should reach one person and not the whole fleet.
        #[arg(long)]
        share_with: Vec<String>,
        /// Become this project's master. Ask the user first; this is an explicit choice.
        #[arg(long)]
        master: bool,
        /// Container image to sandbox the agent CLI in; empty runs it bare.
        /// Overhead: ~10-50 MB + 1-2s per task on Linux; ~1-2 GB VM on macOS/Windows.
        #[arg(long)]
        sandbox: Option<String>,
        /// Run each task in its own git worktree when the workspace is a git repo.
        #[arg(long)]
        worktree: bool,
        /// Emit one JSON object describing the result, for a caller that is a program.
        #[arg(long)]
        json: bool,
        /// Also set up the web dashboard. Interactively, `enable` asks for the
        /// operator name and password here (typed privately, never echoed). An
        /// agent (`--json`) never sees or handles the password: it reports that
        /// a human should run `ferry dashboard` and create the operator in the
        /// browser instead.
        #[arg(long)]
        dashboard: bool,
        /// The dashboard operator's username. Used by the interactive prompt.
        #[arg(long)]
        dashboard_operator: Option<String>,
        /// This machine is joining a channel that exists elsewhere; never declare a
        /// master here. Set by `ferry team invite accept`.
        #[arg(long, hide = true)]
        joining: bool,
        /// Make a new channel even if the ferry root already files this project with a
        /// different one, or Syncthing already syncs the project's folder somewhere else.
        ///
        /// Without it, `enable` in a clone that has no `.ferryman/bridge.toml` of a project
        /// the root already knows refuses, and points at `ferry root attach`: a second,
        /// empty channel would take over the project's Syncthing folder (it is deleted and
        /// made again at the new path) and enrol this identity where nobody reads.
        #[arg(long)]
        force_new_channel: bool,
        /// Create the key and the config, and make the identity a member nowhere: no
        /// roster entry and no master declaration. The master's `ferry team approve
        /// <name> --all` is what enrols it.
        #[arg(long, conflicts_with = "master")]
        no_enrol: bool,
        /// Put the channel here instead of in the ferry root's layout. The layout is what
        /// Ferryman does when nobody decides; a path given here is recorded as a custom
        /// placement and respected: never moved, never assumed to be under projects/<id>.
        #[arg(long)]
        channel: Option<PathBuf>,
        /// The repository to record for this project (custom placement).
        #[arg(long)]
        repo: Option<PathBuf>,
        /// Where hand-ins are written and synced (custom placement). It must stay outside
        /// the channel for the access levels to be enforced.
        #[arg(long)]
        handins: Option<PathBuf>,
        /// The project-scoped .env (custom placement). Never synced.
        #[arg(long)]
        env: Option<PathBuf>,
        /// Where this project keeps its own data (a database, a model, a dataset). Machine-local:
        /// recorded in the ferry root, never synced, and refused if it sits inside a synced folder.
        /// Without it the place is `projects/<id>/data`.
        #[arg(long)]
        data: Option<PathBuf>,
    },
    /// Check whether this machine is ready to run a task, before one fails.
    ///
    /// Reads only: the channel, `agent.toml`, the signing key's presence, the
    /// roster, whether the engine resolves on PATH, and whether Syncthing
    /// answers. Never prints credential contents. Every failing check states
    /// its remedy, because the CLI knows the answer and should not make you
    /// discover it. Exit code 0 when every required check passes.
    Doctor {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Emit one JSON object instead of prose.
        #[arg(long)]
        json: bool,
        /// Repair what can be repaired without asking: today, start the managed
        /// Syncthing when it is configured but not running.
        #[arg(long)]
        fix: bool,
        /// Check this machine's layout instead of one project: `comms/`, `repos/` and
        /// `work/` exist, every live project has its own clone attached, exactly one
        /// worker runs, it is a service, and no worker lock names a dead process. With
        /// `--fix`: make the folders, run `repos sync` and move dead locks aside (renamed,
        /// never deleted). Nothing is signed.
        #[arg(long)]
        layout: bool,
    },
    /// Hand finished work in, and (as the head) review and push it.
    ///
    /// A worker does not push. It hands its commits in as a signed patch in the synced
    /// work folder; the head checks the signature, applies the patch in its own checkout
    /// and pushes. The worker stays the author. See docs/adr/0023.
    Work {
        #[command(subcommand)]
        command: WorkCommand,
    },
    /// People on this project: invite one with a code, accept a code on a new machine.
    Team {
        #[command(subcommand)]
        command: TeamCommand,
    },
    /// What each agent may do in a project: Worker, Member or Orchestrator.
    ///
    /// A level is a grant the project's master signs into the channel, never a local
    /// setting; every machine checks the signature. Worker reads the channel and writes
    /// only to its own hand-ins folder. Member reads and writes the channel. Orchestrator
    /// is a Member who may also load write credentials from the root's secrets/. An agent
    /// with no grant is a Member, and the named head and the master are Orchestrators.
    Access {
        #[command(subcommand)]
        command: AccessCommand,
    },
    /// A seat: one identity, key and charter for one chat session (an AI app) on one
    /// project, so its orders are its own and no worker takes them. `create` makes it;
    /// `approve` is the master's one tap. The MCP connector signs as the seat
    /// (`ferry mcp serve --as <alias>`), and the CLI with `--as <alias>`.
    Seat {
        #[command(subcommand)]
        command: SeatCommand,
    },
    /// The Syncthing that Ferryman runs for itself: start it, stop it, see it.
    ///
    /// Separate from any Syncthing you already use for your own files. Its home is
    /// `%LOCALAPPDATA%\SyncthingFerry` on Windows and `~/.local/state/ferryman/syncthing`
    /// elsewhere. `stop` refuses to touch a Syncthing that is not this one.
    Syncthing {
        #[command(subcommand)]
        action: ManagedSyncthingAction,
    },
    /// The transports a channel travels by, beside Syncthing. `ferry lane iroh init` makes
    /// this machine's iroh key and publishes it into every channel its worker serves;
    /// `ferry lane iroh status` says whether the relay lets us in and who has synced.
    /// See docs/IROH_LANE.md.
    Lane {
        #[command(subcommand)]
        command: lane::LaneCommand,
    },
    /// Lanes: several agents, one repository. Each lane is its own worktree and branch
    /// (`<repo>/.lanes/<lane>`, `lane/<lane>`) with paths it owns, a pre-commit hook that
    /// refuses what another lane owns, and one serialized, rebasing way onto main.
    /// (`ferry lane iroh` is the transport lane, a different thing.) See docs/LANES.md.
    Lanes {
        #[command(subcommand)]
        command: lanes::LanesCommand,
    },
    /// Shared counters: decision numbers and asset ids that two agents never both take.
    /// `ferry counter next <name>` prints the number. See docs/LANES.md.
    Counter {
        #[command(subcommand)]
        command: lanes::CounterCommand,
    },
    /// Break-glass: a live terminal on one of your own machines, from anywhere, while a
    /// person on that machine keeps it open.
    ///
    /// For when the channel itself is what broke. Nothing runs or listens until
    /// `open`; every join is approved by the person on the machine being rescued; it
    /// ends when they close it or at the time limit. See docs/RESCUE.md.
    Rescue {
        #[command(subcommand)]
        action: RescueAction,
    },
    /// Notice when this machine stops doing its job, fix what is safe to fix, and report.
    ///
    /// Checks Syncthing, every channel's sync, the worker services and every engine (with
    /// a real one-token request). A local decision model (Ollama's `nimble`) picks from a
    /// fixed list of actions, each checked against the facts; without one, rules decide.
    /// Reports go to the fleet folder, so every machine sees every machine's state.
    Watchdog {
        /// Run once and exit, instead of every `--every` seconds.
        #[arg(long)]
        once: bool,
        #[arg(long, default_value_t = 300)]
        every: u64,
        /// The folder of channel workspaces to watch. Defaults to the ferry root's comms.
        #[arg(long)]
        comms: Option<PathBuf>,
        /// The Ollama decision model. `none` decides by rules alone.
        #[arg(long, default_value = "nimble")]
        decide: String,
        /// A local model that writes a plain-English explanation when something is wrong.
        #[arg(long)]
        explain: Option<String>,
        #[arg(long, default_value = "http://127.0.0.1:11434")]
        ollama: String,
        /// Report what it would do, and do nothing.
        #[arg(long)]
        dry_run: bool,
        /// Print every machine's latest report and exit.
        #[arg(long)]
        show: bool,
    },
    /// Stop this machine taking on new work, until you resume it.
    ///
    /// Affects every project on this computer, not just this one, because "stop working
    /// on this machine" is the thing people mean. Work already running is left alone.
    Pause {
        /// Why, shown wherever the pause is reported.
        #[arg(long)]
        reason: Option<String>,
    },
    /// Start taking work again after `ferry pause`.
    Resume,
    /// What this machine's worker has been doing.
    ///
    /// The local diagnostic record - attempts, errors, and the reasons the loop declined
    /// to claim. `ferry channel log` is the other half: what the *fleet* did, signed.
    /// This one never leaves the machine, because it carries local paths and whatever
    /// the agent CLI printed.
    Log {
        #[arg(long, default_value_t = 40)]
        lines: usize,
    },
    /// A report you can paste into an issue while soak-testing.
    ///
    /// Counts, category labels and the build string. No file paths, task text, prompts,
    /// results, agent output or credentials - the report is assembled out of values whose
    /// type cannot carry them, rather than filtered afterwards.
    ///
    /// Nothing is sent unless you pass `--send`. It prints, and you decide.
    Soak {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Print JSON instead of markdown, for scripting.
        #[arg(long)]
        json: bool,
        /// Also write the report here, for attaching to an issue.
        #[arg(long)]
        out: Option<PathBuf>,
        /// Send the report to the soak endpoint. Off by default, and per invocation:
        /// there is no setting that makes this happen on its own.
        #[arg(long)]
        send: bool,
        /// Print exactly what `--send` would transmit, and send nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Your own identity, as a person rather than a machine.
    ///
    /// An agent's key belongs to the machine it runs on. Yours belongs to you, and you
    /// work from more than one machine - so it is sealed under your password and can be
    /// carried, which a machine key deliberately cannot be.
    Operator {
        #[command(subcommand)]
        command: Operator,
    },
    /// Your machine's operator identity: the one fingerprint, and recovery from the
    /// phrase (ADR 0016).
    Identity {
        #[command(subcommand)]
        command: Identity,
    },
    /// Run the agentic loop: pick work up, do it, and judge what comes back.
    Agent {
        #[command(subcommand)]
        command: Agent,
    },
    /// Benchmark the engines in bench.json against each other, and record the
    /// results in the learning database.
    Bench {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Seconds per engine-task run before it is killed.
        #[arg(long, default_value_t = 300)]
        timeout_secs: u64,
    },
    /// Estimate spend: published per-engine rates, a single prompt's cost, or
    /// this project's recorded usage. Prices are list prices, computed offline.
    Cost {
        #[command(subcommand)]
        command: Cost,
    },
    /// Which engine works on which machine right now.
    ///
    /// Read from every channel's signed engines files, which each worker rewrites as
    /// its engines are probed: tier, how each is paid, and whether it is up, down, or
    /// out of credit until when. Never shows a credential. Then the engine policy each
    /// project runs under: which engines do its background work in which order, and
    /// which are blocked and why.
    ///
    /// `ferry engines policy` shows, recommends, accepts and sets that policy.
    #[command(args_conflicts_with_subcommands = true)]
    Engines {
        #[command(flatten)]
        at: Targets,
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
        #[command(subcommand)]
        command: Option<EnginesCommand>,
    },
    /// The weekly improvement loop: gather evidence, plan improvements as orders,
    /// review what was built, and report the week. Nothing is ever merged.
    Improve {
        #[command(subcommand)]
        command: ImproveCommand,
    },
    /// Which projects the swarm is spending itself on right now: the master's signed
    /// tier per project (focus, normal, background, paused), with an optional expiry.
    /// Focus projects get most of the weekly improve budget and the first claim on
    /// workers; background a trickle; paused and archived none of the swarm's own work.
    ///
    /// `ferry focus suggest` shows what the fleet's own signals say, signing nothing.
    /// The record travels in the `ferryman` channel, so every machine follows it; the
    /// dashboard (Focus) and Telegram (Focus) change it too.
    Focus {
        #[command(subcommand)]
        command: focus::FocusCommand,
    },
    /// The head's queue across every project: what waits for a verdict (`queue`), closing
    /// the stale and the hopeless by rule (`sweep`), and a five-line read of one result
    /// (`summarize`). See docs/REVIEW.md.
    Review {
        #[command(subcommand)]
        command: review::ReviewCommand,
    },
    /// Send a project's owner a suggestion, as a person or as their agent. The owner opens a
    /// public GitHub inbox with `ferry suggestions open`; you join it with the invite from
    /// their README (`ferry suggest join`), agree to their terms, then `ferry suggest new`.
    /// Your suggestion is signed with your own key and posted with your own GitHub
    /// credentials; nothing of the owner's private channel is involved.
    Suggest {
        /// Which joined project, when you have joined more than one.
        #[arg(long, global = true)]
        project: Option<String>,
        #[command(subcommand)]
        command: suggest::SuggestCommand,
    },
    /// Take suggestions from outsiders and their agents, as the project's master: open an
    /// inbox under your own terms, see what triage made of each suggestion, and accept,
    /// decline or ask. Accepting makes a normal signed order; nothing is built until you do.
    Suggestions {
        /// Which project, when not run inside its folder.
        #[arg(long, global = true)]
        project: Option<String>,
        #[command(subcommand)]
        command: suggest::SuggestionsCommand,
    },
    /// Things for a person to judge with buttons on the dashboard, instead of typing: clips,
    /// pictures, videos. `add` hands a set over, `answers` reads what was pressed.
    Choices {
        #[command(subcommand)]
        command: choices::ChoicesCommand,
    },
    /// What this deployment counts as under the licence.
    License {
        #[command(subcommand)]
        command: License,
    },
    /// The operator's directives file: what changed since the version you last read.
    Directives {
        #[command(subcommand)]
        command: DirectivesCommand,
    },
    /// The machine's one line for the GPU: run a command with the card, hand it to a script
    /// that starts its own server, see who holds it and who waits.
    Gpu {
        #[command(subcommand)]
        command: gpu::GpuCommand,
    },
    /// Join requests from projects the fleet does not have yet: list them, accept one (it
    /// goes in line) or reject one with the reason and the fix. Undecided ones escalate.
    Intake {
        #[command(subcommand)]
        command: intake::IntakeCommand,
    },
    /// Run the `[health]` checks from ferry.toml and say what fails; exit 1 if any does.
    /// `heal` only repairs stale mounts (run it before a container job); exit 1 if one
    /// stays down.
    Health {
        #[arg(value_parser = ["heal"])]
        what: Option<String>,
    },
    /// Tell the operator something, through Ferryman: `info` goes into the day's digest,
    /// `act` and `urgent` to the operator's chat once. Tools use this instead of messaging
    /// the operator themselves.
    Notify {
        #[command(subcommand)]
        command: notify::NotifyCommand,
    },
    /// Run every project from your phone: one Telegram chat, private or a group, with
    /// buttons for projects, engines, tasks, reviews and self-improve.
    ///
    /// The bridge signs with its own key, never your password: the master delegates to it
    /// once (`ferry team delegate telegram-<machine>`, or the dashboard). Reads
    /// TELEGRAM_BOT_TOKEN, TELEGRAM_APPROVERS (comma-separated numeric user ids; the older
    /// TELEGRAM_APPROVER_ID works too) and, for a group, TELEGRAM_CHAT_ID. Never send
    /// credentials in the chat.
    Telegram {
        /// The bridge's own identity. Defaults to telegram-<this machine>.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Serve every channel under this folder instead of the ferry root's projects.
        #[arg(long)]
        comms: Option<PathBuf>,
        /// Where a message goes before a project has been picked in the chat.
        #[arg(long, default_value = "ferryman")]
        default_project: String,
    },
    /// Write an `orchestrator.toml` for SERVER mode. Almost nobody wants this.
    ///
    /// `ferry enable` is the command for the synced channel, which needs no server, no
    /// token and no port. This one writes a config pointing at a server you would have
    /// to run yourself, and it is the command people try first by mistake.
    Init {
        #[arg(default_value = "orchestrator.toml")]
        path: PathBuf,
    },
    /// Server mode: projects on a running ferryman-server.
    Projects {
        #[command(subcommand)]
        command: Projects,
    },
    /// Server mode: jobs on a running ferryman-server.
    Jobs {
        #[command(subcommand)]
        command: Jobs,
    },
    /// Server mode: workers registered with a running ferryman-server.
    Workers {
        #[command(subcommand)]
        command: Workers,
    },
    /// Server mode: agents registered with a running ferryman-server.
    Agents {
        #[command(subcommand)]
        command: Agents,
    },
    /// Server mode: the shared memory store.
    Memory {
        #[command(subcommand)]
        command: Memory,
    },
    /// Server mode: artifacts produced by jobs.
    Artifacts {
        #[command(subcommand)]
        command: Artifacts,
    },
    /// Server mode: consent records.
    Consents {
        #[command(subcommand)]
        command: Consents,
    },
    /// Server mode: continuity packs.
    Continuity {
        #[command(subcommand)]
        command: Continuity,
    },
    /// Talk to the channel directly, with nothing running.
    ///
    /// `communications` does the same things through a server. These do not: they read
    /// and write the synced folder themselves, which is all the server was doing for a
    /// local file write anyway. Syncthing carries it either way.
    Channel {
        #[command(subcommand)]
        command: Channel,
    },
    /// The fleet register: every item's short number (FO12) and what it is.
    Register {
        #[command(subcommand)]
        command: Register,
    },
    /// Interface contracts: one agreed shape that the two halves of a feature build to.
    ///
    /// Any member proposes one; the master locks it; orders that provide or consume it
    /// wait until it is locked, and a provider's result is checked against it.
    Contract {
        #[command(subcommand)]
        command: ContractCommand,
    },
    /// The adversary: a second, different engine that challenges work at three moments -
    /// before a contract locks, when an order has failed twice, and before an improvement
    /// is called done. Read what it found, ask it now, or sign an override of a Block.
    ///
    /// Which engine challenges and whether a Block binds are in the engine policy:
    /// `ferry engines policy set --role adversary --prefer deepseek --adversary blocking`.
    Adversary {
        #[command(subcommand)]
        command: adversary::AdversaryCommand,
    },
    /// The smart router: send each piece of work to the cheapest engine that will most
    /// likely do it well. `ferry route classify <order>` shows what an order needs - kind,
    /// size, the modalities an engine must have - and where that read came from: the
    /// signed order, the rules, or one call to a cheap text engine.
    ///
    /// What each engine can do (`text`, `code`, `vision`, `image`, `video`, `audio_in`,
    /// `audio_out`, `embed`) is in `ferry engines`.
    Route {
        #[command(subcommand)]
        command: route::RouteCommand,
    },
    /// Server mode: messaging through a server. `channel` does the same with none.
    Communications {
        #[command(subcommand)]
        command: Communications,
    },
    /// Serve a web dashboard over this project's channel: tasks, engine stats,
    /// the ledger, and learnings, live. Operators sign in with a
    /// password-protected identity and approve or send back work from the
    /// browser. Binds loopback only.
    Dashboard {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Loopback port to bind. Defaults to 8788.
        #[arg(long, default_value_t = 8788)]
        port: u16,
        /// Minutes of inactivity before an operator is signed out.
        #[arg(long, default_value_t = 15)]
        timeout: u64,
        /// Serve views only; disable sign-in and the approve/send-back action.
        #[arg(long)]
        read_only: bool,
        /// The folder holding your channels, so the project picker can see the whole
        /// fleet. Same folder `ferry agent run --comms` takes.
        ///
        /// Without it, projects are looked for beside the directory you launched in,
        /// which finds nothing when the fleet lives one level down.
        #[arg(long)]
        comms: Option<PathBuf>,
        /// A hostname a tunnel in front of this dashboard will send, e.g. your
        /// Tailscale name or a Cloudflare hostname. Repeatable.
        ///
        /// The dashboard still binds loopback only; this admits a proxy running on
        /// this machine that forwards to it. Name the host you set up — a blanket
        /// "any host" would re-open DNS rebinding, which is the attack the check
        /// exists to stop.
        #[arg(long = "allow-host")]
        allow_host: Vec<String>,
        /// Do not open a browser. For headless machines, and for anyone who would
        /// rather a window did not appear on its own.
        #[arg(long = "no-open")]
        no_open: bool,
    },
    /// The phone relay on ferryvps (ADR 0039): a mailbox of sealed blobs that lets the
    /// phone approve while every home machine is off. Holds ciphertext only.
    Relay {
        #[command(subcommand)]
        command: RelayCommand,
    },
    /// The custodian (ADR 0039, card 285): beastly signs with the master's key exactly what
    /// the master approved on a card. File those cards, or see what it signed.
    Custody {
        #[command(subcommand)]
        command: CustodyCommand,
    },
    /// Print this project's persistent memory — the synced memory bank and the
    /// durable append-only log — so an agent that has lost its context (or a
    /// human) can reload the whole picture in one command. Works from the
    /// checkout or the channel folder; no channel is required.
    Loadmem {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Project slug, when the directory name is not the slug.
        #[arg(long)]
        project: Option<String>,
        /// Load one agent's specialization profile on top of the shared memory.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// List the agents that have memory, with a one-line summary each — the
        /// chooser for deciding whose memory to load.
        #[arg(long)]
        list_agents: bool,
        /// Append a note to an agent's specialization profile (requires --agent), so
        /// an agent that gets better at a task keeps that sharpened memory.
        #[arg(long)]
        record: Option<String>,
    },
    /// Prepare a release for a person to approve, and sign it once they have.
    ///
    /// The fleet can prepare and check; it cannot approve. Approving needs the
    /// operator key, which is sealed with a password this machine does not
    /// have. ADR 0018.
    Release {
        #[command(subcommand)]
        command: ReleaseCommand,
    },
    /// Ferryman's own clone of every project, in the one fixed place (`repos/<project>`).
    Repos {
        #[command(subcommand)]
        command: fleetsetup::ReposCommand,
    },
    /// Where a project is on this machine (or another): its code, channel, hand-ins, data and env.
    ///
    /// Prints the path and nothing else, so a script can use it: `cd "$(ferry where demo)"`.
    /// Reads the fleet directory and this machine's own manifest, from any folder. Paths move;
    /// ask here instead of writing one down.
    Where(fleethome::WhereArgs),
    /// Set a machine up: one layout, one worker, every repo.
    Fleet {
        #[command(subcommand)]
        command: fleetsetup::FleetCommand,
    },
    /// Move orders off an identity that is retired: re-offer them, release its claims.
    Order {
        #[command(subcommand)]
        command: fleetsetup::OrderCommand,
    },
    /// The one place your Ferryman lives, and what is in it. ADR 0019.
    Root {
        #[command(subcommand)]
        command: RootCommand,
    },
    /// A project's PATH.md: its stage, what must hold before it moves on, and next steps.
    Path {
        #[command(subcommand)]
        command: projectpath::PathCommand,
    },
    /// Search the ferry root for a file name or for text in small files. Skips build and
    /// cache folders (target/, node_modules/), and stops at a time budget and says so.
    Find {
        /// Part of a file name, or text inside a file. Case does not matter.
        text: String,
        /// Most hits to print.
        #[arg(long, default_value_t = 50)]
        limit: usize,
    },
    /// This machine: what is slow and why. Changes and stops nothing.
    Machine {
        #[command(subcommand)]
        command: MachineCommand,
    },
    /// Bring this install up to the latest published release.
    ///
    /// Replaces the binary on disk and never a running process: a worker in the
    /// middle of a task is not interrupted, and the new version takes effect the
    /// next time it starts.
    Update {
        /// Say what would change and install nothing.
        #[arg(long)]
        check: bool,
    },
    /// Marvin: the orchestrator's memory, which outlives the machine holding it.
    ///
    /// `brief` records what only the orchestrator knows — the objective, what is
    /// in flight and why, the standing constraints, what is waiting on you — and
    /// `resume` prints it back in the order a successor needs it. Exactly one
    /// machine holds Marvin at a time; `take` and `release` move it. ADR 0017.
    ///
    /// Written continuously, not at handoff: running out of context is never a
    /// graceful event, so there is no moment at which a dying orchestrator
    /// reliably gets to summarise itself.
    Marvin {
        #[command(subcommand)]
        command: MarvinCommand,
    },
    /// Talk MCP. `serve` exposes this project's read-only query surface as tools
    /// for an MCP client; `list` and `call` connect to an external MCP server
    /// and use its tools instead.
    Mcp {
        #[command(subcommand)]
        command: McpCommand,
    },
    /// Ask this project a question and get an auditable answer (MAARAG) — every
    /// claim carries its signed source, so the answer can be verified rather
    /// than trusted. Read-only.
    Ask {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The question to answer.
        question: String,
        /// Emit the claims as JSON instead of prose.
        #[arg(long)]
        json: bool,
    },
}
#[derive(Subcommand, Clone)]
enum RootCommand {
    /// Make the layout: comms/, repos/, work/ and a .ferry manifest.
    Init {
        /// Where to put it. Defaults to `ferry` in the current directory.
        path: Option<PathBuf>,
    },
    /// What the manifest knows: every project, its channel, and where its repository is.
    Show {
        /// Include archived projects, which are otherwise left out.
        #[arg(long)]
        all: bool,
    },
    /// Mark a project finished: keep everything, stop offering it as somewhere work
    /// happens.
    ///
    /// Between `adopt` and `forget` there was nothing for a project that is simply over.
    /// Forgetting one is wrong - its channel is the signed record of what happened, and
    /// the index is how you find it. Leaving it is wrong too: finished projects pile up
    /// until the running ones cannot be seen for them.
    ///
    /// Nothing moves, nothing is unshared, nothing is deleted. `--restore` takes it back.
    /// Both are an `ARCHIVED` file in the channel, so every machine syncing it agrees, and
    /// only the project's master can do either: the file is signed, and a mark anyone
    /// else wrote is ignored.
    Archive {
        /// The project id.
        project: String,
        /// Bring an archived project back into the working set.
        #[arg(long)]
        restore: bool,
    },
    /// Make you the master of every project here that has none: one password, every
    /// channel.
    ///
    /// `enable` never makes a machine the master where a person is present, and cannot
    /// sign as that person, so on a machine you use it left the role empty. This fills
    /// every empty one, signed by you, and puts your public key on each channel's roster
    /// so every machine can check it. A project with a different master is left alone:
    /// a master is handed over, never taken.
    Master {
        /// Who to declare. Defaults to the one person identity on this machine.
        #[arg(long)]
        name: Option<String>,
        /// Show what would change, without asking for a password or writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Record a project here. Nothing is moved: a repository is noted where it stands,
    /// and `repos/` gets a link to it.
    Adopt {
        /// The project directory or channel to adopt. Defaults to where you are.
        workspace: Option<PathBuf>,
    },
    /// Hang an existing checkout on the channel this root already files for its project.
    ///
    /// For a clone that has no `.ferryman/bridge.toml`. `ferry enable` there would make a
    /// second, empty channel beside the real one, re-register the project's Syncthing folder
    /// at the new path (deleting and recreating it) and enrol the identity where nobody
    /// reads. This writes `.ferryman/bridge.toml` naming the channel the root files, keeps
    /// `/.ferryman/` out of git through the clone's own `.git/info/exclude` (never a tracked
    /// file) and files the checkout in the root.
    ///
    /// It touches no roster, no key, no device and no Syncthing folder, and signs nothing.
    /// A checkout whose own `bridge.toml` reads some other channel is reported and left as
    /// it is.
    Attach {
        /// The checkout. Defaults to where you are. With --all: the folder that holds your
        /// clones.
        folder: Option<PathBuf>,
        /// The project, when the folder's own name is not it.
        #[arg(long, conflicts_with = "all")]
        project: Option<String>,
        /// Say what would be done and write nothing.
        #[arg(long)]
        dry_run: bool,
        /// Attach every clone directly under the folder whose name is a project this root
        /// files, and report each one: attached, already, or skipped (archived, no channel,
        /// not a git repo, left out by name).
        #[arg(long)]
        all: bool,
        /// With --all: folders or projects to leave out, comma separated.
        #[arg(long, value_delimiter = ',', requires = "all")]
        skip: Vec<String>,
    },
    /// Which projects the swarm works: the master's signed `swarm = off`, and this
    /// machine's own exclusions.
    Swarm {
        #[command(subcommand)]
        command: fleetsetup::SwarmCommand,
    },
    /// Serve an identity to apps here (an MCP connector): put its key in every project this
    /// machine serves, and in each new one as it arrives (ADR 0030).
    ///
    /// Adds the name to `[seat] agents` in the root's `ferry.toml` and seats it everywhere at
    /// once. It uses the key this machine already holds for the name (in a project's
    /// checkout or the machine's key store); it never makes one, never copies one to another
    /// machine and never puts one in a channel. It gives a key file and a roster line, not
    /// authority: the master still grants it (`ferry team approve <name> --all`). `--remove`
    /// takes the name out of the list and leaves the keys where they are.
    Seat {
        /// The identity, for example `claude-ai-josh`.
        #[arg(value_parser = agent_name)]
        name: String,
        /// Stop seating this name in new projects.
        #[arg(long)]
        remove: bool,
    },
    /// Move a layout-1 root (comms/ repos/ work/) to layout 2: one folder per project.
    ///
    /// Dry run unless you pass --apply: a dry run writes nothing at all. Per managed
    /// project it moves the channel to projects/<id>/comms (the channel id does not
    /// change, so nothing re-pairs; Syncthing's folder path is updated and kept paused
    /// meanwhile), hand-ins to projects/<id>/handins, and Ferryman's own clone to
    /// projects/<id>/repo. It refuses a project with a running worker, a lock or a live
    /// worktree, and says what blocks it. A project you placed yourself (custom) and any
    /// checkout of yours are never moved. Nothing is deleted: what a move superseded goes
    /// to <root>/_to_delete/. The log is <root>/logs/migrate-<UTC time>.md.
    Migrate {
        /// Do it. Without this flag nothing is changed.
        #[arg(long)]
        apply: bool,
        /// Leave Ferryman's Syncthing alone (the move still repoints bridge.toml).
        #[arg(long)]
        no_syncthing: bool,
        /// Also move the registered worktrees that no running order uses to _to_delete
        /// and run `git worktree prune`. Without it they are listed as "would prune" and
        /// left where they are.
        #[arg(long)]
        prune_stale_worktrees: bool,
    },
    /// Where a project keeps its own data: show it, set it, or go back to the default.
    ///
    /// A data folder (a database, a model, a dataset) is machine-local. It is never synced by
    /// Syncthing or the iroh lane, and a path inside a synced folder is refused. The default is
    /// `projects/<id>/data`. Nothing is created or moved: this records the place.
    Data {
        /// The project id.
        project: String,
        /// The place. Without it, say where it is now.
        path: Option<PathBuf>,
        /// Go back to `projects/<id>/data`.
        #[arg(long, conflicts_with = "path")]
        reset: bool,
    },
    /// Move channels into `comms/`, so every channel lives in one place.
    ///
    /// `adopt` records a channel where it stands; this one brings it home. Only the
    /// channel directory moves - keys and config stay in the project, because keys must
    /// never enter the directory Syncthing carries.
    ///
    /// Safe for the rest of the fleet: a Syncthing folder's path is local to each
    /// machine and peers match on the folder id, so nothing re-pairs.
    Gather {
        /// One project id. Omit to gather every project in the manifest.
        #[arg(long)]
        project: Option<String>,
        /// Say what would move and move nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Remove a project from the manifest. Nothing on disk is touched.
    ///
    /// The index recorded projects and never released them, and the gap did not show:
    /// `show` hides an entry whose channel has gone, so a dead one disappears from every
    /// listing while staying in the file - indistinguishable from a project nobody ever
    /// adopted. This is how you say "that one is over" instead of editing the manifest
    /// by hand, which is how a root gets truncated or written back with a byte-order
    /// mark that makes the whole thing read as empty.
    ///
    /// The channel and the repository are left exactly where they are. Forgetting is an
    /// index operation; deleting anyone's work is not Ferryman's to do.
    Forget {
        /// The project id to remove. Omit and pass --gone to clear every dead entry.
        project: Option<String>,
        /// Remove every entry whose channel is not on this machine.
        #[arg(long)]
        gone: bool,
        /// Say what would be removed and remove nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand, Clone)]
enum ReleaseCommand {
    /// Put a release in front of a person: version, commit, what the tests said,
    /// and what ships. Writes a signed request into the channel and nothing else.
    Prepare {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is preparing it. Defaults to the only agent this machine holds a key for.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// The version, as the tag will spell it.
        #[arg(long)]
        version: String,
        /// The exact commit. Defaults to HEAD.
        #[arg(long)]
        commit: Option<String>,
        /// Say the tests passed. Without it the release is prepared as failing and
        /// cannot be approved - which is the point.
        #[arg(long)]
        ci_green: bool,
        /// What the tests said, in a line.
        #[arg(long, default_value = "")]
        ci_summary: String,
        /// What ships. Read from a file, verbatim; `-` reads standard input.
        #[arg(long)]
        notes_file: Option<PathBuf>,
    },
    /// What is waiting, whether anybody has approved it, and whether it could be
    /// signed right now.
    Status {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Ask about this commit instead of the checkout's HEAD: what a tag would point
        /// at. The tagger checks the approved commit this way, wherever the checkout is.
        #[arg(long)]
        at: Option<String>,
    },
}

#[derive(Subcommand, Clone)]
enum MarvinCommand {
    /// Record or update this orchestrator's brief. Only the sections you pass are
    /// touched, so a running orchestrator can update one thing after a decision
    /// without restating everything it already knows.
    ///
    /// With no sections given, it prints the brief as it stands.
    Brief {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Whose brief. Defaults to the only agent this machine holds a key for.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// One line: what this is all for right now.
        #[arg(long)]
        objective: Option<String>,
        /// When it has to be true by, if that is real rather than a wish.
        #[arg(long)]
        deadline: Option<String>,
        /// What the human has said that still binds.
        #[arg(long)]
        constraints: Option<String>,
        /// What is moving, and why each thing sits where it does.
        #[arg(long)]
        in_flight: Option<String>,
        /// Load-bearing decisions that never became ADRs, with the reason.
        #[arg(long)]
        decided: Option<String>,
        /// Tried, and not taken — so a successor does not rediscover it.
        #[arg(long)]
        rejected: Option<String>,
        /// Waiting on the human, not on a machine.
        #[arg(long)]
        waiting_on_human: Option<String>,
        /// What to do next, in the order to do it.
        #[arg(long)]
        next: Option<String>,
    },
    /// Print everything a replacement orchestrator needs, in the order it needs
    /// it. Meant to be pasted whole into a fresh orchestrator as its opening
    /// context.
    Resume {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Whose brief to resume from. Defaults to the most recently updated.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
    },
    /// Every page of Marvin's memory, newest first, with its age and whether it
    /// verifies. More than one is the normal case: each machine that has held
    /// Marvin leaves its page behind.
    List {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Take Marvin over. Exactly one machine holds the memory at a time, so this
    /// refuses while somebody else is still being heard from.
    Take {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is taking it. Defaults to the only agent this machine holds a key for.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Why you are taking over. Worth more to whoever reads the succession
        /// later than the timestamps are.
        #[arg(long, default_value = "")]
        note: String,
        /// Take it even though the current holder is still being heard from. For
        /// the case the rule cannot see: a machine you KNOW is gone.
        #[arg(long)]
        force: bool,
    },
    /// Let Marvin go, so the next machine does not have to wait out the quiet
    /// period. Your page of the memory stays where it is.
    Release {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is releasing. Defaults to the only agent this machine holds a key for.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Why. Read by whoever picks it up.
        #[arg(long, default_value = "")]
        note: String,
    },
}

#[derive(Subcommand, Clone)]
enum McpCommand {
    /// Serve Ferryman over MCP (Model Context Protocol) on stdio (beta). With no flags an
    /// MCP client (Codex, Claude Code, Claude Desktop, Cursor) makes its own identity,
    /// `<client>-<machine>`, seated as a Worker in every live project on this machine, and
    /// gets the tools to join, catch up, take orders, talk, follow the primary and ask the
    /// human, signed with that identity's own key. `--as <agent>` speaks as a named agent
    /// instead; `--read-only` is the read-only query surface (a stranger, not the operator).
    Serve {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Speak as this agent (for example claude-desktop-beastly). Without it the client's
        /// own name and this machine make one. The name is bound to a key by the roster;
        /// this cannot speak as another agent, or as the master.
        #[arg(long = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// The project, by id, in the ferry root. Defaults to the one in --workspace.
        #[arg(long)]
        project: Option<String>,
        /// Extra tool groups, comma separated: admin (search, get, status, update) and
        /// legacy (the eight read-only query tools).
        #[arg(long, value_delimiter = ',')]
        tools: Vec<String>,
        /// Keep the old read-only behaviour even with --as.
        #[arg(long)]
        read_only: bool,
        /// Serve every live, non-archived project in the ferry root (as `ferry agent run
        /// --all-projects` does). Tools that act on a project take a `project` argument;
        /// `ferry_join` lists the projects --as is seated in, with its level in each.
        #[arg(long)]
        all_projects: bool,
        /// Serve MCP Streamable HTTP on this address (for example 127.0.0.1:8787) instead
        /// of stdio, with a built-in OAuth login for cloud apps such as claude.ai. This is
        /// plain HTTP: keep it behind TLS. Without --as each app that pairs gets an identity of its
        /// own, a Worker; see `ferry mcp pair`.
        #[arg(long, value_name = "ADDR:PORT")]
        http: Option<std::net::SocketAddr>,
        /// The public https URL of the site that reaches --http, for example
        /// https://mcp.example.com. The connector URL is that plus /mcp, and it is the
        /// only Host the server answers to. Required unless --http is a loopback address.
        #[arg(long, requires = "http")]
        public_url: Option<String>,
        /// Where this server keeps its connected apps and pairing codes. Give every
        /// `--http` server on a machine its own, and pass the same to `ferry mcp pair`.
        #[arg(long, requires = "http")]
        state_dir: Option<PathBuf>,
    },
    /// Projects on this machine where an MCP identity this machine serves is not seated yet,
    /// with the command that seats it.
    Status,
    /// Put Ferryman into an MCP client's config (merged, never clobbering other servers).
    Setup {
        /// codex, claude-code, claude-desktop or cursor.
        #[arg(long)]
        client: String,
        /// Show what would be written and where, and write nothing.
        #[arg(long)]
        print: bool,
        /// The client's config file, when it is not in the usual place.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Print a single-use pairing code (valid 10 minutes) for connecting an app to
    /// `ferry mcp serve --http`. The server stores only its hash.
    Pair {
        /// The `--state-dir` of the server the app will connect to.
        #[arg(long)]
        state_dir: Option<PathBuf>,
    },
    /// Connect to an external MCP server and print the tools it advertises.
    List {
        /// The server command and its arguments, e.g.
        /// "npx -y @modelcontextprotocol/server-github". Split on whitespace;
        /// quoting is not supported.
        #[arg(long)]
        server: String,
    },
    /// Call one tool on an external MCP server and print its text result.
    Call {
        /// The server command and its arguments, as for `list`.
        #[arg(long)]
        server: String,
        /// The tool name to call.
        #[arg(long)]
        tool: String,
        /// Tool arguments as a JSON object, e.g. '{"query":"ferryman"}'.
        #[arg(long)]
        arguments: Option<String>,
    },
    /// Configure an external MCP server for this project, so `ferry mcp serve`
    /// proxies its tools to agents under a `name_` prefix.
    Add {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The server name, e.g. "github".
        name: String,
        /// The server command and its arguments, as for `list`.
        #[arg(long)]
        server: String,
    },
    /// Remove a configured external MCP server.
    Remove {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The server name to remove.
        name: String,
    },
    /// List the external MCP servers configured for this project.
    Servers {
        /// The project directory. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}

#[derive(Subcommand, Clone)]
enum Projects {
    /// Create a project. FERRYMAN_TOKEN must be the admin token when the server runs with --production.
    Create {
        #[arg(long)]
        id: String,
        #[arg(long)]
        name: String,
        #[arg(long)]
        token: String,
    },
    /// List projects (admin token when the server runs with --production).
    List,
    /// Delete a project and all of its jobs/events/artifacts (admin token in --production).
    Delete {
        #[arg(long)]
        id: String,
    },
}

#[derive(Subcommand, Clone)]
enum Communications {
    Send {
        #[arg(long)]
        project: String,
        #[arg(long)]
        sender: String,
        #[arg(long)]
        recipient: String,
        #[arg(long, default_value = "null")]
        payload: String,
        #[arg(long)]
        reply_required: bool,
        #[arg(long)]
        idempotency_key: Option<String>,
        #[arg(long, default_value_t = 30)]
        acknowledgement_timeout_seconds: u64,
    },
    List {
        #[arg(long)]
        project: String,
    },
    Inbox {
        #[arg(long)]
        project: String,
        #[arg(long)]
        actor: String,
        /// Read only the local portable inbox without MEGA or Git synchronization.
        #[arg(long)]
        local_only: bool,
    },
    Claim {
        #[arg(long)]
        project: String,
        message: String,
        #[arg(long)]
        recipient: String,
    },
    Acknowledge {
        #[arg(long)]
        project: String,
        message: String,
        #[arg(long)]
        recipient: String,
    },
    Reconcile {
        #[arg(long)]
        project: String,
    },
    Status {
        #[arg(long)]
        project: String,
        /// Report filesystem/cached state without running MEGA or Git probes.
        #[arg(long)]
        local_only: bool,
    },
    MintActorToken {
        #[arg(long)]
        project: String,
        #[arg(long)]
        actor: String,
    },
    /// Inventory and convert local v1 messages into signed v2 envelopes.
    ///
    /// This works directly against the synced channel, not the server. It
    /// defaults to `--dry-run true`; pass `--dry-run false` after reviewing the
    /// classification to rewrite convertible v1 messages in place.
    Migrate {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The signing agent name. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        #[arg(long, default_value_t = true, action = clap::ArgAction::Set)]
        dry_run: bool,
    },
    /// Unregister the hub mapping and actor tokens; portable/local files are preserved.
    Unregister {
        #[arg(long)]
        project: String,
    },
}

/// Subcommands for [`Command::Contract`].
#[derive(Subcommand, Clone)]
enum ContractCommand {
    /// Propose a contract from a JSON file: `name`, `version`, `description`, an optional
    /// `request` shape and a `response` shape. Signed by you; the master is asked to lock it.
    ///
    /// A shape is `{"type": "object", "required": [...], "properties": {...}}`, with
    /// `items` for arrays and `enum` for literals; types are string, number, integer,
    /// boolean, array, object, null and any.
    Propose {
        /// The JSON file describing the contract.
        file: PathBuf,
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is proposing. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
    },
    /// Lock a proposed contract. Only the master signs this.
    ///
    /// With the engine policy's `adversary = blocking`, a Block from the adversary stops the
    /// lock until you sign an override: `--override "why"` records it and locks.
    Lock {
        /// `name@version`, e.g. user-api@1.
        reference: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Lock despite the adversary's Block, and say why. Signed as the master.
        #[arg(long = "override", value_name = "WHY")]
        override_reason: Option<String>,
        /// The contract you read: the digest `ferry contract show` prints (at least 8
        /// characters). Without it the contract is shown and you are asked to confirm; the
        /// lock is refused if the contract is not the one you read.
        #[arg(long, value_name = "DIGEST")]
        digest: Option<String>,
        /// With --override and --digest: the adversary finding you read (the digest
        /// `ferry adversary show` prints, or `none` when no adversary has read it).
        #[arg(long, value_name = "DIGEST")]
        finding: Option<String>,
    },
    /// Decline a proposed contract. Only the master signs this.
    Reject {
        /// `name@version`, e.g. user-api@1.
        reference: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// One contract: its status, its shapes, and the orders on each side.
    Show {
        /// `name@version`, e.g. user-api@1.
        reference: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Print the contract as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Every contract in this project with its status.
    List {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Clone)]
enum Register {
    /// Give an item from outside the channel its number: `ferry register take --kind request
    /// --ref <its id> --title "..."`. Returns the number; the outside system quotes it.
    Take {
        /// communication, order, request, decision, incident or release (or FC, FO, FR, FD, FI, FV).
        #[arg(long)]
        kind: String,
        /// The outside system's own id for the item. Taking it twice gives the same number.
        #[arg(long = "ref")]
        reference: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// One item's number, title and signature, looked up by its number (FO12 or 12).
    Show {
        token: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Number every order in the channel that has none, in creation order. Running it again
    /// gives the same numbers.
    Rebuild {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}

// `order` has grown the most flags; the enum is parsed once at start-up and never copied in a
// loop, so the size of its largest variant costs nothing.
#[allow(clippy::large_enum_variant)]
#[derive(Subcommand, Clone)]
enum Channel {
    /// Where the channel for this directory lives, and what state it is in.
    Status {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Write a message into the channel. No server, no token.
    Send {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who it is from. Defaults to this machine's name.
        #[arg(long)]
        from: Option<String>,
        #[arg(long, value_parser = agent_name)]
        to: String,
        /// The message body. Plain text, or JSON if it starts with '{'.
        #[arg(long)]
        body: String,
        /// Say plainly whether an answer is expected, rather than leaving the
        /// receiver to infer it from the message type - inference is what caused a
        /// silent stall in this project's own history.
        #[arg(long)]
        reply_expected: bool,
    },
    /// Messages addressed to an agent.
    Inbox {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long, value_parser = agent_name)]
        agent: String,
        /// Include messages that have already been acknowledged.
        #[arg(long)]
        all: bool,
    },
    /// Put one identity's key into every channel under a folder, so it can sign in all
    /// of them.
    ///
    /// A key lives per attachment, and an attachment is per project. That is right for a
    /// worker - one machine, one project's work - and wrong for anything that spans
    /// projects. An orchestrator that reads a request about one project and issues the
    /// order into another needs to sign in both, and finds out it cannot at the moment it
    /// tries.
    ///
    /// This moves the key this machine already holds. It does not mint one: a second key
    /// under a name the roster knows makes every signature it produces read as an
    /// impostor, so a name this machine has never held is a refusal, not an invitation.
    Seat {
        /// The folder holding the channels.
        #[arg(long)]
        comms: PathBuf,
        /// Whose key to seat.
        ///
        /// Defaults to the name this machine is *configured* to work under, which is the
        /// `agent` key in the first channel's `agent.toml` - not the hostname. Those
        /// differ more often than they look: a fleet whose channels all pin
        /// `agent = "operator"` will default to seating the operator, who already has a
        /// key everywhere, and report "already has it" nineteen times while seating
        /// nothing. Name it explicitly when you mean a machine.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// What to call it in the rosters it is published to.
        #[arg(long, default_value = "operator")]
        role: String,
        /// List what would be seated, and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
    /// Retire an identity that is gone, releasing every claim it holds. Signed and
    /// recorded, so the ledger keeps who held a task, who let it go, and why. Refuses
    /// to retire a name whose worker is currently alive on this machine.
    Retire {
        /// The folder holding the channels. Defaults to the parent of the current
        /// directory, so it can be run from inside one of the channels.
        #[arg(long)]
        comms: Option<PathBuf>,
        /// The name being retired: whose claims are released.
        #[arg(long, value_parser = agent_name)]
        agent: String,
    },
    /// Announce this agent to the fleet so others can address it.
    Join {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Defaults to this machine's name, so two agents cannot collide by accident.
        #[arg(long)]
        name: Option<String>,
        #[arg(long, default_value = "worker")]
        role: String,
        /// Comma-separated, e.g. "messages.receive,code".
        #[arg(long, default_value = "messages.receive")]
        capabilities: String,
        /// Mark this agent as the fleet's MCP gateway. Only one agent should
        /// carry this; a second one is reported as a conflict.
        #[arg(long)]
        mcp: bool,
    },
    /// Reserve a name for an agent that has not come online yet, so messages can
    /// be addressed to it (and queued) before its device syncs. When the real
    /// agent registers, its key binds to the reserved name.
    Expect {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The agent name to reserve, e.g. the machine that will join later.
        #[arg(long, value_parser = agent_name)]
        name: String,
        #[arg(long, default_value = "worker")]
        role: String,
        /// Comma-separated capabilities, e.g. "messages.receive".
        #[arg(long, default_value = "messages.receive")]
        capabilities: String,
        /// Mark this agent as the fleet's MCP gateway. Only one agent should
        /// carry this; a second one is reported as a conflict.
        #[arg(long)]
        mcp: bool,
    },
    /// Who is taking part in this channel.
    Agents {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Emit the machine-readable discovery manifest (JSON) instead of the
        /// human list: agents, their specializations, skills, and the MCP agent.
        #[arg(long)]
        json: bool,
    },
    /// Issue work into the channel. Addressed to a machine, or open to anyone.
    Order {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is issuing it. Defaults to this machine's name. Give the name this
        /// agent joined under, or the order is signed by an identity the roster
        /// does not know and every reader reports it as UnknownSigner.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Task id, e.g. t-4f2a.
        #[arg(long)]
        id: String,
        /// The machine to do it. Omit for "whoever picks it up first".
        #[arg(long, value_parser = agent_name)]
        to: Option<String>,
        /// The work itself. Use --task-file instead for anything longer than a line:
        /// a shell mangles a multi-line brief, and a mangled order is worse than a
        /// missing one because it looks like it worked.
        #[arg(
            long,
            required_unless_present = "task_file",
            conflicts_with = "task_file"
        )]
        task: Option<String>,
        /// Read the work from a file, verbatim. `-` reads standard input.
        ///
        /// An order worth issuing is usually worth writing in an editor, and every
        /// quote and newline survives the trip - which is not true of a command line.
        #[arg(long)]
        task_file: Option<PathBuf>,
        /// Hold the result for review before the task counts as done.
        #[arg(long)]
        requires_review: bool,
        /// Require this key in the submitted result, e.g. --require output.
        /// Repeatable; results missing any of these are flagged as malformed.
        #[arg(long)]
        require: Vec<String>,
        /// Destructive/sensitive work: only the master may accept the result.
        #[arg(long)]
        requires_approval: bool,
        /// Order ids this order depends on; repeatable. It is not offered for
        /// work until each dependency is accepted or done.
        #[arg(long)]
        depends_on: Vec<String>,
        /// Repo-relative globs of the files this order expects to edit, e.g.
        /// --touches 'src/api/**' 'tests/api/**'. Warns now about open or claimed orders
        /// that overlap, and a worker will not claim it while one is being worked on.
        #[arg(long, num_args = 1.., value_name = "GLOB")]
        touches: Vec<String>,
        /// Let a worker claim this order even if its --touches overlap an order that is
        /// already claimed.
        #[arg(long)]
        allow_overlap: bool,
        /// How soon this should be picked up: high, normal or low. Signed into the order.
        /// Workers take the highest first, then the oldest, and never interrupt work in
        /// hand. Left out, an order from a person (the master or an operator) is high and
        /// one from an agent is normal.
        #[arg(long, value_name = "PRIORITY", value_parser = parse_priority)]
        priority: Option<ferryman_channel::Priority>,
        /// The interface contract this order provides or consumes, as
        /// name@version:provides or name@version:consumes. A worker will not start it
        /// until the master has locked that contract.
        #[arg(long, value_name = "NAME@VERSION:SIDE", value_parser = parse_interface_ref)]
        interface: Option<ferryman_channel::interface::InterfaceRef>,
        /// A JSON file holding a shape the result must have, checked mechanically
        /// (types, nested keys, array items, enums). Held to the whole result payload.
        #[arg(long, value_name = "FILE")]
        result_schema: Option<PathBuf>,
        /// What kind of work this is, for the smart router: code-change, docs, tests,
        /// review, plan, chore, research, translate, transcribe, image, video, audio or
        /// other. Signed into the order, and it wins over anything the classifier would
        /// guess. Leave it out and `ferry route classify <id>` shows what it would read.
        #[arg(long, value_name = "KIND", value_parser = parse_work_kind)]
        kind: Option<ferryman_channel::work::WorkKind>,
        /// What an engine must be able to do: text, code, vision, image, video, audio_in,
        /// audio_out or embed, e.g. --needs vision,audio_in. Replaces what the classifier
        /// would find.
        #[arg(
            long,
            value_name = "MODALITY",
            num_args = 1..,
            value_delimiter = ',',
            value_parser = parse_modality
        )]
        needs: Vec<ferryman_channel::capability::Modality>,
        /// How big the work is: small, medium or large.
        #[arg(long, value_name = "SIZE", value_parser = parse_work_size)]
        size: Option<ferryman_channel::work::Size>,
        /// The context window the work wants, in thousands of tokens.
        #[arg(long, value_name = "K")]
        min_context_k: Option<u32>,
        /// Attach a file: --file <path>, or --file <path>=<name> to send it under another
        /// name. Repeatable. The bytes travel in the channel beside the order and the
        /// worker gets them, checked against the SHA-256 signed into the order, in
        /// .ferryman-order-files/ in its working directory. Not for secrets - see
        /// `ferry channel secret`.
        #[arg(long, value_name = "PATH[=NAME]")]
        file: Vec<String>,
        /// Encrypt every attached file so only these agents can read it, e.g.
        /// --seal-to grouchly. Comma-separated; each must have joined the channel.
        #[arg(
            long,
            value_name = "AGENTS",
            requires = "file",
            value_delimiter = ',',
            value_parser = agent_name
        )]
        seal_to: Vec<String>,
    },
    /// Import external work - an issue tracker export, a script's output - into
    /// signed orders. Each ticket becomes a signed order with a ledger entry.
    Source {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is importing. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// A name for the source, e.g. "linear". Becomes part of each order id.
        #[arg(long)]
        name: String,
        /// A shell command that prints one JSON ticket per line to stdout:
        /// {"id": "...", "task": "...", "assigned_to": "..."} (the last is optional).
        #[arg(long)]
        command: String,
    },
    /// List the configured always-on sources (from sources.toml).
    Sources {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Re-poll the configured sources forever, importing anything new. This is
    /// the standalone "always-on" process; a running `ferry agent` already does
    /// the same on its own poll loop.
    Watch {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is importing. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Seconds between polls when a source has no interval of its own.
        #[arg(long, default_value_t = 60)]
        interval: u64,
        /// Do one poll and exit, instead of looping.
        #[arg(long)]
        once: bool,
    },
    /// Manage the per-task git worktrees.
    Worktree {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        action: WorktreeAction,
    },
    /// Sort the project's unfinished orders into what can close (superseded copies, old
    /// work, stale self-improvement) and what is left for a person. Reading changes
    /// nothing; `--close` kills only the ids in the file that are still closable.
    Triage {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who signs the closes. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Print JSON instead of lines.
        #[arg(long)]
        json: bool,
        /// A file of order ids, one per line, from a list the master has seen and said
        /// yes to. Each one still in a closing bucket is killed with its reason.
        #[arg(long)]
        close: Option<PathBuf>,
    },
    /// Run the project's quality gate on a code hand-in that has no gate result (one
    /// handed in before workers ran the gate), as the worker would, in a scratch work copy
    /// removed afterwards. One at a time per scratch folder. Prints JSON; writes nothing to
    /// the channel.
    Gate {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The order whose hand-in to gate.
        id: String,
        /// Where the scratch work copy and its build output go. Defaults to the temp folder.
        #[arg(long)]
        scratch: Option<PathBuf>,
        /// The longest one check may run, in seconds.
        #[arg(long, default_value_t = 900)]
        limit_secs: u64,
        /// The most characters of diff to print (one more is printed when it is longer).
        #[arg(long, default_value_t = 20_000)]
        diff_cap: usize,
    },
    /// Pause, steer or kill a running task from outside the loop.
    Interrupt {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is interrupting. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        #[arg(long)]
        order: String,
        /// kill, pause or steer.
        #[arg(long)]
        action: String,
        /// Why; folded into the next prompt for a steer.
        #[arg(long, default_value = "")]
        note: String,
    },
    /// Work this agent can pick up.
    Work {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
    },
    /// Stake a claim on an open order.
    Claim {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        id: String,
    },
    /// Submit a result for an order.
    Submit {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// The result. Use --result-file for anything longer than a line.
        #[arg(
            long,
            required_unless_present = "result_file",
            conflicts_with = "result_file"
        )]
        result: Option<String>,
        /// Read the result from a file, verbatim. `-` reads standard input.
        ///
        /// This carries the largest payload in the whole channel - an agent's report on
        /// the work it did - and it was the one place that had no file option. `--task-file`
        /// and `--notes-file` exist because a shell splits a multi-line brief on an
        /// apostrophe and a mangled record looks like it worked. A result is signed, so a
        /// mangled one is worse still: it verifies, and it is wrong.
        #[arg(long)]
        result_file: Option<PathBuf>,
        id: String,
    },
    /// Accept a result, or send it back with notes.
    Review {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is settling it. Defaults to this machine, not to a shared name: a
        /// verdict signed "orchestrator" on every machine cannot be told apart from
        /// any other machine's, which defeats the point of signing it.
        #[arg(long, value_parser = agent_name)]
        reviewer: Option<String>,
        /// Keep it. Without this, the work is sent back and notes are required.
        #[arg(long)]
        accept: bool,
        /// The verdict in your own words. Use --notes-file for anything longer than
        /// a line: a shell mangles a multi-line note, and a review is a signed
        /// record, so a mangled one is worse than a missing one.
        #[arg(long, conflicts_with = "notes_file")]
        notes: Option<String>,
        /// Read the verdict from a file, verbatim. `-` reads standard input.
        #[arg(long)]
        notes_file: Option<PathBuf>,
        /// Why a send-back: quality, incomplete, wrong-task or process. Without it the
        /// reason is read from the note. Scores use it (see docs/SCORES.md).
        #[arg(long, value_parser = ["quality", "incomplete", "wrong-task", "process"])]
        reason: Option<String>,
        /// Accept although the result's fields differ from the order's `--require` list.
        /// Only the project's head or master may, and `--notes` must say why; the override
        /// is written into the signed verdict.
        #[arg(long, requires = "accept")]
        override_contract: bool,
        id: String,
    },
    /// Every task and where it has got to.
    Tasks {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Score every live review on the channel that has no score yet, from its learning
    /// (see docs/SCORES.md). Run once per machine; re-running converges.
    ScoresBackfill {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Every channel under this folder, instead of one project.
        #[arg(long, conflicts_with = "workspace")]
        comms: Option<PathBuf>,
    },
    /// How each engine is doing: aggregate the learning database into per-engine
    /// totals, so the fleet knows which CLI wins on this project.
    Stats {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// List the team's shared skills, and which would load for a task.
    Skills {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Show which skills would match this task text.
        #[arg(long)]
        task: Option<String>,
    },
    /// Roll old acknowledged messages into the channel's archive.
    ///
    /// Only the channel's head agent, or its master when it has none, compacts. Messages
    /// older than the master's `--archive-after-days` (30 unless set, see `ferry channel
    /// files policy`) that were acknowledged go into one file per month per thread under
    /// `archive/`, with the original signed text. A signed record is written first, and
    /// originals are removed on a later pass, after the grace, once the archive is seen to
    /// hold them. `ferry channel log` and `ferry channel inbox --all` still show them.
    ///
    /// Works on a channel the iroh lane carries: each original it removes is also covered
    /// by a tombstone, signed by the compactor, so the lane deletes it on every peer.
    Compact {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Say what would happen, and change nothing.
        #[arg(long)]
        dry_run: bool,
        /// Hours a signed record must age before the originals it covers are removed.
        #[arg(long, default_value_t = 24)]
        grace_hours: u32,
        /// Allow a grace under one hour (the default floor), so originals can go at once.
        #[arg(long)]
        force_no_grace: bool,
        /// Who is compacting. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
    },
    /// Delete one channel file, signed and propagated: writes a tombstone and removes it
    /// here; the lane (and Syncthing) then remove it on every peer. Only the file's
    /// author, the project's master or the head may do this. `register-requests/` clears
    /// that whole folder up to now, with one record; only the master or the head may.
    Rm {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The channel-relative path, `/`-separated.
        path: String,
        /// Who is deleting. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
    },
    /// Everything that has happened in this channel, oldest last.
    ///
    /// Orders, claims, results, reviews and messages, merged into one timeline with
    /// each artifact's signer. This used to list messages only, so a channel full of
    /// signed work printed nothing at all.
    Log {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },
    /// Manage the trusted signers that may sign v2 portable messages.
    ///
    /// Works directly against the synced channel. `list` shows signers;
    /// `revoke` marks one revoked; `add` grants a new key. Rotation is `add`
    /// the new key, then `revoke` the old.
    Trust {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        action: TrustAction,
    },
    /// Choose or inspect this project's master.
    ///
    /// The master is the root of trust for a team: their signed declaration
    /// lives in a separate folder (`<project>-master-ferryman`) synced only to
    /// their own devices.
    Master {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        action: MasterAction,
    },
    /// Who the head agent is: the one the master named, in their own words.
    ///
    /// The master says it however they like - "grouchly, you're head agent for now" - in
    /// the dashboard or a message. The agent named runs `claim`, which finds those signed
    /// words and records them in the channel, and every machine then sees it as head.
    Head {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// This agent's name. Defaults to this machine's.
        #[arg(long)]
        agent: Option<String>,
        #[command(subcommand)]
        action: Option<HeadAction>,
    },
    /// Export a signed audit report of the attribution ledger.
    ///
    /// A standalone, verifiable record of who did what and when — signed by the
    /// exporter, each entry carrying its own verification status. Usable by a
    /// client or regulator without running Ferryman.
    Report {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who is exporting. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Emit JSON instead of a human-readable report.
        #[arg(long)]
        json: bool,
    },
    /// Manage this project's Syncthing folder: choose which devices it syncs
    /// with, per project. Each project has its own folder, so one project can be
    /// shared with one person without sharing the rest.
    Syncthing {
        #[command(subcommand)]
        action: SyncthingAction,
    },
    /// Move any pre-Ferryman git-backed bridge files in this workspace into a
    /// `deprecated/` folder, out of the way of the channel. Preserves the old
    /// method rather than deleting it.
    Deprecate {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Mint or check short-lived, master-signed lease tokens for workers.
    Lease {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        action: LeaseAction,
    },
    /// Bridge one Telegram chat to this channel: a message becomes a signed order,
    /// and a result comes back to the chat. Runs until stopped.
    ///
    /// The older bridge, kept for installs that run it. `ferry telegram` serves every
    /// project from one chat with buttons, and signs by a delegated key instead of
    /// holding your password.
    ///
    /// Reads TELEGRAM_BOT_TOKEN and TELEGRAM_APPROVER_ID from the environment, and
    /// refuses to start without both: an unauthenticated bridge would take orders
    /// from whoever finds the bot.
    Telegram {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who the orders are signed by. Defaults to this machine's name, but the
        /// operator's own identity is usually what you want - a human asked for this
        /// work, and the ledger should say so.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
        /// Where an unaddressed message goes. Without it, a bare line is an open order
        /// and the fastest poller wins.
        ///
        /// That is the wrong race to leave running once machines stop being
        /// interchangeable. They differ in what they cost per task - a fleet mixing a
        /// metered engine with a subscription one has a cheap machine and an expensive
        /// one, and "whoever claims first" reliably picks whichever polls more often
        /// rather than whichever you would have chosen. `/to <agent>` still overrides
        /// this per message.
        #[arg(long, value_parser = agent_name)]
        default_to: Option<String>,
        /// The `.tgferryman` map: which Telegram topic is which project. Without it, the
        /// bridge looks for one from the working directory upwards, and serves a single
        /// project the old way if there is none.
        ///
        /// Telegram has no call that lists a group's topics, so this file is the only
        /// record of the thread ids - Ferryman writes every id it is given back into it.
        /// A topic listed with no id is one it creates on the next start.
        #[arg(long)]
        map: Option<PathBuf>,
    },
    /// Set, list and remove sealed secrets.
    ///
    /// The dashboard form is the normal way a human does this; these commands are
    /// the thing the form calls, and exist for scripts and machines with no
    /// browser. A value is read from the terminal or stdin, never from argv.
    Secret {
        /// The project directory. Accepted before or after `set`/`list`/`get`/`rm`.
        #[arg(long, global = true)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// The files orders carry: what the channel holds, what is in one order, and removing
    /// those past their retention. Attach files with `ferry channel order --file`.
    Files {
        #[arg(long, global = true)]
        workspace: Option<PathBuf>,
        #[command(subcommand)]
        command: FilesCommand,
    },
    /// Opt-in expiry for small, short-lived files under `handins/` and `outbox/` (ADR 0027).
    ///
    /// The project's master signs a rule into the channel; nothing expires without one, and
    /// nothing outside `handins/` and `outbox/` ever can. Each machine removes what is old
    /// by its own clock, into a local quarantine kept seven days; no deletion is ever sent.
    /// Refused for a project Syncthing carries. See docs/TTL.md.
    Ttl {
        #[command(subcommand)]
        command: TtlCommand,
    },
    /// Run the expiry pass for this project now (the worker runs it on its own).
    Expire {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Say what would expire, and change nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand, Clone)]
enum TtlCommand {
    /// Master only: expire files under the given paths after N days (14 at least).
    Set {
        /// The project.
        project: String,
        /// Days after a file landed here (and after its modification time).
        #[arg(long)]
        days: u32,
        /// Comma-separated; each `handins/` or `outbox/` or a folder below one.
        #[arg(long, value_delimiter = ',', default_value = "handins/,outbox/")]
        paths: Vec<String>,
    },
    /// What the project expires, and whether this machine honours it.
    Show {
        /// The project.
        project: String,
    },
    /// Master only: switch expiry off (a signed rule; the file is never deleted).
    Clear {
        /// The project.
        project: String,
    },
}

#[derive(Subcommand, Clone)]
enum FilesCommand {
    /// Every order that has files in the channel: size, state, and when they go.
    List {
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// One order's files: name, size, SHA-256, whether each is here and right, and which
    /// agents have delivered it.
    Show {
        /// The order id.
        order: String,
        /// Machine-readable output.
        #[arg(long)]
        json: bool,
    },
    /// Remove the files of orders that were done or reviewed longer ago than the
    /// retention period (7 days unless the master set another). Each removal is signed
    /// and written to the ledger first.
    Gc {
        /// Say what would be removed, and remove nothing.
        #[arg(long)]
        dry_run: bool,
        /// Who is removing them. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
    },
    /// Show or set the limits: --max-file-mb, --max-order-mb, --retention-days. Setting
    /// them is the master's, and is signed into the engine policy.
    Policy {
        /// Megabytes one file may be (default 50).
        #[arg(long, value_name = "MB")]
        max_file_mb: Option<u64>,
        /// Megabytes one order's files may come to (default 200).
        #[arg(long, value_name = "MB")]
        max_order_mb: Option<u64>,
        /// Days files stay once their order is done or reviewed (default 7).
        #[arg(long, value_name = "DAYS")]
        retention_days: Option<u32>,
        /// Days after which an acknowledged message is rolled into the archive (default 30).
        #[arg(long, value_name = "DAYS")]
        archive_after_days: Option<u32>,
        /// Who is signing. Defaults to this machine's name.
        #[arg(long, visible_alias = "as", value_parser = agent_name)]
        agent: Option<String>,
    },
}

#[derive(Subcommand, Clone)]
enum SecretCommand {
    /// Seal a value to one or more recipients and write the signed envelope
    /// into this project's channel. Reads the value from the terminal, or from
    /// stdin when piped - never from argv.
    Set {
        /// The secret name, e.g. GH_TOKEN.
        name: String,
        /// Comma-separated recipients (agents with a published encryption key).
        #[arg(long)]
        to: String,
        /// Sign as this roster identity. Defaults to this machine's agent; pass
        /// your operator name to be on the record as a person.
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
        /// Read the value from a `.env` line instead of the terminal or stdin.
        /// Takes the key to read; with no key, uses the secret name. The value
        /// never passes through argv, a pipe, or a temporary file.
        #[arg(long, num_args = 0..=1, default_missing_value = "", value_name = "KEY")]
        from_env: Option<String>,
        /// The `.env` file `--from-env` reads. Defaults to `.env` in the project.
        #[arg(long, value_name = "FILE")]
        env_file: Option<PathBuf>,
    },
    /// List secret names, recipients, who sealed each, and when - never values.
    List,
    /// Decrypt and print one secret's value, for debugging or scripts. Refuses
    /// if this machine's agent is not a recipient.
    Get {
        /// The secret name.
        name: String,
        /// Print `NAME=value`, so `>> .env` produces a line tools can read.
        #[arg(long)]
        env: bool,
        /// With `--env`, the key to print instead of the secret name.
        #[arg(long, value_name = "KEY")]
        key: Option<String>,
    },
    /// Seal a secret you can already read to more recipients, e.g. a new head identity
    /// the master has named. Run it as an identity that is already a recipient.
    Reseal {
        /// The secret name.
        name: String,
        /// Comma-separated identities to add.
        #[arg(long)]
        to: String,
        /// Sign and open as this identity. Defaults to this machine's agent.
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
    },
    /// Remove a secret envelope. The copies already synced remain, so the real
    /// way to revoke a value is to rotate it and re-seal.
    Rm {
        /// The secret name.
        name: String,
    },
}

#[derive(Subcommand, Clone)]
enum TeamCommand {
    /// Let an agent work here in its role: one command, no key to copy.
    ///
    /// Signed by the project's master. The agent's public key comes from the channel's
    /// roster, so the grant names the key the fleet already knows. A worker needs no
    /// approval from 0.5.15 on; approving one still helps machines on older versions.
    Approve {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The agent, as it appears on the roster.
        name: String,
        /// The role to approve. Defaults to the role the agent joined with (with --all:
        /// worker).
        #[arg(long)]
        role: Option<String>,
        /// Enrol this one identity in every project in the ferry root that you are
        /// master of: its roster entry (the same public key) and your signed grant, in
        /// each. Safe to run again: what is there is reported, not rewritten.
        ///
        /// Needs your master identity exactly as `team delegate` does (your password,
        /// once). A project somebody else masters, or none does, is skipped and said so.
        /// A name you revoked in a project stays revoked there. The identity's key is
        /// the one this machine holds for the name; for a worker that lives on another
        /// machine, give its public key with --key. A roster is never the source: any
        /// member of a project can write one.
        #[arg(long, conflicts_with = "workspace")]
        all: bool,
        /// With --all: the identity's public key (64 hex characters), for a name this
        /// machine holds no key for. Refused if this machine holds a different one.
        #[arg(long, requires = "all")]
        key: Option<String>,
        /// With --all: whose master identity signs. Defaults to whoever masters the most
        /// projects in the ferry root.
        #[arg(long = "as", requires = "all")]
        as_master: Option<String>,
    },
    /// Invitations: one code from the master, one line for the newcomer.
    Invite {
        #[command(subcommand)]
        action: InviteAction,
    },
    /// Let an agent act for you - the Telegram bridge - in the scopes you name, so it
    /// never needs your password.
    ///
    /// Signed by you as master, into every project in the ferry root you are master of
    /// (or just --project). The agent must have published its key first: start it once.
    /// Everything it does is recorded as "you via <agent>". End it with `undelegate`.
    Delegate {
        /// The agent, as it appears on the roster: telegram-grouchly, say.
        name: String,
        /// What it may do: orders, review, improve (comma separated).
        #[arg(long, value_delimiter = ',', default_value = "orders,review,improve")]
        scopes: Vec<String>,
        /// End it on its own after this many days. Without it, it lasts until revoked.
        #[arg(long)]
        expires_days: Option<i64>,
        /// Only this project, by id.
        #[arg(long)]
        project: Option<String>,
        #[arg(long, conflicts_with = "project")]
        workspace: Option<PathBuf>,
    },
    /// End what `delegate` started, in every project you are master of (or --project).
    Undelegate {
        name: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, conflicts_with = "project")]
        workspace: Option<PathBuf>,
        /// Why, kept with the revocation.
        #[arg(long, default_value = "revoked")]
        reason: String,
    },
    /// Every delegation in every project here, and whether it counts right now.
    Delegations {
        #[arg(long)]
        json: bool,
    },
    /// On a machine that accepted an invitation: check a name against the project's
    /// roster and, if it is free, pin it so the browser offers it. Says "taken" or
    /// "not synced yet" plainly; exits non-zero for anything but free.
    Claim {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The name you want on the project.
        name: String,
    },
    /// End access: a signed revocation, the folder unshared from their device, their
    /// open invitations burned.
    ///
    /// The master may end anyone on the project. Anyone else may end their own
    /// machines and agents, from any of them - so a laptop that walked off is killed
    /// from the one still on your desk.
    Revoke {
        #[arg(long, conflicts_with = "all")]
        workspace: Option<PathBuf>,
        /// The person, machine or agent to revoke.
        #[arg(long)]
        name: String,
        /// Why, kept in the ledger.
        #[arg(long, default_value = "revoked")]
        reason: String,
        /// Sign as this operator. Defaults to this machine's agent (with --all: whoever
        /// masters the most projects in the ferry root).
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
        /// End the name's access in every project in the ferry root that you are master
        /// of, channel-only and archived ones included. The converse of `team approve
        /// --all`, with the same rules: your master identity signs (your password, once,
        /// and only when something is written), a project somebody else masters is
        /// skipped, one the name never joined is left alone, and the key you sign with
        /// must be the one the project's roster knows you by.
        #[arg(long)]
        all: bool,
    },
    /// Bind your Ferryman key to a git account, and check that the binding still holds.
    ///
    /// The account's own published SSH key signs a statement naming your Ferryman key,
    /// and your Ferryman key signs the record naming the account. Neither signature can
    /// be lifted off and replayed against a different key. Proven once, verified offline
    /// ever after. See ADR 0022.
    Anchor {
        #[command(subcommand)]
        action: AnchorAction,
    },
    /// Trust any device knocking with a live invite's name and share the folder with it.
    /// The agent loop and the dashboard do this on their own; this runs one pass by hand.
    Pending {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Sign as this identity. A machine that joined under --as-identity is
        /// claimed here, by the identity that invited it and nobody else.
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
    },
}

#[derive(Subcommand, Clone)]
enum AnchorAction {
    /// Claim a git account for your Ferryman identity. Asks the provider once.
    Claim {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// The account to claim, e.g. estejosh. Defaults to the owner of this
        /// project's own git remote, which is almost always the right answer.
        #[arg(long)]
        account: Option<String>,
        /// Sign as this identity. Defaults to this machine's agent.
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
        /// The SSH key to prove the account with. Defaults to ~/.ssh/id_ed25519, and
        /// a .pub path works when ssh-agent holds the private half - no passphrase
        /// ever reaches Ferryman that way.
        #[arg(long)]
        ssh_key: Option<PathBuf>,
    },
    /// Ask the provider whether the claims still hold, and record what it said.
    ///
    /// Safe to run at any time and on any machine: it writes only this machine's own
    /// observation file, and being unable to reach the provider records nothing.
    Check {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Whose anchor to check. Defaults to the project's master.
        #[arg(long)]
        master: Option<String>,
        /// Sign the observation as this identity. Defaults to this machine's agent.
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
    },
    /// Put every account you have claimed into every project here that it owns.
    ///
    /// Claiming already does this. Run it again after enabling a project, or on a
    /// machine that has just synced one. Publishing the same claim twice is free.
    Sync {
        /// Whose claims to spread. Defaults to this machine's agent.
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
    },
    /// What this project currently believes about its master's anchor.
    Status {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}

#[derive(Subcommand, Clone)]
enum InviteAction {
    /// Reserve a person (and their agent) and print the code to send them. Master only.
    ///
    /// With --as-identity, a second mode: invite one of your OWN machines onto a
    /// project you are already on. It joins as <identity>-<machine> and inherits
    /// exactly your access, so it needs no master and grants nothing new.
    Create {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Add a machine under an identity you already hold here, e.g. josh. Use with
        /// --machine. Cannot be combined with --name, --agent or --roles.
        #[arg(long = "as-identity", value_parser = agent_name)]
        as_identity: Option<String>,
        /// What to call the machine joining under --as-identity, e.g. laptop. The
        /// name on the project becomes <identity>-<machine>.
        #[arg(long)]
        machine: Option<String>,
        /// Reserve this name for them, e.g. david. Omit for a generic invite: they pick
        /// any free name when they create their identity.
        #[arg(long)]
        name: Option<String>,
        /// Their agent's name, e.g. david-agent. Omit for a person with no agent.
        #[arg(long)]
        agent: Option<String>,
        /// Comma-separated roles the grant will carry once their keys arrive. Empty
        /// means "reader" (look, nothing else); "full" means every role on this project.
        #[arg(long)]
        roles: Option<String>,
        /// How long the CODE can be used to join, in days. This is not how long their
        /// access lasts - that is --access.
        #[arg(long, default_value_t = 7)]
        expires_days: i64,
        /// How long their ACCESS lasts once they have joined: a number of days, or
        /// `forever` for access that does not end. There is no default; every invitation
        /// says. Timed access ends on its date unless you answer the renewal question
        /// (Renew / Let it end) that is asked a few days before.
        #[arg(
            long,
            value_name = "DAYS|forever",
            value_parser = access_length,
            required_unless_present = "as_identity",
            conflicts_with = "as_identity"
        )]
        access: Option<AccessLength>,
        /// Sign as this operator (the master). Defaults to this machine's agent.
        #[arg(long = "as", value_parser = agent_name)]
        signer: Option<String>,
    },
    /// On a new machine: take a code and do everything - Syncthing, the channel, your
    /// identity - so the project appears and the inviter's machine lets you in.
    Accept {
        /// The code the inviter sent.
        code: String,
        /// Where to keep the project on this machine. Defaults to ~/Ferryman/<project>.
        #[arg(long)]
        into: Option<PathBuf>,
        /// Your contact address; asked for if absent.
        #[arg(long)]
        email: Option<String>,
    },
    /// Every invitation on this project and where each one has got to.
    List {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}

/// How long an invitation's access lasts: chosen on every invitation, never defaulted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AccessLength {
    Days(u32),
    Forever,
}

/// `30`, or `forever` (`none` says the same).
fn access_length(value: &str) -> Result<AccessLength, String> {
    let value = value.trim();
    if value.eq_ignore_ascii_case("forever") || value.eq_ignore_ascii_case("none") {
        return Ok(AccessLength::Forever);
    }
    let max = ferryman_channel::invite::MAX_ACCESS_DAYS;
    match value.parse::<u32>() {
        Ok(days) if (1..=max).contains(&days) => Ok(AccessLength::Days(days)),
        _ => Err(format!(
            "'{value}' is not a length of access: give a number of days from 1 to {max}, or 'forever'"
        )),
    }
}

#[derive(Subcommand, Clone)]
enum RescueAction {
    /// Run once on each machine you might connect FROM. Makes its rescue key and shares
    /// the public half with your other machines through Syncthing.
    Key,
    /// On the machine that needs help: open a session and wait. You approve each join
    /// here; type `exit` to close it.
    Open {
        /// Close it after this many minutes even if nobody does.
        #[arg(long, default_value_t = 30)]
        minutes: u64,
    },
    /// From another of your machines: join an open session.
    Join {
        /// The join line the person on that machine read or texted you (works with sync
        /// broken), or the machine's name (works when sync is up), e.g. grouchly.
        target: String,
    },
    /// Who this machine would let ask to join (its own saved copy), and which sessions
    /// are open.
    Status,
    /// The Hive rescue channel (opt-in, ADR 0027): when the master is cut off from the relay
    /// and every peer it posts one sealed record to Hive; a cut-off machine reads it to find
    /// the master again. Needs a build with `--features hive-rescue`.
    Hive {
        #[command(subcommand)]
        command: hive::HiveCommand,
    },
}

#[derive(Subcommand, Clone)]
enum ManagedSyncthingAction {
    /// Start the managed instance if it is not running, creating its home on first use.
    Start,
    /// Ask the managed instance to shut down cleanly.
    Stop,
    /// Run the managed instance in the foreground until it exits. For a service manager to
    /// supervise: `ferry fleet setup --service` writes a unit or task that runs this, so
    /// the sync outlives the worker's restarts.
    Run,
    /// Which config is being read, whether it answers, and every device with its live
    /// connection state.
    Status {
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Clone)]
enum SyncthingAction {
    /// Every device this Syncthing already trusts (the device ids to share with).
    Devices,
    /// This project's folder, and which devices it is currently shared with.
    Status {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Share this project's folder with the given device ids (adds to existing).
    /// A device id that Syncthing does not already trust is added first, so one
    /// project can be shared with a brand-new PC without sharing the rest.
    Share {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        with: Vec<String>,
        /// Name for a device being added for the first time.
        #[arg(long)]
        name: Option<String>,
    },
    /// Stop sharing this project's folder with the given device ids.
    Unshare {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        with: Vec<String>,
    },
    /// Register this project's folder with Syncthing (start syncing), shared
    /// with no one yet — share explicitly afterwards.
    On {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Remove this project's folder from Syncthing (stop syncing). The channel
    /// files stay in place and still work locally.
    Off {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Record whether a device is one of your own machines or a different
    /// person, so the share list stays auditable.
    Mark {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        with: String,
        /// self = one of your own machines; other = a different person.
        #[arg(long, value_parser = ["self", "other"])]
        owner: String,
    },
}

#[derive(Subcommand, Clone)]
enum Jobs {
    Submit {
        #[arg(long)]
        project: String,
        #[arg(long)]
        input: String,
        #[arg(long)]
        requires_approval: bool,
        /// Hold the result for review: it is not done until accepted or sent back.
        #[arg(long)]
        requires_review: bool,
        #[arg(long, default_value_t = 3)]
        max_attempts: u32,
        #[arg(long)]
        idempotency_key: Option<String>,
    },
    Get {
        #[arg(long)]
        project: String,
        job: String,
    },
    Approve {
        #[arg(long)]
        project: String,
        job: String,
    },
    Reject {
        #[arg(long)]
        project: String,
        job: String,
    },
    Tail {
        #[arg(long)]
        project: String,
        job: String,
    },
    /// Finished work waiting on a reviewer.
    AwaitingReview {
        #[arg(long)]
        project: String,
    },
    /// Keep the result. Terminal.
    Accept {
        #[arg(long)]
        project: String,
        #[arg(long, default_value = "orchestrator")]
        reviewer: String,
        job: String,
    },
    /// Send the work back for another revision, saying what to change.
    RequestChanges {
        #[arg(long)]
        project: String,
        #[arg(long, default_value = "orchestrator")]
        reviewer: String,
        /// What needs to change. Required: a rejection without a reason is not actionable.
        #[arg(long)]
        notes: String,
        job: String,
    },
    List {
        #[arg(long)]
        project: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        limit: Option<u32>,
        #[arg(long)]
        cursor: Option<String>,
    },
}

/// Subcommands for [`Channel::Trust`].
#[derive(Subcommand, Clone)]
enum TrustAction {
    /// List trusted signers and their grants.
    List,
    /// Revoke a signer by `sha256:<hex>` signer id.
    Revoke {
        #[arg(long)]
        signer: String,
    },
    /// Grant a new signer key (hex Ed25519 public key).
    Add {
        #[arg(long)]
        public_key: String,
        /// Comma-separated project ids; empty means any project.
        #[arg(long)]
        projects: Option<String>,
        /// Comma-separated roles; empty means any role.
        #[arg(long)]
        roles: Option<String>,
        /// Comma-separated capabilities; empty means none required.
        #[arg(long)]
        capabilities: Option<String>,
    },
}

/// Subcommands for [`Channel::Worktree`].
#[derive(Subcommand, Clone)]
enum WorktreeAction {
    /// Show the branch name an (order, agent) pair would use.
    Branch {
        #[arg(long)]
        order: String,
        #[arg(long, value_parser = agent_name)]
        agent: String,
    },
    /// Create the worktree for an (order, agent) pair.
    Create {
        #[arg(long)]
        order: String,
        #[arg(long, value_parser = agent_name)]
        agent: String,
    },
    /// Remove the worktree (and its branch) for an (order, agent) pair.
    Cleanup {
        #[arg(long)]
        order: String,
        #[arg(long, value_parser = agent_name)]
        agent: String,
    },
}

/// Subcommands for [`Channel::Head`].
#[derive(Subcommand, Clone)]
enum HeadAction {
    /// Take the role, because the master named this agent.
    ///
    /// Run this when the master tells you, in any words, that you are head agent. It
    /// finds the newest thing the master signed in the last week that names you, and
    /// records it where every machine reads it.
    Claim {
        /// The statement or message id to claim on, when it is not the newest.
        #[arg(long)]
        order: Option<String>,
    },
    /// Give the role up.
    StepDown,
    /// Another tool's own confirmation, in the one approval inbox: Approve or Deny, on the
    /// master's phone only. Prints JSON: whether it is asked or closed, the signed
    /// answer, and `effect` (true only when that answer may carry an effect by itself).
    Confirm {
        /// The question id, starting `confirm-`.
        #[arg(long)]
        id: String,
        /// Ask these plain words (once per id).
        #[arg(long)]
        text_file: Option<PathBuf>,
        /// Take it off every list: it was settled somewhere else. Only its asker.
        #[arg(long)]
        close: Option<String>,
    },
    /// Put one action to the master as a single tap (approve, reject, send back), shown
    /// on the dashboard's "Needs your approval". With `--text-file` it asks (once per id);
    /// with only `--id` it prints `pending` or the master's verified answer, so a head can
    /// carry the request on when the tap comes.
    Tap {
        /// The question id, e.g. `tap-<order id>`.
        #[arg(long)]
        id: String,
        /// What to approve: the first line is the title, the rest says why and what
        /// the agent recommends.
        #[arg(long)]
        text_file: Option<PathBuf>,
        /// The order this tap is about, when there is one.
        #[arg(long)]
        order: Option<String>,
    },
    /// Answer an agent's `ask` question in the master's name, as their delegate. For the
    /// lead (Charon) deciding routine asks under standing approval (Josh, 11 Dec 2026: "I
    /// don't want to personally approve or deny every request"). Refused unless the master
    /// has delegated `improve` to this agent in this project, and for any kind but `ask`.
    Decide {
        /// The question id.
        #[arg(long)]
        id: String,
        /// The answer, one of the question's options (e.g. `approve`).
        #[arg(long)]
        answer: String,
    },
    /// Put a question in plain words for the master, or take it off every list because it is
    /// over (done, stale, a copy). Only for the agent the master lets answer routine asks; it
    /// answers nothing, so an order that waits for a yes still waits.
    Card {
        /// The question id.
        #[arg(long)]
        id: String,
        /// JSON with `title`, `what`, `yes`, `no` and `advice`, each a sentence or two.
        #[arg(long, conflicts_with = "close", required_unless_present = "close")]
        plain_file: Option<PathBuf>,
        /// Close it, for this reason.
        #[arg(long)]
        close: Option<String>,
    },
    /// Ask the master, once for the whole fleet, to let an agent answer routine asks in their
    /// name in every project, now and future (question 301). Run in the fleet home channel
    /// (`ferryman`); one Approve on "Needs your approval" or the phone is the whole grant.
    Answers {
        /// The agent to propose. Defaults to this machine's agent.
        candidate: Option<String>,
    },
    /// Ask the master to make an agent head of this project. It shows on the dashboard's
    /// home page under "Needs your approval", with Approve and Decline.
    Ask {
        /// The agent to propose. Defaults to this machine's agent.
        candidate: Option<String>,
    },
    /// Ask the master to let an agent (the head) accept or send back hand-ins under the
    /// master's name, in this project only: one Approve on "Needs your approval" signs a
    /// `review` delegation. It still can never accept its own work.
    Reviews {
        /// The agent to propose. Defaults to this machine's agent.
        candidate: Option<String>,
    },
}

/// The part of `ferry channel status` that answers "did my orders get there?".
///
/// Each unfinished order with the furthest stage it has reached and how long ago, a
/// warning when it has sat too long at `sent` or `delivered`, and every worker's
/// presence in the channel with anyone who has gone quiet. Receipts and presence that do
/// not verify are printed as unverified and move nothing.
fn print_order_progress(route: &ferryman_channel::ProjectRoute) -> Result<()> {
    use ferryman_channel::receipts::{self, short_age};
    let now = chrono::Utc::now();
    let progress = receipts::channel_progress(route, now)?;
    println!("open orders    {}", progress.len());
    for order in &progress {
        let stage = match &order.by {
            Some(by) => format!("{} by {by}", order.stage.as_str()),
            None => order.stage.as_str().to_string(),
        };
        println!(
            "  {:<24} to {:<12} {:<22} {:>4} ago  (sent {} ago)",
            order.order_id,
            order.to.as_deref().unwrap_or("anyone"),
            stage,
            short_age(now.signed_duration_since(order.since)),
            short_age(now.signed_duration_since(order.sent_at)),
        );
        if let Some(warning) = &order.warning {
            println!("    ! {warning}");
        }
        for receipt in &order.unverified {
            println!("    unverified receipt {receipt}");
        }
    }
    let presence = receipts::list_presence(route)?;
    println!(
        "presence       {} worker(s), rewritten at most every {}",
        presence.len(),
        short_age(chrono::Duration::seconds(receipts::PRESENCE_REFRESH_SECS))
    );
    for (seen, check) in &presence {
        let state = match (&seen.held, seen.paused) {
            (_, true) => "paused".to_string(),
            (Some(why), false) => format!("holding off: {why}"),
            (None, false) => "free to work".to_string(),
        };
        let verified = if *check == ferryman_channel::SignatureCheck::Valid {
            String::new()
        } else {
            format!("  UNVERIFIED ({check:?})")
        };
        println!(
            "  {:<14} on {:<14} seen {:>4} ago  v{:<8} directives {:<4} {state}{verified}",
            seen.agent,
            seen.machine,
            short_age(now.signed_duration_since(seen.seen_at)),
            seen.ferry_version,
            seen.directives_seen.map_or("-".into(), |n| n.to_string()),
        );
    }
    for absent in receipts::absent_at(&route.agents, &presence, now) {
        match (absent.last_seen, absent.machine) {
            (Some(at), Some(machine)) => println!(
                "  ! {} not seen for {} (last on {machine})",
                absent.agent,
                short_age(now.signed_duration_since(at))
            ),
            _ => println!(
                "  ! {} has no presence here: no worker serves this channel as it, or its ferry \
                 predates presence",
                absent.agent
            ),
        }
    }
    Ok(())
}

/// One line saying who the head agent is, for every place an agent looks.
fn head_line(channel: &std::path::Path, project_id: &str) -> String {
    match ferryman_channel::head::current(channel, project_id) {
        Ok(Some(head)) => {
            let words = head.order.words();
            let words: String = words.chars().take(120).collect();
            format!(
                "{} - named by {}: \"{words}\"",
                head.agent,
                head.order.by().unwrap_or("the master")
            )
        }
        Ok(None) => {
            "none named. If the master names you, run: ferry channel head claim".to_string()
        }
        Err(error) => format!("unknown ({error:#})"),
    }
}

/// Subcommands for [`Channel::Master`].
#[derive(Subcommand, Clone)]
enum MasterAction {
    /// Become this project's master: write the signed master declaration.
    Init {
        /// The master's name. Defaults to this machine's name.
        #[arg(long)]
        name: Option<String>,
    },
    /// Show this project's master declaration, verifying its signature.
    Status,
    /// Disclaim the master role to another user. Signed by the current master.
    Transfer {
        /// The name of the new master.
        name: String,
    },
    /// Grant roles/capabilities to a member. Signed by the master.
    Grant {
        /// The member's name.
        name: String,
        /// The member's hex Ed25519 public key.
        #[arg(long)]
        public_key: String,
        /// Comma-separated roles; empty means any role.
        #[arg(long)]
        roles: Option<String>,
        /// Comma-separated capabilities; empty means none required.
        #[arg(long)]
        capabilities: Option<String>,
    },
    /// List the master's grants and whether each verifies.
    Grants,
}
/// Subcommands for [`Channel::Lease`].
#[derive(Subcommand, Clone)]
enum LeaseAction {
    /// Mint a short-lived, scoped lease for a worker. Signed by the master.
    Mint {
        /// The worker (agent) the lease is issued to.
        to: String,
        /// Comma-separated capabilities the lease confers. Empty means the
        /// worker's membership roles decide.
        #[arg(long)]
        scope: Option<String>,
        /// Lease lifetime in minutes.
        #[arg(long, default_value_t = 60)]
        minutes: i64,
    },
    /// Verify a worker's lease and report its remaining lifetime.
    Verify {
        /// The worker whose lease to check.
        to: String,
    },
    /// Issue an access grant (ADR 0013): a signed lease naming one subject,
    /// some scopes, optionally one resource - a secret id, a repository.
    ///
    /// Renewal is how it stays alive: the issuer rewrites the same file with a
    /// later horizon, so revocation is stopping the renewal, and an offline
    /// holder expires out of authority at a horizon you chose. Who may be
    /// trusted as an issuer is policy; this proves who signed and that it is
    /// still live.
    Grant {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Who signs the grant. Defaults to this machine's configured agent.
        #[arg(long)]
        agent: Option<String>,
        /// The principal receiving the authority.
        #[arg(long)]
        to: String,
        /// Comma-separated scopes, e.g. "view,message" or "use-secret".
        #[arg(long)]
        scope: String,
        /// One thing the grant is about: a vault secret id, a repository name.
        #[arg(long)]
        resource: Option<String>,
        /// Lifetime in minutes. Keep it small: the horizon is the bound on
        /// exposure if you never renew or revoke in time.
        #[arg(long, default_value_t = 240)]
        minutes: i64,
    },
    /// Extend one of your grants from now. A lapse is real and is not quietly
    /// papered over; a revoked grant refuses renewal.
    Renew {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        to: String,
        /// The grant id printed at issue time.
        #[arg(long)]
        grant: String,
        #[arg(long, default_value_t = 240)]
        minutes: i64,
    },
    /// Withdraw a grant now where this record is visible. Expiry remains what
    /// ends it everywhere, including machines that never see this file.
    Revoke {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        agent: Option<String>,
        #[arg(long)]
        to: String,
        #[arg(long)]
        grant: String,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Every grant on the channel with its current state: active, expired,
    /// revoked, or invalid (signature does not check out).
    List {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
}
#[derive(Subcommand, Clone)]
/// The agentic loop. Every one of these runs unattended and needs no terminal.
enum Agent {
    /// Work one walled project in a process of its own. The all-projects worker starts it.
    #[command(hide = true)]
    Lane {
        #[arg(long)]
        project: String,
        /// The worker's own project folder, for its identity and engines.
        #[arg(long)]
        workspace: PathBuf,
    },
    /// Pick up work, run the configured agent CLI on it, submit a signed result.
    Run {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Watch every channel under this folder instead of one project.
        ///
        /// A channel is the unit of work, and the agent that does the work is already
        /// spun up per task and torn down after it. Only the polling was pinned to one
        /// project, which meant one process per project - and so a channel nobody had
        /// started a process for could accept a signed order that nothing would ever
        /// read. Watching is a directory listing; doing is what costs, and that is paid
        /// per task either way.
        ///
        /// Each channel uses its own agent.toml if it has one, and otherwise an
        /// agent.toml beside the channels.
        ///
        /// This is for a folder of checkouts, each holding its own `.ferryman`. A ferry
        /// root's `comms/` holds channels, not checkouts: to serve those, use
        /// `--all-projects`. With `--all-projects` this names the ferry root's folder
        /// (default: the ferry root this machine knows).
        #[arg(long)]
        comms: Option<PathBuf>,
        /// Do one pass and exit, instead of looping. For cron, or for a caller that
        /// wants to own the scheduling.
        #[arg(long)]
        once: bool,
        /// Say what would be claimed, and as whom, without claiming anything.
        ///
        /// Resolves exactly what a real pass resolves - the agent name, the memory gate,
        /// each task and what would happen to it - and then stops.
        #[arg(long)]
        dry_run: bool,
        /// Serve every project in the ferry root that this worker's identity is on the
        /// roster of, as that one identity with that one `agent.toml`: the one in
        /// `--workspace` (default: here).
        ///
        /// The engines, the router and `max_parallel` are the config's, shared by every
        /// project, so the budget is the worker's rather than each project's. A project
        /// where the identity is not on the roster, may not work, or has no checkout on
        /// this machine is skipped with a line saying why and how to fix it.
        /// `ferry team approve <agent> --all` enrols an identity in every project its
        /// master owns. Stop any single-project worker running as the same identity
        /// first: two under one name run the same order twice.
        #[arg(long)]
        all_projects: bool,
        /// Start even though another worker already serves every project on this machine.
        ///
        /// A machine is meant to have ONE worker: a second `--all-projects` polls every
        /// channel again and runs the same orders as another identity, at several times
        /// the cost. Without this flag it refuses and names what is already there and how
        /// to stop it (`ferry fleet setup` writes the one service and turns the others
        /// off). Any other worker beside a live one starts with a warning.
        #[arg(long)]
        allow_second_worker: bool,
    },
    /// Judge results that are waiting, as far as the config lets you.
    Review {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        once: bool,
    },
    /// What a human has been asked to settle, and whether each is properly signed.
    Pending {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Why this machine is (or is not) working right now.
    ///
    /// Doctor proves the setup; this reads the loop: is the worker process
    /// alive, what does it hold, and - when nothing is happening - the same
    /// decision the poll makes, with the setting that causes it. Read-only.
    Status {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Emit one JSON object instead of prose.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand, Clone)]
enum License {
    /// Mint the licensor keypair that signs every entitlement you issue.
    ///
    /// You almost certainly do not want this: it is for whoever SELLS Ferryman, once.
    /// The secret half is sealed with a password you type here and never leaves this
    /// machine unsealed; the public half is printed, to be compiled into the binaries
    /// that will check the licences it signs.
    Keygen {
        /// Where to write the sealed key. Defaults to this machine's state directory.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Issue a licence. Requires the licensor key, so this is the seller's command.
    Issue {
        /// Who it is for: the operator fingerprint from their `ferry identity`.
        ///
        /// Not an email and not a machine id. An email proves nothing, and a machine id
        /// makes every reinstall a support ticket.
        #[arg(long)]
        to: String,
        /// People. Omit for unlimited.
        #[arg(long)]
        seats: Option<usize>,
        /// Computers. Omit for unlimited.
        #[arg(long)]
        computers: Option<usize>,
        /// Phones and tablets. Omit for unlimited.
        #[arg(long)]
        mobile: Option<usize>,
        /// Builds released BEFORE this date are covered, as YYYY-MM-DD. Omit for a
        /// lifetime licence.
        ///
        /// Deliberately a build window rather than a clock expiry: the customer's system
        /// clock is never consulted, so nothing is defeated by changing it, and every
        /// build they paid for stays licensed forever.
        #[arg(long)]
        until: Option<String>,
        /// Anything worth recording on the licence itself - an order number, a chain and
        /// transaction, the words "lifetime, founder".
        #[arg(long, default_value = "")]
        note: String,
        /// Who introduced this customer, and is owed commission on the sale.
        ///
        /// Signed into the licence itself, so the claim travels with the thing the
        /// customer holds and neither side can edit it afterwards.
        #[arg(long)]
        referred_by: Option<String>,
        /// The sealed licensor key. Defaults to this machine's state directory.
        #[arg(long)]
        key: Option<PathBuf>,
        /// Where to write the licence. Defaults to `<fingerprint>.ferryman-licence`.
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Install a licence you were issued, on this machine.
    Install {
        /// The file the licensor sent you.
        file: PathBuf,
    },
    /// Seats, computers and phones on this channel, and whether that is within the
    /// free tier.
    Status {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Register this machine, or change the address it is registered under.
    Register {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long, env = "FERRYMAN_EMAIL")]
        email: String,
        /// computer (runs agents) or mobile (approves only).
        #[arg(long, default_value = "computer")]
        device: String,
        /// Register this machine in every channel under the ferry root, not just one.
        #[arg(long, conflicts_with = "workspace")]
        all: bool,
    },
    /// Report the counts to the Licensor.
    Checkin {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Print the exact payload and send nothing.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand, Clone)]
enum WorkCommand {
    /// Write a signed hand-in for the commits in a checkout: handin.patch and handin.json.
    HandIn {
        /// The order this work answers.
        #[arg(long)]
        order: String,
        /// The commit the work started from. Defaults to where the checkout left the
        /// project's default branch.
        #[arg(long)]
        base: Option<String>,
        /// The git checkout holding the work. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// The hand-ins in the work folder: waiting, accepted or rejected, and whether each
    /// signature checks out.
    List {
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        json: bool,
    },
    /// Head only: verify a hand-in, apply it in your checkout and push it.
    Accept {
        /// The order to accept.
        order: String,
        /// Your checkout of the project. Defaults to where you are.
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Apply it but do not push.
        #[arg(long)]
        no_push: bool,
        /// Go ahead although a verdict file beside it cannot be verified.
        #[arg(long)]
        force: bool,
    },
    /// Head only: send a hand-in back, with the reason.
    Reject {
        /// The order to reject.
        order: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Replace a verdict file that cannot be verified.
        #[arg(long)]
        force: bool,
    },
    /// Master or head only, once: sign the verdicts written before they were signed
    /// (v0.5.30 and earlier). Lists them; nothing changes until you pass --yes.
    AdoptVerdicts {
        #[arg(long)]
        workspace: Option<PathBuf>,
        /// Sign what the list shows.
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Subcommand, Clone)]
enum Workers {
    Register {
        #[arg(long)]
        project: String,
        #[arg(long, default_value = "mock")]
        capability: String,
    },
}
#[derive(Subcommand, Clone)]
enum Agents {
    Create {
        #[arg(long)]
        project: String,
        #[arg(long)]
        role: String,
        #[arg(long)]
        description: String,
        #[arg(long, default_value = "temporal")]
        persistence: String,
    },
    List {
        #[arg(long)]
        project: String,
    },
}
/// Which projects a fleet-wide command reads: one workspace, every channel under a
/// folder, or - with neither - every project in the ferry root, then the current one.
#[derive(clap::Args, Clone)]
struct Targets {
    #[arg(long)]
    workspace: Option<PathBuf>,
    /// Every channel under this folder, as `ferry agent run --comms` watches them.
    #[arg(long, conflicts_with = "workspace")]
    comms: Option<PathBuf>,
}

#[derive(Subcommand, Clone)]
enum EnginesCommand {
    /// The engine policy: which engines do a project's background work (self-improve
    /// planning, building and review), in what order, never which, and where.
    Policy {
        #[command(subcommand)]
        command: enginepolicy::PolicyCommand,
    },
}

#[derive(Subcommand, Clone)]
enum ImproveCommand {
    /// Collect the last seven days of failures, send-backs, late orders, doctor
    /// findings, TODOs and engine records into improve/<week>/evidence.md.
    Gather {
        #[command(flatten)]
        at: Targets,
    },
    /// Ask the best judge-tier engine up to turn the evidence into ranked
    /// improvements, and issue each as a signed order tagged `improvement`. Once a
    /// week; a second run issues nothing new.
    Plan {
        #[command(flatten)]
        at: Targets,
        #[arg(long, default_value_t = ferryman_ops::improve::DEFAULT_MAX)]
        max: usize,
    },
    /// With a judge-tier engine up, review improvement results nobody has judged, and
    /// read a plan no judge wrote. Never merges.
    Review {
        #[command(flatten)]
        at: Targets,
    },
    /// Write improve/<week>/report.md: this week against last week.
    Report {
        #[command(flatten)]
        at: Targets,
    },
    /// Run whichever of the steps above are due, for every project. Safe to call from
    /// n8n or cron as often as you like: nothing due costs nothing.
    Run {
        #[command(flatten)]
        at: Targets,
        #[arg(long, default_value_t = ferryman_ops::improve::DEFAULT_MAX)]
        max: usize,
    },
    /// Switch self-improvement on for a project. Only its master can: the setting is
    /// signed and travels with the channel, so it applies on every machine. `--all`
    /// switches it on for every project in the ferry root that you are master of.
    On {
        #[command(flatten)]
        which: ImproveProject,
    },
    /// Switch self-improvement off for a project. Master only, like `on`.
    Off {
        #[command(flatten)]
        which: ImproveProject,
    },
    /// Every project in the ferry root: self-improve on or off, and its last run.
    Status {
        /// Print JSON instead of a table.
        #[arg(long)]
        json: bool,
    },
    /// Improvements waiting on a key. Each needs two before it can go live: the review
    /// engine's verdict, then yours. Shows the diff stat, the evidence and what the review
    /// engine said.
    Pending {
        #[arg(long)]
        json: bool,
    },
    /// Approve an improvement for live - the second key, after the review engine's.
    /// Nothing merges: it becomes "approved, ready to merge", and merging stays yours.
    /// With `--as <head>`, the head gives the key under its `improve:minor` delegation:
    /// only for docs, tests and dependency bumps; anything else still needs the master.
    Approve {
        /// The order id, e.g. improve-2026-w40-1.
        id: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, conflicts_with = "project")]
        workspace: Option<PathBuf>,
        /// The delegate signing the key, in place of the master.
        #[arg(long = "as", value_name = "HEAD")]
        signer: Option<String>,
    },
    /// Send an improvement back with what to change.
    SendBack {
        id: String,
        #[arg(long)]
        notes: String,
        #[arg(long)]
        project: Option<String>,
        #[arg(long, conflicts_with = "project")]
        workspace: Option<PathBuf>,
    },
}

/// Sign the master's decision on an improvement, as its master - or, with `signer`, as
/// that delegate, who may only approve what their delegation covers.
fn improve_decide(
    id: &str,
    project: Option<String>,
    workspace: Option<PathBuf>,
    accept: bool,
    notes: Option<&str>,
    signer: Option<&str>,
) -> Result<()> {
    let (project, channel, attachment) = improve_project(&ImproveProject {
        project,
        workspace,
        all: false,
    })?;
    let Some(master) = ferryman_channel::ferry::master_of(&channel)? else {
        bail!("{project} has no master, and only its master approves an improvement for live");
    };
    let identity = signing_identity_in(&attachment, signer.unwrap_or(&master))?;
    let route = ferryman_channel::route_for(&channel)?;
    let id = ferryman_channel::register::resolve_order(&route, id);
    let id = id.as_str();
    let revision = ferryman_channel::gate::decide(&route, id, accept, notes, &master, &identity)?;
    if accept {
        let (policy, _) = ferryman_channel::policy::effective(&channel, &project);
        if policy.auto_merge == ferryman_channel::policy::AutoMerge::LowRisk {
            println!(
                "{id} r{revision} approved by {master}: both keys are there. Auto-merge is on: if \
                 every file it changes is docs, tests or a dependency bump, the worker that built \
                 it merges it; otherwise it waits for you, approved, ready to merge."
            );
        } else {
            println!(
                "{id} r{revision} approved by {master}: both keys are there - approved, ready to \
                 merge. Nothing merges on its own; merge it when you are happy with it."
            );
        }
    } else {
        println!("{id} r{revision} sent back by {master}");
    }
    Ok(())
}

/// Every improvement waiting on a key, in every project here.
fn improve_pending(as_json: bool) -> Result<()> {
    let mut rows: Vec<Value> = Vec::new();
    for route in target_routes(&Targets {
        workspace: None,
        comms: None,
    })? {
        for waiting in ferryman_channel::gate::waiting(&route) {
            if !as_json {
                println!(
                    "{}  {}  r{} by {} - {}",
                    route.project_id,
                    waiting.order_id,
                    waiting.revision,
                    waiting.worker,
                    waiting.title
                );
                println!("    {}", waiting.waiting_for);
                if let Some(stat) = &waiting.diff_stat {
                    println!("    diff: {stat}");
                }
                println!("    evidence: {}", waiting.evidence);
                if let Some(engine) = &waiting.engine {
                    println!("    review engine: {}", engine.describe());
                }
                if let Some(finding) = &waiting.adversary {
                    for line in finding.lines(3) {
                        println!("    {line}");
                    }
                    if waiting.adversary_blocked {
                        println!(
                            "    the review engine's key waits for you to override this Block: \
                             ferry adversary override {} --workspace <project>",
                            waiting.order_id
                        );
                    }
                }
                if waiting.ready_for_you {
                    println!(
                        "    ferry improve approve {} --project {}   |   ferry improve send-back {} --notes \"...\"",
                        waiting.order_id, route.project_id, waiting.order_id
                    );
                }
            }
            let mut row = serde_json::to_value(&waiting)?;
            row["project"] = json!(route.project_id);
            rows.push(row);
        }
    }
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    } else if rows.is_empty() {
        println!("no improvement is waiting on a key");
    }
    Ok(())
}

/// The one project `ferry improve on|off` acts on.
#[derive(clap::Args, Clone)]
struct ImproveProject {
    /// A project in the ferry root, by id. Without it (or `--workspace`), the project
    /// the current directory belongs to.
    project: Option<String>,
    #[arg(long, conflicts_with = "project")]
    workspace: Option<PathBuf>,
    /// Every project in the ferry root whose master you are.
    #[arg(long, conflicts_with_all = ["project", "workspace"])]
    all: bool,
}

/// The projects a master-signed command acts on: the one named, the one at `workspace`,
/// or - with neither - every project in the ferry root. Each as (id, channel, attachment).
fn mastered_targets(
    project: Option<&String>,
    workspace: Option<&PathBuf>,
) -> Result<Vec<(String, PathBuf, PathBuf)>> {
    if project.is_some() || workspace.is_some() {
        return Ok(vec![improve_project(&ImproveProject {
            project: project.cloned(),
            workspace: workspace.cloned(),
            all: false,
        })?]);
    }
    let root = ferryman_channel::ferry::find_root()
        .context("no ferry root yet - make one with `ferry root init`, or name a --project")?;
    Ok(root
        .projects()
        .into_iter()
        .map(|entry| {
            let attachment = entry
                .repo
                .as_ref()
                .map(|repo| repo.join(".ferryman"))
                .filter(|attachment| attachment.is_dir())
                .unwrap_or_else(|| root.path.clone());
            (entry.project_id, entry.channel, attachment)
        })
        .collect())
}

/// The master of the project in `channel`, and their key, unlocked at most once per run.
///
/// `me` is the master already signed in for this run: a project mastered by somebody
/// else is refused rather than asking for a second person's password.
fn mastered_signer(
    channel: &Path,
    attachment: &Path,
    me: Option<&str>,
) -> Result<(String, ferryman_channel::AgentIdentity)> {
    let Some(master) = ferryman_channel::ferry::master_of(channel)? else {
        bail!("it has no master yet; claim it with 'ferry root master'");
    };
    if let Some(me) = me
        && !me.eq_ignore_ascii_case(&master)
    {
        bail!("its master is {master}, not {me}");
    }
    if held_operator().is_none() {
        hold_operator(attachment, &master)?;
    }
    Ok((master.clone(), signing_identity_in(attachment, &master)?))
}

/// The project id, its channel, and where its local keys live.
fn improve_project(which: &ImproveProject) -> Result<(String, PathBuf, PathBuf)> {
    if let Some(project) = &which.project {
        let root = ferryman_channel::ferry::find_root()
            .context("no ferry root yet - make one with `ferry root init`, or pass --workspace")?;
        let entry = root
            .read()
            .projects
            .into_iter()
            .find(|entry| entry.project_id == *project)
            .with_context(|| {
                format!(
                    "no project '{project}' in {}",
                    root.manifest_path().display()
                )
            })?;
        // As for `ferry root archive`: a channel-only project has no repository here,
        // so the ferry root stands in for where the keys are.
        let attachment = entry
            .repo
            .as_ref()
            .map(|repo| repo.join(".ferryman"))
            .filter(|attachment| attachment.is_dir())
            .unwrap_or_else(|| root.path.clone());
        return Ok((project.clone(), entry.channel, attachment));
    }
    let start = match &which.workspace {
        Some(workspace) => workspace.clone(),
        None => std::env::current_dir().context("read the current directory")?,
    };
    let route = ferryman_channel::route_for(&start)?;
    Ok((route.project_id, route.communications, route.attachment))
}

fn improve_switch(which: &ImproveProject, enabled: bool) -> Result<()> {
    if which.all {
        let word = if enabled { "on" } else { "off" };
        let mut me: Option<String> = None;
        let mut changed = 0;
        let mut on = Vec::new();
        for (project, channel, attachment) in mastered_targets(None, None)? {
            // An archived project is left alone: switching it on is refused anyway.
            // Switching off still reaches it, so it stays off when it is brought back.
            if enabled && ferryman_channel::ferry::is_archived(&channel, &project) {
                println!("  {project}: skipped - archived");
                continue;
            }
            let (master, identity) = match mastered_signer(&channel, &attachment, me.as_deref()) {
                Ok(signer) => signer,
                Err(error) => {
                    println!("  {project}: skipped - {error:#}");
                    continue;
                }
            };
            me.get_or_insert(master);
            match ferryman_channel::ferry::set_self_improve(&channel, &project, enabled, &identity)
            {
                Ok(changed_now) => {
                    if changed_now {
                        changed += 1;
                        println!("  {project}: self-improve {word}");
                    } else {
                        println!("  {project}: already {word}");
                    }
                    if enabled {
                        on.push((project, channel, identity));
                    }
                }
                Err(error) => println!("  {project}: skipped - {error:#}"),
            }
        }
        println!(
            "self-improve switched {word} in {changed} project(s), signed by {}",
            me.as_deref().unwrap_or("nobody")
        );
        enginepolicy::offer(&on);
        return Ok(());
    }
    let (project, channel, attachment) = improve_project(which)?;
    let Some(master) = ferryman_channel::ferry::master_of(&channel)? else {
        bail!(
            "{project} has no master, and only a project's master can switch self-improve.\n\
             \n\
             Claim every project that has none:  ferry root master"
        );
    };
    let identity = signing_identity_in(&attachment, &master)?;
    let word = if enabled { "on" } else { "off" };
    if ferryman_channel::ferry::set_self_improve(&channel, &project, enabled, &identity)? {
        println!(
            "self-improve is {word} for {project}, signed by {master}; every machine that \
             syncs the channel sees it"
        );
    } else {
        println!("self-improve was already {word} for {project}");
    }
    if enabled {
        enginepolicy::offer(&[(project, channel, identity)]);
    }
    Ok(())
}

fn improve_status(as_json: bool) -> Result<()> {
    let projects: Vec<(String, PathBuf)> = match ferryman_channel::ferry::find_root() {
        Some(root) => root
            .projects()
            .into_iter()
            .map(|entry| (entry.project_id, entry.channel))
            .collect(),
        None => {
            let route = ferryman_channel::route_for(
                &std::env::current_dir().context("read the current directory")?,
            )?;
            vec![(route.project_id, route.communications)]
        }
    };
    let rows: Vec<Value> = projects
        .iter()
        .map(|(project, channel)| {
            let setting = ferryman_channel::ferry::self_improve_setting(channel, project);
            let last = ferryman_ops::improve::last_run(channel);
            // Which engine on which machine did each step of the last run, signed.
            let route = ferryman_channel::route_for(channel).ok();
            let who: Vec<ferryman_channel::policy::Step> = match (&route, &last) {
                (Some(route), Some((week, _))) => {
                    ferryman_channel::policy::latest_steps(route, week)
                }
                _ => Vec::new(),
            };
            let spend = match (&route, &last) {
                (Some(route), Some((week, _))) => {
                    ferryman_ops::improve::spend_by_engine(route, week)
                }
                _ => Vec::new(),
            };
            json!({
                "project": project,
                "enabled": setting.as_ref().is_some_and(|s| s.enabled),
                "archived": ferryman_channel::ferry::is_archived(channel, project),
                "has_master": ferryman_channel::ferry::master_of(channel).ok().flatten().is_some(),
                "set_by": setting.as_ref().map(ferryman_channel::ferry::ImproveSetting::set_by),
                "set_at": setting.as_ref().map(|s| s.set_at),
                "last_run": last.map(|(week, steps)| json!({ "week": week, "steps": steps })),
                "engine_policy": enginepolicy::source(
                    ferryman_channel::policy::setting(channel, project).as_ref()
                ),
                // Effort, width and the size class first in line, per role.
                "roles": route.as_ref().map_or_else(Vec::new, |route| {
                    let (policy, _) = ferryman_channel::policy::effective(
                        &route.communications,
                        &route.project_id,
                    );
                    let fleet = ferryman_channel::policy::fleet(route, chrono::Utc::now());
                    ferryman_channel::policy::role_lines(&policy, &fleet)
                }),
                "who": who,
                "adversary": route.as_ref().map(ferryman_ops::adversary::summary),
                "spend": spend
                    .iter()
                    .map(|(engine, machine, usd)| json!({ "engine": engine, "machine": machine, "usd": usd }))
                    .collect::<Vec<_>>(),
            })
        })
        .collect();
    if as_json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
        return Ok(());
    }
    println!(
        "{:<24} {:<14} {:<30} LAST RUN",
        "PROJECT", "SELF-IMPROVE", "SET BY"
    );
    for row in &rows {
        let state = match (row["enabled"].as_bool(), row["has_master"].as_bool()) {
            _ if row["archived"].as_bool() == Some(true) => "archived",
            (Some(true), _) => "on",
            (_, Some(false)) => "off (no master)",
            _ => "off",
        };
        let set = match (row["set_by"].as_str(), row["set_at"].as_str()) {
            (Some(by), Some(at)) => {
                format!("{by}, {}", at.get(..16).unwrap_or(at).replace('T', " "))
            }
            _ => "-".to_string(),
        };
        let last = match row["last_run"].as_object() {
            Some(last) => format!(
                "{}: {}",
                last["week"].as_str().unwrap_or_default(),
                last["steps"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ),
            None => "never".to_string(),
        };
        println!(
            "{:<24} {state:<14} {set:<30} {last}",
            row["project"].as_str().unwrap_or_default()
        );
        if row["enabled"].as_bool() == Some(true) {
            println!(
                "{:<24} engines: {}",
                "",
                row["engine_policy"].as_str().unwrap_or_default()
            );
            for line in row["roles"].as_array().into_iter().flatten() {
                println!("{:<24}   {}", "", line.as_str().unwrap_or_default());
            }
        }
        for step in row["who"].as_array().into_iter().flatten() {
            if let Ok(step) = serde_json::from_value::<ferryman_channel::policy::Step>(step.clone())
            {
                println!("{:<24} {}", "", step.describe());
            }
        }
        if let Some(line) = adversary::status_line(&row["adversary"]) {
            println!("{:<24} {line}", "");
        }
        let spend: Vec<String> = row["spend"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|line| {
                format!(
                    "{} on {} ${:.2}",
                    line["engine"].as_str().unwrap_or_default(),
                    line["machine"].as_str().unwrap_or_default(),
                    line["usd"].as_f64().unwrap_or_default()
                )
            })
            .collect();
        if !spend.is_empty() {
            println!("{:<24} self-improve spend: {}", "", spend.join(", "));
        }
    }
    print_week_spend(&projects);
    Ok(())
}

/// What each engine spent this week on every kind of work, from the fleet's signed
/// inventories - each worker counted once, however many channels it publishes into.
fn print_week_spend(projects: &[(String, PathBuf)]) {
    let mut seen: BTreeMap<(String, String, String), f64> = BTreeMap::new();
    let now = chrono::Utc::now();
    for (_, channel) in projects {
        let Ok(route) = ferryman_channel::route_for(channel) else {
            continue;
        };
        for engine in ferryman_channel::policy::fleet(&route, now) {
            seen.entry((engine.name, engine.machine, engine.agent))
                .or_insert(engine.spend_usd);
        }
    }
    let spent: Vec<String> = seen
        .iter()
        .filter(|(_, usd)| **usd > 0.0)
        .map(|((engine, machine, _), usd)| format!("{engine} on {machine} ${usd:.2}"))
        .collect();
    println!(
        "\nThis week, every kind of work: {}",
        if spent.is_empty() {
            "nothing spent that any engine reported".to_string()
        } else {
            spent.join(", ")
        }
    );
}

/// Only the projects whose master has switched self-improve on, saying which were
/// passed over.
fn switched_on<T>(items: Vec<T>, route: impl Fn(&T) -> &ferryman_channel::ProjectRoute) -> Vec<T> {
    items
        .into_iter()
        .filter(|item| {
            let route = route(item);
            let on = ferryman_channel::ferry::self_improve_enabled(
                &route.communications,
                &route.project_id,
            );
            if ferryman_channel::ferry::is_archived(&route.communications, &route.project_id) {
                eprintln!(
                    "  {}: archived; the improve loop leaves it alone",
                    route.project_id
                );
            } else if !on {
                eprintln!(
                    "  {}: self-improve is off; its master can switch it on with \
                     'ferry improve on {}'",
                    route.project_id, route.project_id
                );
            }
            on
        })
        .collect()
}

/// One line of backfill counts, in a fixed order, zeros included, so two runs read alike.
fn describe_backfill(out: &ferryman_channel::scores::Backfill) -> String {
    const KEYS: [&str; 10] = [
        "written",
        "accepted",
        "quality",
        "incomplete",
        "wrong-task",
        "process",
        "kept-live",
        "unmatched",
        "eval-skipped",
        "not-judged",
    ];
    KEYS.iter()
        .map(|key| format!("{key} {}", out.count(key)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The channels a fleet-wide command reads.
fn target_routes(at: &Targets) -> Result<Vec<ferryman_channel::ProjectRoute>> {
    if let Some(comms) = &at.comms {
        let mut entries: Vec<PathBuf> = std::fs::read_dir(comms)
            .with_context(|| format!("read {}", comms.display()))?
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.join(".ferryman").is_dir())
            .collect();
        entries.sort();
        return Ok(entries
            .iter()
            .filter_map(|path| ferryman_channel::route_for(path).ok())
            .collect());
    }
    if let Some(workspace) = &at.workspace {
        return Ok(vec![ferryman_channel::route_for(workspace)?]);
    }
    if let Some(root) = ferryman_channel::ferry::find_root() {
        let routes: Vec<_> = root
            .projects()
            .iter()
            .filter_map(|entry| ferryman_channel::route_for(&entry.channel).ok())
            .collect();
        if !routes.is_empty() {
            return Ok(routes);
        }
    }
    let here = std::env::current_dir().context("read the current directory")?;
    Ok(vec![ferryman_channel::route_for(&here)?])
}

/// The channels `ferry engines` reads: what [`target_routes`] picks, plus the project the
/// current directory is inside when that project is not one of them.
///
/// A ferry root lists its own projects; a project attached from elsewhere is not among
/// them, so `ferry engines` run inside it used to say no worker had published anything
/// while its own channel held the files. Only adds, and only without `--workspace` or
/// `--comms`: those, and every other fleet-wide command (whose `--all` is a different
/// flag), keep [`target_routes`].
fn engines_routes(at: &Targets) -> Result<Vec<ferryman_channel::ProjectRoute>> {
    let routes = target_routes(at);
    if at.workspace.is_some() || at.comms.is_some() {
        return routes;
    }
    let here = std::env::current_dir()
        .ok()
        .and_then(|dir| ferryman_channel::route_for(&dir).ok());
    match routes {
        Ok(routes) => Ok(with_current_project(routes, here)),
        Err(error) => here.map(|route| vec![route]).ok_or(error),
    }
}

/// `routes` with the current directory's project appended unless it is already there.
fn with_current_project(
    mut routes: Vec<ferryman_channel::ProjectRoute>,
    here: Option<ferryman_channel::ProjectRoute>,
) -> Vec<ferryman_channel::ProjectRoute> {
    if let Some(route) = here
        && !routes
            .iter()
            .any(|known| same_place(&known.attachment, &route.attachment))
    {
        routes.push(route);
    }
    routes
}

/// Whether two paths are the same place: equal as written, or the same once resolved
/// (`..`, links, and on Windows `\` against `/`, upper against lower case and the `\\?\`
/// prefix a resolved path carries). A path that cannot be resolved is compared as written.
fn same_place(a: &std::path::Path, b: &std::path::Path) -> bool {
    if a == b {
        return true;
    }
    let key = |path: &std::path::Path| {
        let resolved = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        let text = resolved.to_string_lossy().into_owned();
        if cfg!(windows) {
            text.trim_start_matches(r"\\?\")
                .replace('\\', "/")
                .to_lowercase()
        } else {
            text
        }
    };
    key(a) == key(b)
}

/// The channels a fleet-wide command acts on, each with the agent config it acts under.
fn target_configs(
    at: &Targets,
) -> Result<
    Vec<(
        ferryman_channel::ProjectRoute,
        ferryman_ops::agent::AgentConfig,
    )>,
> {
    if let Some(comms) = &at.comms {
        let fleet = ferryman_ops::agent::fleet_under(comms)?;
        for (path, why) in &fleet.skipped {
            eprintln!("  not acting on {}: {why}", path.display());
        }
        return Ok(fleet.served);
    }
    let shared = ferryman_channel::ferry::find_root()
        .filter(|_| at.workspace.is_none())
        .and_then(|root| ferryman_ops::agent::AgentConfig::load(&root.shared_home()).ok());
    let mut out = Vec::new();
    for route in target_routes(at)? {
        match ferryman_ops::agent::AgentConfig::load(&route.attachment)
            .ok()
            .or_else(|| shared.clone())
        {
            Some(config) => out.push((route, config)),
            None => eprintln!("  {}: no agent.toml, skipped", route.project_id),
        }
    }
    Ok(out)
}

fn engines_command(at: &Targets, as_json: bool) -> Result<()> {
    use ferryman_channel::{SignatureCheck, receipts::EngineInventory};
    // One row per agent and machine, however many channels it publishes into: the
    // newest valid file wins.
    let mut rows: std::collections::BTreeMap<
        (String, String),
        (EngineInventory, SignatureCheck, Vec<String>),
    > = std::collections::BTreeMap::new();
    // What others' signed checks say about each worker's engine, summed across channels.
    let mut checked: std::collections::BTreeMap<
        (String, String),
        ferryman_channel::evidence::Tally,
    > = std::collections::BTreeMap::new();
    for route in engines_routes(at)? {
        let records = ferryman_channel::evidence::channel_verifications(&route);
        for (key, count) in ferryman_channel::evidence::tally(&records) {
            let sum = checked.entry(key).or_default();
            sum.verified += count.verified;
            sum.unverified += count.unverified;
            sum.refuted += count.refuted;
        }
        for (inventory, check) in ferryman_channel::receipts::list_engines(&route)? {
            let key = (
                inventory.agent.to_ascii_lowercase(),
                inventory.machine.to_ascii_lowercase(),
            );
            let entry = rows
                .entry(key)
                .or_insert_with(|| (inventory.clone(), check.clone(), Vec::new()));
            entry.2.push(route.project_id.clone());
            let better = (check == SignatureCheck::Valid && entry.1 != SignatureCheck::Valid)
                || (check == entry.1 && inventory.updated_at > entry.0.updated_at);
            if better {
                entry.0 = inventory;
                entry.1 = check;
            }
        }
    }
    if as_json {
        let out: Vec<Value> = rows
            .values()
            .map(|(inventory, check, channels)| {
                json!({
                    "agent": inventory.agent,
                    "machine": inventory.machine,
                    "updated_at": inventory.updated_at,
                    "ferry_version": inventory.ferry_version,
                    "signature": format!("{check:?}"),
                    "channels": channels,
                    "engines": inventory.engines.iter().map(|engine| {
                        let mut value = json!(engine);
                        // Each engine's best kinds of work, from its signed ledger.
                        let top: Vec<Value> = engine
                            .trust
                            .as_ref()
                            .map(|trust| {
                                ferryman_channel::router::top_kinds(&trust.kinds, chrono::Utc::now(), 5)
                            })
                            .unwrap_or_default()
                            .into_iter()
                            .map(|(kind, rate, decided)| json!({
                                "kind": kind,
                                "success_rate": (rate * 1000.0).round() / 1000.0,
                                "results": (decided * 10.0).round() / 10.0,
                            }))
                            .collect();
                        value["top_kinds"] = json!(top);
                        value
                    }).collect::<Vec<_>>(),
                    // Verdicts others recorded, signed, on this worker's results.
                    "checked_by_others": checked
                        .iter()
                        .filter(|((worker, _), _)| worker.eq_ignore_ascii_case(&inventory.agent))
                        .map(|((_, engine), count)| json!({ "engine": engine, "checked": count }))
                        .collect::<Vec<_>>(),
                })
            })
            .collect();
        println!("{}", serde_json::to_string_pretty(&out)?);
        return Ok(());
    }
    if rows.is_empty() {
        println!(
            "no worker has published its engines yet; a worker on this version publishes \
             them within ten minutes of starting"
        );
        print_checked_by_others(&checked);
        return Ok(());
    }
    let now = chrono::Utc::now();
    for (inventory, check, channels) in rows.values() {
        println!(
            "{} on {}  (updated {} ago, {:?}, {} channel(s))",
            inventory.agent,
            inventory.machine,
            ferryman_channel::receipts::short_age(now - inventory.updated_at),
            check,
            channels.len()
        );
        for engine in &inventory.engines {
            let state = match (engine.state.as_str(), engine.until) {
                ("exhausted", Some(until)) => {
                    format!("exhausted until {}", until.format("%a %H:%M UTC"))
                }
                _ => engine.state_label(),
            };
            // Demoted engines get chore and canary work only, whatever their tier says.
            let state = if engine.trust.as_ref().is_some_and(|trust| trust.demoted) {
                format!("{state}, DEMOTED")
            } else {
                state
            };
            // Said in the state column for an engine that answered; not repeated.
            let latency = match (engine.state.as_str(), engine.proof.as_deref()) {
                ("up", Some("answered")) => String::new(),
                _ => engine
                    .latency_ms
                    .map(|ms| format!("{:.1}s", ms as f64 / 1000.0))
                    .unwrap_or_default(),
            };
            // The size class its worker declared, else guessed from the model's name.
            let class = engine.class.clone().unwrap_or_else(|| {
                ferryman_channel::policy::guess_class(
                    engine.model.as_deref().unwrap_or(&engine.name),
                )
                .as_str()
                .to_string()
            });
            // What it can do: published by its worker, else guessed here from the line
            // (marked `?`) for a worker older than capability profiles.
            let (caps, guessed) = ferryman_channel::capability::Capabilities::for_report(engine);
            let modalities = format!(
                "{}{}",
                caps.modalities_label(),
                if guessed { "?" } else { "" }
            );
            println!(
                "  {:<12} {:<6} {:<6} {:<20} {:<12} {:<30} {:<36} {:>7} {}",
                engine.name,
                engine.tier,
                class,
                modalities,
                engine.paid,
                state,
                engine.model.as_deref().unwrap_or("-"),
                latency,
                engine.balance.as_deref().unwrap_or("")
            );
            if (engine.state != "up" || engine.proof.as_deref() != Some("answered"))
                && let Some(reason) = &engine.reason
            {
                println!("  {:<12} {reason}", "");
            }
            println!("  {:<12} can: {}", "", caps.describe());
            // Whether its claims have held up against the worker's own evidence.
            if let Some(trust) = &engine.trust {
                println!("  {:<12} {}", "", trust.describe());
                if let Some(line) = top_kinds_line(&trust.kinds, now) {
                    println!("  {:<12} {line}", "");
                }
            }
            if let Some(billing) = &engine.billing {
                if billing.spend_usd > 0.0 || billing.requests > 0 {
                    println!(
                        "  {:<12} this week: {} request(s), ${:.2}",
                        "", billing.requests, billing.spend_usd
                    );
                }
                if let Some(flag) = &billing.flag {
                    println!("  {:<12} FREE TIER FLAGGED: {flag}", "");
                }
            }
        }
    }
    print_checked_by_others(&checked);
    print_limits(at);
    print_policies(at)?;
    Ok(())
}

/// Each budget of this machine's workers' engines: how much is used, the pace line routine
/// work keeps to, and the share kept for urgent work (see `ferryman_ops::limits`).
fn print_limits(at: &Targets) {
    let now = chrono::Utc::now();
    let mut seen = std::collections::BTreeSet::new();
    let mut lines = Vec::new();
    for route in engines_routes(at).unwrap_or_default() {
        let Ok(config) = ferryman_ops::agent::AgentConfig::load(&route.attachment) else {
            continue;
        };
        if !seen.insert(config.agent.clone()) {
            continue;
        }
        let ledger = ferryman_ops::engines::Ledger::load(&config.agent);
        for line in ferryman_ops::limits::describe(&config.engines, &config.limits, &ledger, now) {
            lines.push(format!("  {} {line}", config.agent));
        }
    }
    if !lines.is_empty() {
        println!(
            "\nlimits on this machine (routine work keeps under the pace line; urgent work may use everything):"
        );
        for line in lines {
            println!("{line}");
        }
    }
}

/// An engine's best kinds of work with the share of its results that held up, e.g.
/// `best at: docs 92% (13), code_change 80% (5)`. None until it has any decided results.
fn top_kinds_line(
    kinds: &[ferryman_channel::router::Outcome],
    now: chrono::DateTime<chrono::Utc>,
) -> Option<String> {
    let top = ferryman_channel::router::top_kinds(kinds, now, 3);
    if top.is_empty() {
        return None;
    }
    Some(format!(
        "best at: {}",
        top.iter()
            .map(|(kind, rate, decided)| format!(
                "{kind} {:.0}% ({})",
                rate * 100.0,
                decided.round().max(1.0)
            ))
            .collect::<Vec<_>>()
            .join(", ")
    ))
}

/// The engine policy each project runs under, over the engines its fleet published.
/// Projects whose policy falls the same way share one block.
fn print_policies(at: &Targets) -> Result<()> {
    let now = chrono::Utc::now();
    let mut blocks: Vec<(Vec<String>, Vec<String>)> = Vec::new();
    for route in engines_routes(at)? {
        let (policy, setting) =
            ferryman_channel::policy::effective(&route.communications, &route.project_id);
        let fleet = ferryman_channel::policy::fleet(&route, now);
        let mut lines = vec![match &setting {
            Some(setting) if setting.policy.is_some() => {
                format!("signed by {}", setting.set_by())
            }
            _ => "auto: nobody has signed one".to_string(),
        }];
        lines.extend(policy.describe());
        lines.extend(ferryman_channel::policy::summary(&policy, &fleet));
        lines.extend(ferryman_channel::policy::role_lines(&policy, &fleet));
        lines.extend(ferryman_channel::policy::subscription_warnings(
            &policy, &fleet,
        ));
        match blocks.iter_mut().find(|(_, shown)| *shown == lines) {
            Some((projects, _)) => projects.push(route.project_id.clone()),
            None => blocks.push((vec![route.project_id.clone()], lines)),
        }
    }
    for (projects, lines) in blocks {
        println!("\nEngine policy for {}:", projects.join(", "));
        for line in lines {
            println!("  {line}");
        }
    }
    println!(
        "\nChange it: ferry engines policy recommend | team | accept | set --prefer <engine> \
         --never <engine> --where <machine> --effort role=level --width role=n [--all]"
    );
    Ok(())
}

/// The receiving side's view of each worker's engines: verdicts other agents recorded,
/// signed, on their results. It covers workers too old to publish trust of their own.
fn print_checked_by_others(
    checked: &std::collections::BTreeMap<(String, String), ferryman_channel::evidence::Tally>,
) {
    if checked.is_empty() {
        return;
    }
    println!("\nChecked by others (signed verification records):");
    for ((worker, engine), count) in checked {
        let flag = if count.refuted > 0 {
            "  <- refuted results do not count as done"
        } else {
            ""
        };
        println!(
            "  {worker:<28} {engine:<36} {} verified, {} unverified, {} refuted{flag}",
            count.verified, count.unverified, count.refuted
        );
    }
}

async fn improve_command(command: ImproveCommand) -> Result<()> {
    use ferryman_ops::improve;
    let report = ferryman_ops::Stdout;
    let now = chrono::Utc::now();
    match command {
        ImproveCommand::Gather { at } => {
            for route in switched_on(target_routes(&at)?, |route| route) {
                let path = improve::gather(&route, now)?;
                println!("{}: {}", route.project_id, path.display());
            }
        }
        ImproveCommand::Plan { at, max } => {
            for (route, config) in switched_on(target_configs(&at)?, |(route, _)| route) {
                match improve::plan(&route, &config, max, now, &report).await {
                    Ok(outcome) => println!("{}: {outcome:?}", route.project_id),
                    Err(error) => eprintln!("{}: {error:#}", route.project_id),
                }
            }
        }
        ImproveCommand::Review { at } => {
            for (route, config) in switched_on(target_configs(&at)?, |(route, _)| route) {
                match improve::review(&route, &config, now, &report).await {
                    Ok(count) => println!("{}: judged {count}", route.project_id),
                    Err(error) => eprintln!("{}: {error:#}", route.project_id),
                }
            }
        }
        ImproveCommand::Report { at } => {
            for route in switched_on(target_routes(&at)?, |route| route) {
                let path = improve::report(&route, now)?;
                println!("{}: {}", route.project_id, path.display());
                let week = ferryman_ops::engines::iso_week(now);
                for step in ferryman_channel::policy::latest_steps(&route, &week) {
                    println!("  {}", step.describe());
                }
                for (engine, machine, usd) in improve::spend_by_engine(&route, &week) {
                    println!("  spent: {engine} on {machine} ${usd:.2}");
                }
                if let Some(line) =
                    adversary::status_line(&json!(ferryman_ops::adversary::summary(&route)))
                {
                    println!("  {line}");
                }
            }
        }
        ImproveCommand::Run { at, max } => {
            let targets = target_configs(&at)?;
            let on = targets
                .iter()
                .filter(|(route, _)| {
                    ferryman_channel::ferry::self_improve_enabled(
                        &route.communications,
                        &route.project_id,
                    )
                })
                .count();
            // Projects in focus order, and the week's budget split by the fleet's focus.
            let focus = ferryman_channel::focus::current();
            let done = improve::run_focused(&targets, max, &focus, now, &report).await;
            if on == 0 {
                println!(
                    "no project here has self-improve switched on; see 'ferry improve status'"
                );
            } else if done.is_empty() {
                println!("nothing was due ({on} project(s) switched on)");
            }
            for line in done {
                println!("{line}");
            }
        }
        ImproveCommand::On { which } => improve_switch(&which, true)?,
        ImproveCommand::Off { which } => improve_switch(&which, false)?,
        ImproveCommand::Status { json } => improve_status(json)?,
        ImproveCommand::Pending { json } => improve_pending(json)?,
        ImproveCommand::Approve {
            id,
            project,
            workspace,
            signer,
        } => improve_decide(&id, project, workspace, true, None, signer.as_deref())?,
        ImproveCommand::SendBack {
            id,
            notes,
            project,
            workspace,
        } => improve_decide(&id, project, workspace, false, Some(&notes), None)?,
    }
    Ok(())
}

#[derive(Subcommand, Clone)]
enum Cost {
    /// The published per-engine price table, dollars per million tokens.
    Rates,
    /// Estimate a whole project's cost: describe the project in your own words,
    /// and the estimator models the work items and prices them against every
    /// engine. An estimate, not a bid.
    Plan {
        /// The project description/goals.
        #[arg(long)]
        prompt: Option<String>,
        /// Read the description from a file instead of --prompt.
        #[arg(long)]
        prompt_file: Option<PathBuf>,
        /// Override the estimated number of work items.
        #[arg(long)]
        tasks: Option<u64>,
        /// Load per-engine rates from this project's rates.toml.
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// This project's recorded per-engine usage and cost, from trajectories and
    /// review outcomes.
    Project {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}
#[derive(Subcommand, Clone)]
enum Memory {
    Add {
        #[arg(long)]
        project: String,
        #[arg(long)]
        category: String,
        #[arg(long)]
        content: String,
        #[arg(long, default_value = "operator")]
        source: String,
    },
    List {
        #[arg(long)]
        project: String,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Take the agent profiles written before profiles were bound to a project into this
    /// project, re-signing each for it.
    ///
    /// A profile from that time says nothing about which project it belongs to, so a
    /// project does not trust one until its operator adopts it. Only the project's master
    /// does this, on a machine that holds the agent's own key; a profile whose signature
    /// does not hold, or whose key is elsewhere, is left as it is and named.
    AdoptV1 {
        #[arg(long)]
        project: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
}
#[derive(Subcommand, Clone)]
enum Artifacts {
    List {
        #[arg(long)]
        project: String,
        #[arg(long)]
        job: String,
    },
    Download {
        #[arg(long)]
        project: String,
        artifact: String,
        #[arg(long)]
        output: PathBuf,
    },
}
#[derive(Subcommand, Clone)]
enum Consents {
    List {
        #[arg(long)]
        project: String,
    },
    Approve {
        #[arg(long)]
        project: String,
        consent: String,
        #[arg(long, default_value = "local-operator")]
        approver: String,
    },
    Reject {
        #[arg(long)]
        project: String,
        consent: String,
        #[arg(long, default_value = "local-operator")]
        approver: String,
    },
}
#[derive(Subcommand, Clone)]
enum Continuity {
    Pack {
        #[arg(long)]
        project: String,
    },
    Recover {
        #[arg(long)]
        project: String,
        pack_hash: String,
    },
    Drill {
        #[arg(long)]
        project: String,
    },
    /// Create the consent that authorizes one exact encrypted pack to private Git.
    GitConsent {
        #[arg(long)]
        project: String,
        pack_hash: String,
    },
    /// Deliver one consent-approved encrypted pack to the configured private Git branch.
    DeliverGit {
        #[arg(long)]
        project: String,
        pack_hash: String,
        #[arg(long)]
        consent: String,
    },
    Timeline {
        #[arg(long)]
        project: String,
        #[arg(long)]
        after: Option<i64>,
        #[arg(long)]
        category: Option<String>,
    },
    Simulate {
        #[arg(long)]
        project: String,
        #[arg(long, default_value = "{}")]
        policy: String,
        #[arg(long, default_value_t = 0)]
        artifact_bytes: u64,
        #[arg(long)]
        outbound: bool,
    },
}
/// How much stack the command thread gets.
///
/// 16 MiB, chosen to be far larger than anything measured rather than tuned to fit: the point
/// is to stop this being a number anyone has to think about again.
const COMMAND_STACK: usize = 16 * 1024 * 1024;

/// Run everything on a thread whose stack size we set, rather than the platform's default.
///
/// # Why this is not `#[tokio::main]`
///
/// It was, and a debug build died before running a line of its own code:
///
/// ```text
/// > ferry --version
/// thread 'main' has overflowed its stack
/// ```
///
/// [`run`] is one `async fn` holding a match over every subcommand, so its state machine is
/// the union of every arm's locals - hundreds of them, several holding whole config structs.
/// A future's storage lives in its caller's frame, and Windows gives the main thread 1 MB
/// where Linux gives 8. So it overflowed on Windows and was fine everywhere the work was
/// being done. `--version` crashing is the tell that the command never mattered: the frame is
/// allocated on entry, so every invocation died.
///
/// `Box::pin(run(cli))` was the obvious fix and it does not work, which is worth recording
/// because it looks like it should: the future is *constructed on the stack* and then moved to
/// the heap, so the stack still has to hold it once. Verified on a real Windows machine, which
/// is the only reason this is not still in the tree.
///
/// Release builds survived either way, because optimisation shrinks the state machine. That is
/// not a margin to ship on - the next subcommand spends it, and the failure mode is a binary
/// that dies instantly on one platform with nothing but that one line to explain itself.
///
/// So the stack stops being the platform's decision. `main` spawns one thread with a size we
/// chose, builds the runtime there, and joins it. The cost is one thread; what it buys is that
/// the CLI's command surface can keep growing without a platform-specific cliff waiting for
/// it.
fn main() -> std::process::ExitCode {
    // Started as `cargo` from an engine's PATH: the machine's build gate, nothing else.
    if let Some(tool) = ferryman_ops::buildgate::invoked_as() {
        return ferryman_ops::buildgate::run_gated(tool);
    }
    match run_ferry() {
        // A worker that stopped to take an update asked to be started again; by now its
        // locks and its lane are gone, so this process can become the new one (see `restart`).
        Ok(()) if restart::wanted() => restart::perform(),
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(error) => {
            // The message, and the reasons behind it, and nothing else. `anyhow`'s own
            // Debug printer appends a backtrace whenever RUST_BACKTRACE is set, which on
            // a fresh Linux box it often is - so a first-time user ran `ferry operator
            // create` and got a perfectly good sentence followed by eleven frames of
            // `tokio::runtime::context::runtime::enter_runtime`. That reads as a crash,
            // which makes a deliberate, correct refusal look like the tool falling over.
            eprintln!("Error: {error}");
            for cause in error.chain().skip(1) {
                eprintln!("  because: {cause}");
            }
            if std::env::var_os("FERRYMAN_BACKTRACE").is_some() {
                eprintln!("\n{}", error.backtrace());
            }
            std::process::ExitCode::FAILURE
        }
    }
}

fn run_ferry() -> Result<()> {
    // A replacement the old process started waits a moment for it to let go (see `restart`).
    restart::honour_delay();
    // A backtrace is for whoever is fixing ferry, not for whoever is using it.
    //
    // `anyhow` prints one whenever RUST_BACKTRACE is set, and on a fresh Linux box it
    // often is - so `ferry operator create` greeted a first-time user with a perfectly
    // good sentence followed by eleven lines of
    // `tokio::runtime::context::runtime::enter_runtime`. Everything after the first line
    // is noise to the person reading it, and worse than noise: it reads as a crash, so a
    // clear, deliberate refusal looks like the tool falling over.
    //
    // Anyone debugging can still ask, with FERRYMAN_BACKTRACE=1. Deliberately its own
    // variable rather than honouring RUST_BACKTRACE, because RUST_BACKTRACE is commonly
    // exported once and forgotten, and would put the noise back for everyone on that
    // machine forever.
    let worker = std::thread::Builder::new()
        .name("ferry".to_string())
        .stack_size(COMMAND_STACK)
        .spawn(|| {
            // OTLP export, when an endpoint is configured: spans from the agent loop go
            // to a collector so a fleet can be observed from one place. No-op otherwise.
            ferryman_ops::telemetry::init();
            // Parsed in here too: `Cli` is a large enum and clap's generated parser is not
            // small either, so keeping it inside the roomy stack costs nothing and removes
            // another thing that has to stay under 1 MB. `--version` and `--help` exit from
            // here, which is fine from any thread.
            let cli = Cli::parse();
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .context("start the async runtime")?
                .block_on(run(cli))
        })
        .context("start the command thread")?;
    // A panic in there has already printed its own message; propagate the failure without
    // wrapping it in a second, less informative one.
    match worker.join() {
        Ok(result) => result,
        Err(_) => bail!("ferry exited abnormally"),
    }
}

/// Everything the CLI does. Runs on the thread `main` sized for it.
async fn run(cli: Cli) -> Result<()> {
    match cli.command.clone() {
        Command::Init { path } => {
            std::fs::write(
                &path,
                "# Keep tokens in FERRYMAN_TOKEN, not this file\nendpoint = \"http://127.0.0.1:8787\"\nproject = \"demo\"\n",
            )?;
            println!("wrote {}", path.display());
        }
        Command::Enable {
            workspace,
            project,
            agent: agent_name,
            headless,
            engine,
            role,
            email,
            command,
            review,
            no_syncthing,
            share_with,
            master,
            sandbox,
            worktree,
            json: as_json,
            dashboard,
            dashboard_operator,
            joining,
            force_new_channel,
            no_enrol,
            channel,
            repo,
            handins,
            env,
            data,
        } => {
            // Before anything is written: a machine may not be configured to be a person.
            if let Some(name) = &agent_name {
                let start = workspace
                    .clone()
                    .unwrap_or(std::env::current_dir().context("read the current directory")?);
                refuse_person_as_machine(&start.join(".ferryman"), name)?;
            }
            let agent_name = if headless {
                let machine = ferryman_ops::identity::machine_name()?;
                let engine =
                    engine.unwrap_or_else(|| ferryman_ops::identity::engine_label(&command));
                let name = ferryman_ops::identity::headless_name(&machine, &engine);
                println!("unattended worker, joining as '{name}'");
                Some(name)
            } else {
                agent_name
            };
            let email = resolve_contact_email(email, as_json)?;
            // The operator seed is the one secret that has to survive, and its
            // recovery phrase must reach a human's terminal exactly once. It is
            // created here, before any project file is written, so the agent
            // identity `perform` is about to create derives from it (ADR 0016).
            // Under `--json` - or any run where nobody is at a terminal - it is
            // deliberately NOT created: there would be no one to write the phrase
            // down, and a seed whose phrase was never seen is worse than no seed.
            // Both ends must be a terminal, not just stdin. `ferry enable > setup.log`
            // from an interactive shell passes the stdin check, and would then write the
            // only copy of the phrase into a file the operator never opens while showing
            // them nothing at all. A seed whose phrase was never seen is worse than no
            // seed, and that is just as true when the phrase went to a pipe.
            let interactive =
                !as_json && std::io::stdin().is_terminal() && std::io::stdout().is_terminal();
            let (seed_report, phrase) = match ferryman_channel::licensing::machine_state_dir() {
                Some(dir) => ensure_operator_seed(&dir, interactive)?,
                None => (SeedReport::absent(), None),
            };
            let outcome = match enable::perform(enable::Request {
                workspace,
                project,
                agent: agent_name,
                role,
                email: email.clone(),
                command,
                review,
                no_syncthing,
                share_with,
                as_json,
                master,
                sandbox,
                worktree,
                joining,
                force_new_channel,
                no_enrol,
                channel,
                repo,
                handins,
                env,
                data,
            }) {
                Ok(outcome) => outcome,
                Err(err) => {
                    // The seed may have been created a moment ago. Its phrase is the
                    // only copy that will ever exist, so make sure it reaches the
                    // operator even though the rest of enable failed below.
                    if let Some(phrase) = &phrase {
                        println!();
                        println!(
                            "  Your operator identity was created, and its recovery phrase is"
                        );
                        println!("  the only copy. Write it down before fixing the problem below:");
                        println!();
                        println!("    {phrase}");
                        println!();
                    }
                    return Err(err);
                }
            };
            // The fleet folder, when there is one, learns where this project lives.
            if let Some(root) = ferryman_channel::ferry::find_root() {
                fleethome::publish_quiet(&root);
            }
            if let Some(line) = lane::publish_new_channel(&outcome.route, &outcome.agent)
                && !as_json
            {
                println!("  {line}");
            }
            // A project enrolled here gets Ferryman's own clone in `repos/<project>`, so the
            // layout holds from the first command and no agent has to remember to make it.
            if !no_enrol {
                fleetsetup::managed_clone_after_enable(&outcome.route.project_id, as_json);
            }
            // A human at a terminal types the operator password here, privately.
            // An agent never sees or supplies it: it is told to hand the human a
            // browser, where the operator identity is created out of the agent's
            // sight.
            let has_operator =
                ferryman_server::operators::OperatorStore::new(&outcome.route.attachment).any();
            let setup = resolve_dashboard_setup(
                dashboard,
                dashboard_operator,
                &email,
                as_json,
                has_operator,
            )?;
            let dashboard = match setup {
                Some(DashboardSetup::Create { name, password }) => {
                    let identity = ferryman_server::operators::create_operator_identity(
                        &outcome.route,
                        &name,
                        &password,
                    )?;
                    // The master is a person. When enable declared this machine's agent
                    // master implicitly (first machine, nobody else here), and a person
                    // has just been created on the same machine in the same breath, hand
                    // the role to the person - signed by the agent, so the chain reads
                    // "declared, then disclaimed", never "seized".
                    if let Ok(Some(declaration)) =
                        ferryman_channel::master::read_master(&outcome.route)
                        && declaration.master.eq_ignore_ascii_case(&outcome.agent)
                        && let Ok(Some(agent)) = ferryman_channel::AgentIdentity::load_existing(
                            &outcome.agent,
                            &outcome.route.attachment,
                        )
                    {
                        match ferryman_channel::master::transfer_master(
                            &outcome.route,
                            &agent,
                            identity.name(),
                        ) {
                            Ok(_) => {
                                if !as_json {
                                    println!(
                                        "  master: {} (the person, not the machine)",
                                        identity.name()
                                    );
                                }
                            }
                            Err(err) => {
                                if !as_json {
                                    println!("  master stays {}: {err}", declaration.master);
                                }
                            }
                        }
                    }
                    Some(DashboardOutcome::Created {
                        operator: identity.name().to_string(),
                        public_key: identity.public_key_hex(),
                    })
                }
                Some(DashboardSetup::DeferToBrowser) => Some(DashboardOutcome::Deferred),
                None => None,
            };
            let app_manifest = starter_app_manifest(&outcome.workspace, &outcome.project);
            if as_json {
                report_enable_json(&outcome, dashboard.as_ref(), &seed_report, &app_manifest)?;
            } else {
                report_enable_human(
                    &outcome,
                    dashboard.as_ref(),
                    &seed_report,
                    phrase.as_deref(),
                );
                if let Some(state) = app_manifest["state"].as_str().filter(|s| *s == "written") {
                    println!(
                        "  app: wrote {} (set its url; {})",
                        app_manifest["path"].as_str().unwrap_or_default(),
                        state
                    );
                }
            }
        }
        Command::Doctor {
            workspace,
            json,
            fix,
            layout,
        } => {
            if layout {
                if !fleetsetup::layout_command(fix, json)? {
                    bail!("layout checks failed");
                }
                return Ok(());
            }
            let start = match workspace {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            if fix
                && ferryman_channel::syncthing_managed_configured()
                && !ferryman_ops::syncthing::managed_running()
            {
                match ferryman_ops::syncthing::start() {
                    Ok(health) => {
                        if !json {
                            println!(
                                "  fixed syncthing: started the managed instance at {}",
                                health.api_base
                            );
                        }
                    }
                    Err(err) => {
                        if !json {
                            println!("  could not start syncthing: {err}");
                        }
                    }
                }
            }
            if fix
                && let Ok(route) = ferryman_channel::load_route(&start.join(".ferryman"))
                && let ferryman_ops::syncthing::ChannelSync::Split { syncs } =
                    ferryman_ops::syncthing::channel_sync(&route)
            {
                match ferryman_ops::syncthing::repoint_channel(
                    &route.attachment,
                    &route.communications,
                    &syncs,
                ) {
                    Ok(done) if !json => println!(
                        "  fixed channel: now reads {}, the folder Syncthing syncs \
                         (copied {} file(s) that had not left this machine)",
                        done.to.display(),
                        done.copied
                    ),
                    Ok(_) => {}
                    Err(err) if !json => println!("  could not repair the channel: {err:#}"),
                    Err(_) => {}
                }
            }
            if fix && let Ok(route) = ferryman_channel::route_for(&start) {
                match ferryman_channel::handin::ensure_work_ready(&route) {
                    Ok(ready) if !json => println!(
                        "  work folder {}{}: {}",
                        ready.path.display(),
                        if ready.created { " (created)" } else { "" },
                        ready.sync
                    ),
                    Ok(_) => {}
                    Err(err) if !json => println!("  could not prepare the work folder: {err:#}"),
                    Err(_) => {}
                }
            }
            let report = ferryman_ops::doctor::examine(&start);
            let lane_findings = lanes::doctor_findings(&start);
            let (workers_ok, workers) = fleetsetup::workers_line();
            if json {
                let mut value = serde_json::to_value(&report)?;
                value["workers"] = json!({ "ok": workers_ok, "detail": workers });
                value["lanes"] = serde_json::to_value(&lane_findings)?;
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "  {:<4} {:<17} {}",
                    if workers_ok { "ok" } else { "note" },
                    "workers",
                    workers
                );
                for finding in &lane_findings {
                    println!("  {:<4} {:<17} {}", finding.level, "lanes", finding.what);
                }
                for check in &report.checks {
                    // Informational checks are marked as such rather than as
                    // failures: a machine without Syncthing still works locally.
                    let mark = match (check.ok, check.required) {
                        (true, _) => "ok",
                        (false, true) => "FIX",
                        (false, false) => "note",
                    };
                    println!("  {mark:<4} {:<17} {}", check.name, check.detail);
                }
                if report.ready {
                    println!("\nready: this machine can claim and run tasks");
                    println!("  next: ferry agent run        # does work");
                    println!("        ferry agent review     # judges results");
                } else {
                    println!(
                        "\nnot ready: fix the checks marked FIX above, then run \
                         'ferry doctor' again"
                    );
                }
            }
            if !report.ready {
                bail!("readiness checks failed");
            }
        }
        Command::Work { command } => work_command(command)?,
        Command::Team { command } => team_command(command).await?,
        Command::Access { command } => access_command(command)?,
        Command::Seat { command } => seat_command(command)?,
        Command::Contract { command } => contract_command(command)?,
        Command::Adversary { command } => adversary::command(command).await?,
        Command::Route { command } => route::command(command).await?,
        Command::Watchdog {
            once,
            every,
            comms,
            decide,
            explain,
            ollama,
            dry_run,
            show,
        } => {
            use ferryman_ops::watchdog;
            if show {
                let all = watchdog::reports();
                if all.is_empty() {
                    println!("no watchdog reports yet");
                }
                for r in all {
                    println!(
                        "{}  {}  {}  {} (by {})",
                        r.machine,
                        r.at.format("%Y-%m-%d %H:%M UTC"),
                        if r.healthy { "healthy" } else { "PROBLEM" },
                        r.decision.action.key(),
                        r.decision.by
                    );
                    for d in &r.done {
                        println!("    did: {d}");
                    }
                    if let Some(e) = &r.explanation {
                        println!("    {e}");
                    }
                }
                return Ok(());
            }
            let comms = match comms {
                Some(dir) => dir,
                None => ferryman_channel::ferry::find_root()
                    .map(|root| root.shared_home())
                    .context("no ferry root found here; pass --comms <folder of channels>")?,
            };
            let decide = (decide != "none").then_some(decide);
            let mut last: Option<String> = watchdog::reports()
                .into_iter()
                .find(|r| {
                    Some(r.machine.as_str())
                        == ferryman_ops::identity::machine_name().ok().as_deref()
                })
                .map(|r| r.facts);
            loop {
                let facts = watchdog::gather(&comms).await;
                let decision = watchdog::decide(&facts, &ollama, decide.as_deref()).await;
                let done = if dry_run {
                    Vec::new()
                } else {
                    watchdog::act(&facts, decision.action)
                };
                let text = facts.as_text();
                let changed = last.as_deref() != Some(text.as_str());
                let explanation = match &explain {
                    Some(model) if !facts.healthy() && changed => {
                        watchdog::explain(&facts, &decision, &done, &ollama, model).await
                    }
                    _ => None,
                };
                let report = watchdog::Report {
                    at: chrono::Utc::now(),
                    machine: facts.machine.clone(),
                    healthy: facts.healthy(),
                    facts: text.clone(),
                    decision,
                    done,
                    explanation,
                };
                if let Err(error) = watchdog::publish(&report) {
                    eprintln!("could not publish the report: {error:#}");
                }
                print!("{}", report.facts);
                println!(
                    "=> {} (by {}{}){}",
                    report.decision.action.key(),
                    report.decision.by,
                    report
                        .decision
                        .confidence
                        .map_or(String::new(), |c| format!(", {c:.2}")),
                    if dry_run { " [dry run]" } else { "" }
                );
                if let Some(why) = &report.decision.overruled {
                    println!("   {why}");
                }
                for d in &report.done {
                    println!("   did: {d}");
                }
                if let Some(e) = &report.explanation {
                    println!("   {e}");
                }
                last = Some(text);
                if once {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_secs(every.max(30))).await;
            }
        }
        Command::Rescue { action } => {
            let machine = ferryman_ops::identity::machine_name()?;
            match action {
                RescueAction::Key => {
                    let key = ferryman_ops::rescue::ensure_key(&machine)?;
                    println!("rescue key ready: {}", key.display());
                    println!(
                        "its public half is shared with your other machines through Syncthing. \
                         They will let {machine} ask to join, and a person there still has to \
                         say yes."
                    );
                }
                RescueAction::Open { minutes } => ferryman_ops::rescue::open(&machine, minutes)?,
                RescueAction::Join { target } => {
                    ferryman_ops::rescue::join(&target, &machine)?;
                }
                RescueAction::Hive { command } => hive::run(command).await?,
                RescueAction::Status => {
                    let dir = ferryman_ops::rescue::rescue_dir()?;
                    let keys = ferryman_ops::rescue::cache_keys(&machine)?;
                    println!(
                        "may ask to join {machine} (saved on this machine, works with sync \
                         down): {}",
                        if keys.is_empty() {
                            "nobody yet. Run `ferry rescue key` on the machine you connect \
                             from, while sync works"
                                .to_string()
                        } else {
                            keys.iter()
                                .map(|(n, _)| n.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        }
                    );
                    let now = chrono::Utc::now();
                    let mut open = 0;
                    if let Ok(entries) = std::fs::read_dir(dir.join("sessions")) {
                        for entry in entries.flatten() {
                            let Ok(bytes) = std::fs::read(entry.path()) else {
                                continue;
                            };
                            let Ok(s) =
                                serde_json::from_slice::<ferryman_ops::rescue::Session>(&bytes)
                            else {
                                continue;
                            };
                            if !s.expired(now) {
                                open += 1;
                                println!(
                                    "open: {} until {} UTC  (join: ferry rescue join {})",
                                    s.machine,
                                    s.expires_at.format("%H:%M"),
                                    s.machine
                                );
                            }
                        }
                    }
                    if open == 0 {
                        println!("no rescue session is open");
                    }
                }
            }
        }
        Command::Syncthing { action } => match action {
            ManagedSyncthingAction::Start => {
                let health = ferryman_ops::syncthing::start()?;
                println!(
                    "syncthing running at {} ({} device(s) paired, {} connected)",
                    health.api_base,
                    health.peers.len(),
                    health.peers.iter().filter(|p| p.connected).count()
                );
            }
            ManagedSyncthingAction::Run => {
                let status = ferryman_ops::syncthing::run_foreground()?;
                if !status.success() {
                    bail!("syncthing exited with {status}");
                }
            }
            ManagedSyncthingAction::Stop => {
                ferryman_ops::syncthing::stop()?;
                println!("asked the managed syncthing to shut down");
            }
            ManagedSyncthingAction::Status { json } => match ferryman_channel::syncthing_health() {
                Ok(health) => {
                    if json {
                        println!("{}", serde_json::to_string_pretty(&health)?);
                    } else {
                        println!(
                            "config   {}{}",
                            health
                                .config_path
                                .as_ref()
                                .map(|p| p.display().to_string())
                                .unwrap_or_else(|| "(env)".into()),
                            if health.managed { "  (managed)" } else { "" }
                        );
                        println!("api      {}", health.api_base);
                        println!("this     {}", health.my_id.as_deref().unwrap_or("?"));
                        if health.peers.is_empty() {
                            println!("devices  none paired");
                        }
                        for peer in &health.peers {
                            println!(
                                "device   {}  {:<20} {}",
                                peer.device_id,
                                peer.name,
                                if peer.connected {
                                    "connected"
                                } else {
                                    "not connected"
                                }
                            );
                        }
                    }
                }
                Err(err) => {
                    if json {
                        println!(
                            "{}",
                            serde_json::json!({ "ok": false, "error": err.to_string() })
                        );
                    } else {
                        println!("syncthing  {err}");
                    }
                    std::process::exit(1);
                }
            },
        },
        Command::Pause { reason } => {
            let Some(path) = ferryman_ops::governor::pause_marker() else {
                bail!("this machine has no per-user directory, so a pause cannot be recorded")
            };
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let note = reason.unwrap_or_else(|| "paused by hand".to_string());
            std::fs::write(&path, &note).with_context(|| format!("write {}", path.display()))?;
            println!("paused: {note}");
            println!("  no new work will be claimed on this machine until 'ferry resume'");
            println!("  anything already running is unaffected");
        }
        Command::Resume => {
            let Some(path) = ferryman_ops::governor::pause_marker() else {
                bail!("this machine has no per-user directory, so there is no pause to lift")
            };
            match std::fs::remove_file(&path) {
                Ok(()) => println!("resumed; this machine will take work again"),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    println!("not paused; nothing to do");
                }
                Err(error) => return Err(error).context(format!("remove {}", path.display())),
            }
        }
        Command::Log { lines } => {
            let entries = ferryman_ops::runlog::tail(lines);
            if entries.is_empty() {
                println!("this machine's worker has not recorded anything yet");
                match ferryman_ops::runlog::path() {
                    Some(path) => println!("  it would be written to {}", path.display()),
                    None => println!("  and there is no per-user directory to write it to"),
                }
            } else {
                for entry in entries {
                    println!("{entry}");
                }
            }
        }
        Command::Soak {
            workspace,
            json,
            out,
            send,
            dry_run,
        } => {
            let start = match workspace {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            let route = ferryman_channel::route_for(&start)?;
            // The config is optional on purpose: a report must be obtainable from a machine
            // whose `agent.toml` is missing or broken, which is exactly when someone most
            // needs to file an issue.
            let config = ferryman_ops::agent::AgentConfig::load(&route.attachment).ok();
            let report = ferryman_ops::soak::report(&route, config.as_ref(), VERSION);
            let text = if json {
                serde_json::to_string_pretty(&report)?
            } else {
                ferryman_ops::soak::render(&report)
            };
            // Printed first, always. This is the consent step: the operator reads the whole
            // report before deciding to send it, so they never have to trust a claim about
            // what it contains.
            println!("{text}");
            if let Some(path) = out {
                std::fs::write(&path, &text)
                    .with_context(|| format!("write {}", path.display()))?;
                println!("written to {}", path.display());
            }
            // Sending is a separate, explicit act. `--dry-run` prints the same `report`
            // binding that `--send` transmits, so the two cannot drift - the property that
            // makes `ferry license checkin --dry-run` worth believing, applied here.
            if dry_run {
                println!("-- dry run: nothing was sent --");
                match soak_endpoint() {
                    Some(url) => println!("would POST the JSON form of the above to {url}"),
                    None => println!(
                        "no soak URL is set (FERRYMAN_SOAK_URL), so --send would do nothing"
                    ),
                }
            } else if send {
                match soak_endpoint() {
                    None => println!(
                        "no soak URL is set (FERRYMAN_SOAK_URL); nothing sent. \
                         Paste the report into an issue instead."
                    ),
                    Some(url) => {
                        let client = reqwest::Client::builder()
                            .timeout(std::time::Duration::from_secs(10))
                            .build()
                            .context("build the HTTP client")?;
                        // A failure is reported and ignored, never fatal: a soak report is a
                        // favour to the maintainers and must not become a reason someone's
                        // fleet stops.
                        match client.post(&url).json(&report).send().await {
                            Ok(response) if response.status().is_success() => {
                                println!("sent to {url} — thank you");
                            }
                            Ok(response) => {
                                eprintln!("refused by {url}: {}", response.status());
                            }
                            Err(error) => {
                                eprintln!("could not be delivered (ignored): {error}");
                            }
                        }
                    }
                }
            } else if !json {
                println!(
                    "Nothing was sent. To help with soak testing, open an issue at\n  \
                     {}\n\
                     and paste the report above, or email it to {}.\n\
                     \n\
                     If you would rather it went straight to the maintainers, set\n  \
                     FERRYMAN_SOAK_URL=<url>\n\
                     and run 'ferry soak --send'. There is no setting that sends on its own.",
                    ferryman_channel::product::ISSUES_URL,
                    ferryman_channel::product::SUPPORT_CONTACT
                );
            }
        }
        Command::Operator { command } => operator_command(command)?,
        Command::Identity { command } => identity_command(command)?,
        Command::Agent { command } => {
            // A worker is the thing most likely to be left running for weeks, and so the
            // thing most likely to drift. Best-effort, rate-limited, and it only touches
            // the binary on disk - this process carries on with the code it has.
            update::keep_current().await;
            agent_command(command).await?
        }
        Command::Bench {
            workspace,
            timeout_secs,
        } => {
            let start = match workspace {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            let route = ferryman_channel::route_for(&start)?;
            let bench = ferryman_ops::eval::load_bench(&route.attachment)?;
            if bench.engines.is_empty() || bench.tasks.is_empty() {
                bail!("bench.json needs at least one engine and one task");
            }
            // The benchmark is single-shot; the timeout flag is accepted so a caller
            // can tune it, and run_bench uses its own per-run bound.
            let _ = timeout_secs;
            let results = ferryman_ops::eval::run_bench(&route, &bench, &route.workspace).await?;
            let mut by_engine: std::collections::BTreeMap<&str, (usize, usize)> =
                std::collections::BTreeMap::new();
            for result in &results {
                let entry = by_engine.entry(&result.engine).or_insert((0, 0));
                entry.0 += 1;
                if result.accepted {
                    entry.1 += 1;
                }
                println!(
                    "  {:<12} {:<12} {}  {}",
                    result.engine,
                    result.task,
                    if result.accepted { "PASS" } else { "FAIL" },
                    result.note
                );
            }
            println!();
            for (engine, (total, passed)) in &by_engine {
                let rate = if *total == 0 {
                    0.0
                } else {
                    *passed as f64 / *total as f64
                };
                println!("  {engine:<12} {passed}/{total} ({:.0}%)", rate * 100.0);
            }
        }
        Command::Cost { command } => cost_command(command)?,
        Command::Engines {
            command: Some(EnginesCommand::Policy { command }),
            ..
        } => enginepolicy::command(command).await?,
        Command::Engines { at, json, .. } => engines_command(&at, json)?,
        Command::Improve { command } => improve_command(command).await?,
        Command::Focus { command } => focus::command(command)?,
        Command::Review { command } => review::command(command).await?,
        Command::Lane { command } => lane::command(command).await?,
        Command::Lanes { command } => lanes::command(command)?,
        Command::Counter { command } => lanes::counter_command(command)?,
        Command::Choices { command } => choices::command(command)?,
        Command::Suggest { project, command } => suggest::suggest(project, command).await?,
        Command::Suggestions { project, command } => {
            suggest::suggestions(project, command).await?;
        }
        Command::License { command } => license_command(command).await?,
        Command::Notify { command } => notify::command(command)?,
        Command::Directives {
            command: DirectivesCommand::Since { version, json },
        } => directives_since(version, json)?,
        Command::Health { what } => {
            let root = ferryman_channel::ferry::find_root().context("no ferry root here")?;
            let config = ferryman_ops::health::Config::load(&root.path)?;
            let run = &ferryman_ops::health::shell;
            let mut bad = false;
            if what.is_some() {
                for line in ferryman_ops::health::heal_mounts(&config, run) {
                    println!("{line}");
                    bad |= line.ends_with("still down");
                }
            } else {
                for (name, problem) in
                    ferryman_ops::health::check(&config, run, std::time::SystemTime::now())
                {
                    println!("{name}: {}", problem.as_deref().unwrap_or("ok"));
                    bad |= problem.is_some();
                }
            }
            if bad {
                std::process::exit(1);
            }
        }
        Command::Intake { command } => intake::command(command)?,
        Command::Gpu { command } => {
            let code = gpu::command(command)?;
            if code != 0 {
                std::process::exit(code);
            }
        }
        Command::Telegram {
            agent,
            comms,
            default_project,
        } => tgv2::run(agent, comms, default_project).await?,
        Command::Jobs { command } => jobs(&cli, command).await?,
        Command::Projects { command } => match command {
            Projects::Create { id, name, token } => {
                call(
                    &cli,
                    "POST",
                    "/v1/projects".to_string(),
                    Some(json!({"id":id,"name":name,"token":token})),
                )
                .await?
            }
            Projects::List => call(&cli, "GET", "/v1/projects".to_string(), None).await?,
            Projects::Delete { id } => {
                call(&cli, "DELETE", format!("/v1/projects/{id}"), None).await?
            }
        },
        // `channel` is sync, and the Telegram bridge is a long-poll loop that needs the
        // runtime this function already has. Splitting it here keeps every other channel
        // command free of async it does not use.
        Command::Register { command } => match command {
            Register::Take {
                kind,
                reference,
                title,
                workspace,
            } => {
                let route = register_route(workspace)?;
                let kind = ferryman_channel::register::Kind::parse(&kind).ok_or_else(|| {
                    anyhow::anyhow!(
                        "{kind} is not a register kind (request, order, ... or FR, FO, ...)"
                    )
                })?;
                match ferryman_channel::register::take_or_ask(&route, kind, &reference, &title)? {
                    Some(record) => println!("{}  {}", record.token(), record.title),
                    None => println!(
                        "number pending  {title} (asked the allocator; it gets its number when the allocator serves it)"
                    ),
                }
            }
            Register::Show { token, workspace } => {
                let route = register_route(workspace)?;
                let records = ferryman_channel::register::read(&route)?;
                let record = ferryman_channel::register::lookup_in(&records, &token)?;
                println!("{} - {}", record.token(), record.title);
                println!(
                    "  issued {} by {}",
                    record.issued_at.format("%Y-%m-%d %H:%M UTC"),
                    record.issued_by
                );
                let signed = ferryman_channel::register::verified(&record, &route.agents);
                println!("  signature {}", if signed { "ok" } else { "UNVERIFIED" });
                if record.kind == ferryman_channel::register::Kind::Order
                    && let Ok(task) = ferryman_channel::read_task(&route, &record.reference)
                {
                    println!(
                        "  {:?}, holder {}",
                        task.state(),
                        task.holder().unwrap_or("-")
                    );
                }
                println!("history, oldest first:");
                for event in ferryman_channel::register::history(&route, &record) {
                    println!(
                        "  {}  {}  [{}]",
                        event.at.format("%Y-%m-%d %H:%M"),
                        event.text,
                        event.signature
                    );
                }
            }
            Register::Rebuild { workspace } => {
                let route = register_route(workspace)?;
                let found = ferryman_channel::register::rebuild(&route)?;
                let records = ferryman_channel::register::read(&route)?;
                for kind in ferryman_channel::register::Kind::ALL {
                    let count = records.iter().filter(|r| r.kind == kind).count();
                    println!("  {}  {count}", kind.prefix());
                }
                for token in &found.unverified {
                    println!("  {token} numbered, UNVERIFIED");
                }
                for line in &found.unplaced {
                    println!("  not placed: {line}");
                }
                if found.pending > 0 {
                    println!(
                        "  {} item(s) number pending: asked the allocator, whose key is not on this machine",
                        found.pending
                    );
                }
            }
        },
        Command::Channel { command } => match command {
            Channel::Telegram {
                workspace,
                agent,
                default_to,
                map,
            } => telegram::bridge(workspace, agent, default_to, map).await?,
            rest => channel(rest)?,
        },
        Command::Relay {
            command:
                RelayCommand::Serve {
                    dir,
                    listen,
                    master,
                    master_key,
                },
        } => {
            let state = ferryman_server::relay::RelayState::open(&dir, &master, &master_key)?;
            ferryman_server::relay::serve(state, listen).await?;
        }
        Command::Custody { command } => custody(command)?,
        Command::Relay {
            command: RelayCommand::Sync { url, every },
        } => loop {
            // Gathered again each run: a project added or a phone re-admitted shows up
            // without a restart.
            let run = async {
                let root =
                    ferryman_channel::ferry::find_root().context("no ferry root here or above")?;
                let home = ferryman_server::relay_sync::home(&root)?;
                let report = ferryman_server::relay_sync::sync_once(&home, &url).await?;
                let app = ferryman_server::relay_sync::push_app(
                    &home,
                    &url,
                    &root.fleet_dir().join("phone"),
                    &root.fleet_local().join("relay-app-sent.json"),
                )
                .await;
                match app {
                    Ok(true) => println!("relay sync: put the newest phone build on the relay"),
                    Ok(false) => {}
                    // The answers above are filed; a failed upload is tried again next run.
                    Err(error) => eprintln!("relay sync: phone build not uploaded: {error:#}"),
                }
                Ok::<_, anyhow::Error>(report)
            };
            // While a chat message waits for the concierge's answer, run again in 5 s so
            // the reply reaches the phone in seconds (Concierge app 1/3).
            let mut chat_waiting = false;
            match run.await {
                Ok(report) => {
                    chat_waiting = report.chat_waiting;
                    // Quiet in the fast loop: only runs that did something are logged.
                    if !chat_waiting
                        || report.filed + report.chats > 0
                        || !report.refused.is_empty()
                    {
                        println!(
                            "relay sync: {} asks sent, {} answers filed, {} already answered, {} chat messages{}",
                            report.asks,
                            report.filed,
                            report.already,
                            report.chats,
                            if report.refused.is_empty() {
                                String::new()
                            } else {
                                format!("; refused: {}", report.refused.join("; "))
                            }
                        );
                    }
                }
                Err(error) if every.is_some() => eprintln!("relay sync: {error:#}"),
                Err(error) => return Err(error),
            }
            match every {
                Some(_) if chat_waiting => {
                    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
                }
                Some(seconds) => {
                    tokio::time::sleep(std::time::Duration::from_secs(seconds.max(10))).await;
                }
                None => break,
            }
        },
        Command::Dashboard {
            workspace,
            port,
            timeout,
            read_only,
            comms,
            allow_host,
            no_open,
        } => {
            update::keep_current().await;
            if !allow_host.is_empty() {
                ferryman_server::dashboard::allow_hosts(allow_host.clone());
            }
            if let Some(root) = comms.clone() {
                ferryman_server::dashboard::discover_projects_in(root);
            }
            let start = match workspace {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            let route = std::sync::Arc::new(ferryman_channel::route_for(&start)?);
            // Operators sign in over the web with a password-sealed identity; the
            // signing key is only unlocked in memory for the lifetime of a session.
            let operators = ferryman_server::operators::OperatorStore::new(&route.attachment);
            let state = ferryman_server::dashboard::DashboardState::new(
                route,
                operators,
                read_only,
                std::time::Duration::from_secs(timeout.saturating_mul(60)),
            );
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], port));
            println!(
                "dashboard → http://{addr}  (project {})",
                state.route.project_id
            );
            if read_only {
                println!("read-only; ctrl-c to stop");
            } else {
                println!("sign in (or create an operator identity) in the browser; ctrl-c to stop");
            }
            // Open it, rather than printing an address and hoping.
            //
            // The product is the page; the terminal is the one command a person should
            // have to type. Printing "http://127.0.0.1:8788" and leaving them to copy it
            // is a small tax on someone comfortable with terminals and a wall for
            // everyone else - and "no command line bullshit" is the stated bar.
            //
            // Best-effort and silent on failure: a headless box has no browser and must
            // not have the dashboard fail to start because nothing could be opened.
            // `--no-open` for anyone who does not want a window appearing.
            if !no_open && !read_only {
                let url = format!("http://{addr}");
                let opened = if cfg!(windows) {
                    ferryman_channel::proc::command("cmd")
                        .args(["/C", "start", "", &url])
                        .spawn()
                } else if cfg!(target_os = "macos") {
                    ferryman_channel::proc::command("open").arg(&url).spawn()
                } else {
                    ferryman_channel::proc::command("xdg-open")
                        .arg(&url)
                        .spawn()
                };
                if opened.is_err() {
                    println!("  (could not open a browser here - visit the address above)");
                }
            }
            ferryman_server::dashboard::serve(state, addr).await?;
        }
        Command::Loadmem {
            workspace,
            project,
            agent,
            list_agents,
            record,
        } => loadmem(workspace, project, agent, list_agents, record)?,
        Command::Update { check } => update_command(check).await?,
        Command::Root { command } => root_command(command)?,
        Command::Path { command } => projectpath::command(command)?,
        Command::Find { text, limit } => find_command(&text, limit)?,
        Command::Machine { command } => machine_command(command)?,
        Command::Repos { command } => fleetsetup::repos_command(command)?,
        Command::Fleet { command } => fleetsetup::fleet_command(command)?,
        Command::Where(args) => fleethome::where_command(&args)?,
        Command::Order { command } => fleetsetup::order_command(command)?,
        Command::Release { command } => release_command(command)?,
        Command::Marvin { command } => marvin_command(command)?,
        Command::Mcp { command } => match command {
            McpCommand::Serve {
                workspace,
                agent,
                project,
                tools,
                read_only,
                all_projects,
                http,
                public_url,
                state_dir,
            } => mcp::serve(&mcp::Options {
                workspace,
                agent,
                project,
                tools,
                read_only,
                all_projects,
                http: http.map(|addr| mcp_http::HttpOptions {
                    addr,
                    public_url,
                    state_dir,
                }),
            })?,
            McpCommand::Status => fleetsetup::mcp_status()?,
            McpCommand::Setup {
                client,
                print,
                config,
            } => mcp_setup::run(&client, print, config)?,
            McpCommand::Pair { state_dir } => {
                let dir = match state_dir {
                    Some(dir) => dir,
                    None => mcp_http::default_state_dir()?,
                };
                let code = mcp_oauth::mint_pairing_code(&dir, mcp_oauth::unix_now())?;
                println!("pairing code: {code}");
                println!(
                    "valid for 10 minutes, works once. Enter it on the sign-in page the app opens."
                );
            }
            McpCommand::List { server } => mcp_client::list(&server)?,
            McpCommand::Call {
                server,
                tool,
                arguments,
            } => mcp_client::call(&server, &tool, arguments)?,
            McpCommand::Add {
                workspace,
                name,
                server,
            } => {
                let route = mcp::route_for(workspace)?;
                mcp::add_server(&route, &name, &server)?;
                println!("configured MCP server '{name}'; agents see its tools as {name}_<tool>");
            }
            McpCommand::Remove { workspace, name } => {
                let route = mcp::route_for(workspace)?;
                mcp::remove_server(&route, &name)?;
                println!("removed MCP server '{name}'");
            }
            McpCommand::Servers { workspace } => {
                let route = mcp::route_for(workspace)?;
                let servers = mcp::load_servers(&route)?;
                if servers.is_empty() {
                    println!(
                        "no external MCP servers configured — run `ferry mcp add <name> --server '<command>'`"
                    );
                } else {
                    for (name, spec) in servers {
                        println!("  {name:<20} {spec}");
                    }
                }
            }
        },
        Command::Ask {
            workspace,
            question,
            json,
        } => {
            let start =
                workspace.unwrap_or(std::env::current_dir().context("read the current directory")?);
            let route = ferryman_channel::route_for(&start)?;
            let claims = ferryman_channel::ask::ask(&route, &question)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "question": question,
                        "claims": claims,
                    }))?
                );
            } else {
                println!("{}", ferryman_channel::ask::render(&question, &claims));
            }
        }
        Command::Communications { command } => match command {
            Communications::Send {
                project,
                sender,
                recipient,
                payload,
                reply_required,
                idempotency_key,
                acknowledgement_timeout_seconds,
            } => {
                let payload: Value =
                    serde_json::from_str(&payload).context("payload must be valid JSON")?;
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/communications/messages"),
                    Some(json!({
                        "sender":sender,
                        "recipient":recipient,
                        "payload_reference":"inline",
                        "payload":payload,
                        "reply_required":reply_required,
                        "idempotency_key":idempotency_key,
                        "acknowledgement_timeout_seconds":acknowledgement_timeout_seconds
                    })),
                )
                .await?
            }
            Communications::List { project } => {
                call(
                    &cli,
                    "GET",
                    format!("/v1/projects/{project}/communications/messages"),
                    None,
                )
                .await?
            }
            Communications::Inbox {
                project,
                actor,
                local_only,
            } => {
                let query = if local_only { "?synchronize=false" } else { "" };
                call(
                    &cli,
                    "GET",
                    format!("/v1/projects/{project}/communications/actors/{actor}/messages{query}"),
                    None,
                )
                .await?
            }
            Communications::Claim {
                project,
                message,
                recipient,
            } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/communications/messages/{message}/claim"),
                    Some(json!({"recipient":recipient})),
                )
                .await?
            }
            Communications::Acknowledge {
                project,
                message,
                recipient,
            } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/communications/messages/{message}/acknowledge"),
                    Some(json!({"recipient":recipient})),
                )
                .await?
            }
            Communications::Reconcile { project } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/communications/reconcile"),
                    None,
                )
                .await?
            }
            Communications::Status {
                project,
                local_only,
            } => {
                let query = if local_only {
                    "?probe_external=false"
                } else {
                    ""
                };
                call(
                    &cli,
                    "GET",
                    format!("/v1/projects/{project}/communications/status{query}"),
                    None,
                )
                .await?
            }
            Communications::MintActorToken { project, actor } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/communications/actors/{actor}/token"),
                    None,
                )
                .await?
            }
            Communications::Migrate {
                workspace,
                agent,
                dry_run,
            } => {
                let start = match workspace {
                    Some(path) => path,
                    None => std::env::current_dir().context("resolve current directory")?,
                };
                let route = ferryman_channel::route_for(&start)?;

                let entries = ferryman_channel::migration::inventory_v1(&route)?;
                let mut convertible = 0usize;
                for entry in &entries {
                    let message = entry.message();
                    match entry {
                        ferryman_channel::migration::MigrationEntry::Convertible { .. } => {
                            convertible += 1;
                            println!(
                                "convertible    {}  recipient={}",
                                message.id, message.recipient
                            )
                        }
                        ferryman_channel::migration::MigrationEntry::OperatorReview {
                            reason,
                            ..
                        } => println!(
                            "operator-review  {}  recipient={}  reason={reason}",
                            message.id, message.recipient
                        ),
                    }
                }
                println!(
                    "{} v1 message(s), {} convertible",
                    entries.len(),
                    convertible
                );

                if dry_run {
                    println!("dry-run: no files were written");
                    return Ok(());
                }
                if convertible == 0 {
                    println!("nothing to convert");
                    return Ok(());
                }

                let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                let identity = signing_identity(&route, &agent)?;

                for entry in entries {
                    if let ferryman_channel::migration::MigrationEntry::Convertible { message } =
                        entry
                    {
                        let outcome = ferryman_channel::migration::convert_v1_to_v2_with_identity(
                            &route, &message, &identity, false,
                        )?;
                        println!(
                            "converted {}  old={}  new={}",
                            outcome.message_id, outcome.old_digest, outcome.new_digest
                        );
                    }
                }
            }
            Communications::Unregister { project } => {
                call(
                    &cli,
                    "DELETE",
                    format!("/v1/projects/{project}/communications"),
                    None,
                )
                .await?
            }
        },
        Command::Workers { command } => match command {
            Workers::Register {
                project,
                capability,
            } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/workers"),
                    Some(json!({"capabilities":[capability]})),
                )
                .await?
            }
        },
        Command::Agents { command } => {
            match command {
                Agents::Create {
                    project,
                    role,
                    description,
                    persistence,
                } => call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/agents"),
                    Some(json!({"role":role,"description":description,"persistence":persistence})),
                )
                .await?,
                Agents::List { project } => {
                    call(&cli, "GET", format!("/v1/projects/{project}/agents"), None).await?
                }
            }
        }
        Command::Memory { command } => match command {
            Memory::Add {
                project,
                category,
                content,
                source,
            } => {
                call_memory(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/memory"),
                    Some(json!({"category":category,"content":content,"source":source})),
                )
                .await?
            }
            Memory::List { project, limit } => {
                let suffix = limit
                    .map(|value| format!("?limit={value}"))
                    .unwrap_or_default();
                call(
                    &cli,
                    "GET",
                    format!("/v1/projects/{project}/memory{suffix}"),
                    None,
                )
                .await?
            }
            Memory::AdoptV1 { project, workspace } => adopt_v1_profiles(workspace, &project)?,
        },
        Command::Artifacts { command } => match command {
            Artifacts::List { project, job } => {
                call(
                    &cli,
                    "GET",
                    format!("/v1/projects/{project}/jobs/{job}/artifacts"),
                    None,
                )
                .await?
            }
            Artifacts::Download {
                project,
                artifact,
                output,
            } => download_artifact(&cli, &project, &artifact, &output).await?,
        },
        Command::Consents { command } => match command {
            Consents::List { project } => {
                call(
                    &cli,
                    "GET",
                    format!("/v1/projects/{project}/consents"),
                    None,
                )
                .await?
            }
            Consents::Approve {
                project,
                consent,
                approver,
            } => {
                call_approver(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/consents/{consent}/approve"),
                    &approver,
                )
                .await?
            }
            Consents::Reject {
                project,
                consent,
                approver,
            } => {
                call_approver(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/consents/{consent}/reject"),
                    &approver,
                )
                .await?
            }
        },
        Command::Continuity { command } => match command {
            Continuity::Pack { project } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/continuity-packs"),
                    None,
                )
                .await?
            }
            Continuity::Recover { project, pack_hash } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/continuity-packs/{pack_hash}/recover"),
                    None,
                )
                .await?
            }
            Continuity::Drill { project } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/recovery-drill"),
                    None,
                )
                .await?
            }
            Continuity::GitConsent { project, pack_hash } => {
                call(
                    &cli,
                    "POST",
                    format!(
                        "/v1/projects/{project}/continuity-packs/{pack_hash}/delivery-consents"
                    ),
                    Some(json!({"target":"private_git"})),
                )
                .await?
            }
            Continuity::DeliverGit {
                project,
                pack_hash,
                consent,
            } => {
                call(
                    &cli,
                    "POST",
                    format!("/v1/projects/{project}/continuity-packs/{pack_hash}/deliver"),
                    Some(json!({"consent_id":consent})),
                )
                .await?
            }
            Continuity::Timeline {
                project,
                after,
                category,
            } => {
                let mut query = Vec::new();
                if let Some(after) = after {
                    query.push(format!("after={after}"));
                }
                if let Some(category) = category {
                    query.push(format!("category={category}"));
                }
                let suffix = if query.is_empty() {
                    String::new()
                } else {
                    format!("?{}", query.join("&"))
                };
                call(
                    &cli,
                    "GET",
                    format!("/v1/projects/{project}/timeline{suffix}"),
                    None,
                )
                .await?
            }
            Continuity::Simulate {
                project,
                policy,
                artifact_bytes,
                outbound,
            } => {
                let policy: Value =
                    serde_json::from_str(&policy).context("--policy must be JSON")?;
                call(&cli, "POST", format!("/v1/projects/{project}/policy/simulate"), Some(json!({"policy":policy,"artifact_bytes":artifact_bytes,"outbound":outbound}))).await?
            }
        },
    };
    Ok(())
}

/// The machine-readable half of `ferry enable`.
///
/// This lives in the binary rather than in `ferryman-ops` because it is a *presentation*
/// of the outcome, and the library has other callers - a tray application wants the
/// `Outcome` struct, not a string it has to parse back.
/// Resolve whether to create a dashboard operator during `ferry enable`.
///
/// What an interactive `enable` should do about the dashboard operator, or the
/// instruction an agent-driven `enable` should pass on to the human.
enum DashboardSetup {
    /// The human is at the terminal and has just typed their password privately.
    Create { name: String, password: String },
    /// An agent is driving: the human must create the operator in the browser,
    /// out of the agent's sight.
    DeferToBrowser,
}

/// The result of the dashboard setup, for reporting.
enum DashboardOutcome {
    Created {
        operator: String,
        public_key: String,
    },
    Deferred,
}

/// Resolve whether to create a dashboard operator during `ferry enable`.
///
/// A human at a terminal is asked and types the password privately (never
/// echoed). An agent (`--json`, or piped stdin) never sees or supplies the
/// password: it is told to hand the human a browser instead.
/// The address `git config user.email` holds, when it holds a plausible one.
///
/// `--no-includes` deliberately: an included config can pull a value from a file this
/// repository does not control, and this ends up registered as the person's contact
/// address. GitHub's `noreply` form is accepted - it is a real, deliverable address and
/// plenty of people commit under nothing else.
#[must_use]
fn git_configured_email() -> Option<String> {
    let output = ferryman_channel::proc::command("git")
        .args(["config", "--no-includes", "--get", "user.email"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let email = String::from_utf8(output.stdout).ok()?.trim().to_string();
    plausible_email(&email).then_some(email)
}

/// The shape, not the deliverability: one `@`, something either side, a dot after it - and
/// not a placeholder (`test@example.com`), which would register nobody and silently.
fn plausible_email(email: &str) -> bool {
    email.split_once('@').is_some_and(|(user, host)| {
        let host = host.to_ascii_lowercase();
        let placeholder = ["example.com", "example.org", "example.net"].contains(&host.as_str())
            || ["test", "invalid", "example", "localhost", "local"]
                .iter()
                .any(|tld| host.ends_with(&format!(".{tld}")));
        !user.is_empty() && host.contains('.') && !host.ends_with('.') && !placeholder
    })
}

/// The contact address, asked for rather than demanded.
///
/// The licence conditions free production use on registering one, so `enable` does need
/// it. What it does not need is to be the reason a stranger's first command fails with
/// clap's default message and nothing else. At a terminal this asks, and says in one
/// sentence why it is asking. Anywhere else - `--json`, a pipe, an unattended agent -
/// it fails as before, but with an error that explains the condition and names the two
/// ways to satisfy it, because the caller there cannot answer a question.
fn resolve_contact_email(email: Option<String>, as_json: bool) -> Result<String> {
    use std::io::{IsTerminal, Write};
    if let Some(email) = email {
        let email = email.trim().to_string();
        if !email.is_empty() {
            return Ok(email);
        }
    }
    // The address git is already committing as.
    //
    // Not a guess and not an invention - it is this person's own configured address,
    // sitting in the repository the command is being run in, and it is the address their
    // commits already carry. Asking an agent to stop and fetch a value that is on disk
    // three feet away was the last human step in an otherwise unattended install.
    //
    // Only consulted when nothing was passed, so `--email` and `FERRYMAN_EMAIL` always
    // win, and only when it looks like an address: git will happily hold nonsense there.
    if let Some(configured) = git_configured_email() {
        eprintln!("using the address git is configured with: {configured}");
        eprintln!("  (pass --email or set FERRYMAN_EMAIL to register a different one)");
        return Ok(configured);
    }
    if as_json || !std::io::stdin().is_terminal() {
        bail!(
            "this deployment needs a contact address before it can be enabled.\n\
             \n\
             Free production use is conditioned on registering one (LICENSE section 3).\n\
             Nothing about your code, your channel or your work is ever sent - PRIVACY.md\n\
             lists the entire payload, and a downloaded release has no endpoint configured\n\
             at all, so it sends nothing until you set one yourself.\n\
             \n\
             Pass it, or set it once:\n\
             \n\
             ferry enable --email you@example.com\n\
             FERRYMAN_EMAIL=you@example.com ferry enable"
        );
    }
    println!(
        "Ferryman asks for a contact address once. Free production use is conditioned on\n\
         registering one, and it is the only way anyone can reach you about licensing.\n\
         Nothing about your code or your work is ever sent - see PRIVACY.md."
    );
    loop {
        print!("Your email: ");
        std::io::stdout().flush()?;
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer)? == 0 {
            bail!("no address given, and no terminal left to ask on");
        }
        let answer = answer.trim();
        // Deliberately the weakest check that catches a typo: an address is a thing a
        // human reads, not a thing this program validates. Refusing a legitimate address
        // because it does not match somebody's regex is worse than accepting a wrong one,
        // which costs an email nobody reads.
        if answer.contains('@') && !answer.starts_with('@') && !answer.ends_with('@') {
            return Ok(answer.to_string());
        }
        println!("That does not look like an email address. Try again, or press Ctrl-C.");
    }
}

fn resolve_dashboard_setup(
    dashboard: bool,
    operator: Option<String>,
    email: &str,
    as_json: bool,
    has_operator: bool,
) -> Result<Option<DashboardSetup>> {
    use std::io::{IsTerminal, Write};
    let interactive = !as_json && std::io::stdin().is_terminal();

    if !dashboard {
        if !interactive {
            return Ok(None);
        }
        // Your identity is not a dashboard feature, and asking about it as one is how a
        // person ends up without it.
        //
        // This used to ask only "Set up the web dashboard?" - and creating the operator
        // identity happened to live behind a yes. Say no, quite reasonably, and setup
        // finishes having given you an agent key but no way to approve anything, and the
        // next screen tells you an operator is missing. The identity is what makes you a
        // person in this fleet; the dashboard is one place to use it. So when there isn't
        // one yet, that is the question, and it defaults to yes.
        if !has_operator {
            print!(
                "Create your operator identity now? It is how you approve work, and \n                 nothing can sign as you without it. [Y/n] "
            );
            std::io::stdout().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if matches!(answer.trim().to_ascii_lowercase().as_str(), "n" | "no") {
                println!(
                    "  Skipped. Create one later with 'ferry operator create --name <your-name>'."
                );
                return Ok(None);
            }
        } else {
            print!("Set up the web dashboard (approve work from a browser)? [y/N] ");
            std::io::stdout().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
                return Ok(None);
            }
        }
    }

    // An agent cannot type the operator's password here, and must not see it:
    // the human creates the operator in the browser.
    if !interactive {
        return Ok(Some(DashboardSetup::DeferToBrowser));
    }

    let name = match operator {
        Some(name) => name,
        None => {
            let default =
                ferryman_ops::identity::slug(email.split('@').next().unwrap_or("operator"));
            let default = if default.is_empty() {
                "operator".to_string()
            } else {
                default
            };
            print!("dashboard operator name [{default}]: ");
            std::io::stdout().flush()?;
            let mut answer = String::new();
            std::io::stdin().read_line(&mut answer)?;
            let input = answer.trim().to_string();
            if input.is_empty() { default } else { input }
        }
    };

    let first = rpassword::prompt_password("dashboard password: ")?;
    let second = rpassword::prompt_password("repeat dashboard password: ")?;
    if first != second {
        bail!("dashboard passwords did not match");
    }

    Ok(Some(DashboardSetup::Create {
        name,
        password: first,
    }))
}

/// The starter `ferryman-app.json` for a project with a web server (docs/APP_PROTOCOL.md).
///
/// A web server is a port in `compose.yaml`, an `EXPOSE` in a Containerfile or Dockerfile,
/// or a `dev`/`start` script in `package.json`. The file is written only when none exists,
/// and its `url` stays `TODO` until a person sets it, so the dashboard skips it until then.
/// Returns the report for `ferry enable`: `state` is `written`, `present`, or `none`.
fn starter_app_manifest(dir: &Path, project: &str) -> Value {
    let path = dir.join("ferryman-app.json");
    let Some((port, found)) = detect_web_server(dir) else {
        return json!({ "state": "none", "note": "no web server found (compose.yaml port, Containerfile EXPOSE or a dev script)" });
    };
    if path.exists() {
        return json!({ "state": "present", "path": path.display().to_string(), "found": found });
    }
    let id: String = project
        .to_ascii_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let id = id.trim_matches('-');
    let manifest = json!({
        "ferryman_app": 1,
        "apps": [{
            "id": format!("{id}-web"),
            "name": project,
            "project": project,
            "description": "TODO: one sentence on what a person does in this app.",
            "url": "TODO",
            "embed": false,
            "walled": false,
        }],
    });
    let text = serde_json::to_string_pretty(&manifest).unwrap_or_default() + "\n";
    match std::fs::write(&path, text) {
        Ok(()) => json!({
            "state": "written",
            "path": path.display().to_string(),
            "found": found,
            "port": port,
            "todo": match port {
                Some(p) => format!("set \"url\" to http://127.0.0.1:{p}/ (or the address people open) and the description"),
                None => "set \"url\" to the address people open, and the description".to_string(),
            },
        }),
        Err(err) => {
            json!({ "state": "error", "path": path.display().to_string(), "note": err.to_string() })
        }
    }
}

/// The port and source of the project's web server, when it has one. Heuristic on purpose:
/// it reads the usual spellings and falls back to "a web server, port unknown".
fn detect_web_server(dir: &Path) -> Option<(Option<u16>, String)> {
    for name in [
        "compose.yaml",
        "compose.yml",
        "docker-compose.yml",
        "docker-compose.yaml",
    ] {
        let Ok(text) = std::fs::read_to_string(dir.join(name)) else {
            continue;
        };
        // A list item "8080:80" or "127.0.0.1:8080:80": the host port is second from last.
        let port = text.lines().find_map(|line| {
            let item = line
                .trim()
                .strip_prefix("- ")?
                .trim()
                .trim_matches(|c| c == '"' || c == '\'');
            let parts: Vec<&str> = item.split(':').collect();
            (parts.len() >= 2)
                .then(|| parts[parts.len() - 2].parse::<u16>().ok())
                .flatten()
        });
        if port.is_some() {
            return Some((port, name.to_string()));
        }
    }
    for name in ["Containerfile", "Dockerfile"] {
        let Ok(text) = std::fs::read_to_string(dir.join(name)) else {
            continue;
        };
        let port = text.lines().find_map(|line| {
            let rest = line
                .trim()
                .strip_prefix("EXPOSE ")
                .or_else(|| line.trim().strip_prefix("expose "))?;
            rest.split_whitespace()
                .next()?
                .split('/')
                .next()?
                .parse::<u16>()
                .ok()
        });
        if port.is_some() {
            return Some((port, name.to_string()));
        }
    }
    if let Ok(text) = std::fs::read_to_string(dir.join("package.json"))
        && let Ok(pkg) = serde_json::from_str::<Value>(&text)
    {
        for script in ["dev", "start"] {
            if let Some(cmd) = pkg["scripts"][script].as_str() {
                let words: Vec<&str> = cmd.split_whitespace().collect();
                let port = words.iter().enumerate().find_map(|(i, w)| {
                    if let Some(p) = w.strip_prefix("PORT=") {
                        return p.parse::<u16>().ok();
                    }
                    matches!(*w, "--port" | "-p")
                        .then(|| words.get(i + 1)?.parse::<u16>().ok())
                        .flatten()
                });
                return Some((port, format!("package.json {script} script")));
            }
        }
    }
    None
}

fn report_enable_json(
    outcome: &enable::Outcome,
    dashboard: Option<&DashboardOutcome>,
    seed: &SeedReport,
    app_manifest: &Value,
) -> Result<()> {
    println!(
        "{}",
        serde_json::to_string_pretty(&json!({
            "enabled": true,
            "project": outcome.project,
            "agent": outcome.agent,
            "workspace": outcome.workspace.display().to_string(),
            "channel": outcome.route.communications.display().to_string(),
            "syncthing": outcome.syncthing,
            "agent_command": outcome.config.command,
            "agent_args": outcome.config.args,
            // Checked now rather than discovered at first-task time: a missing
            // engine is the most common reason a fresh setup does nothing.
            "command_found": outcome.command_found,
            // OmniRoute answers here and nothing uses it yet: see docs/ENGINE_SETUP.md.
            "omniroute_available": outcome.omniroute_unused,
            "review": outcome.config.review.as_str(),
            "public_key": outcome.public_key,
            "already_configured": outcome.steps.iter().all(|s| !s.created),
            // The starter app manifest (docs/APP_PROTOCOL.md): "written" with a TODO url
            // when the project has a web server, "present" or "none" otherwise.
            "app_manifest": app_manifest,
            // The operator seed, without its phrase. The phrase is the one secret
            // that has to survive and must never reach a result payload: an agent
            // running `--json` is told here that the seed was created or found, and
            // never given the words. "absent" means the machine has no seed yet -
            // a human should run `ferry enable` at a terminal (or restore a phrase).
            "operator": {
                "seed": seed.state,
                "fingerprint": seed.fingerprint,
                "note": (seed.state == "absent").then_some(
                    "no operator identity yet - run 'ferry operator create --name <your-name>', \
                     or 'ferry identity recover' to restore one from its phrase"
                ),
            },
            "dashboard": dashboard.map(|d| match d {
                DashboardOutcome::Created { operator, public_key } => json!({
                    "operator": operator,
                    "public_key": public_key,
                    "then_run": ["ferry dashboard"],
                }),
                DashboardOutcome::Deferred => json!({
                    "create_in_browser": true,
                    "note": "hand the human a browser; they create their operator there, out of this agent's sight",
                    "then_run": ["ferry dashboard"],
                }),
            }),
            "license": {
                "seats": outcome.counted.seats,
                "computers": outcome.counted.computers,
                "mobile_devices": outcome.counted.mobile_devices,
                "agents": "unlimited",
                "over_limit": outcome.counted.over_limit(),
                "exceeded": outcome.counted.exceeded(),
            },
            "files": outcome.steps.iter().map(|s| json!({
                "what": s.what,
                "path": s.path.display().to_string(),
                "created": s.created,
            })).collect::<Vec<_>>(),
            "next": {
                "share_this_folder": outcome.route.communications.display().to_string(),
                "with_folder_id": format!("{}-ferryman", outcome.project),
                "then_run": ["ferry agent run", "ferry agent review"],
            },
        }))?
    );
    Ok(())
}

/// The same facts, for a person.
fn report_enable_human(
    outcome: &enable::Outcome,
    dashboard: Option<&DashboardOutcome>,
    seed: &SeedReport,
    phrase: Option<&str>,
) {
    // Identity first, then what changed on disk.
    //
    // This used to open with a list of eight files and put the agent's name and key
    // underneath them, which is the wrong way round for the one moment that decides
    // whether a stranger keeps going. The first thing a person wants after running
    // setup is not an inventory of what was written - it is to know that they are now
    // someone, with a name and a key, in a thing that has a shape. The files are still
    // here, below, for the reader who wants them.
    println!();
    println!("  You are '{}' on this machine.", outcome.agent);

    // The first run of all, in the same breath as the identity it belongs to: the
    // recovery phrase is the only copy that will ever exist, so it is printed once,
    // here, and never again. An existing seed is used silently - never re-displayed.
    if let Some(phrase) = phrase {
        println!();
        println!("  Your recovery phrase - the only copy, shown once:");
        println!();
        println!("    {phrase}");
        println!();
        println!("  It is the only secret that has to survive: this one phrase restores");
        println!("  every identity derived from it. Write it down and keep it safe.");
        println!("  Ferryman will not show it again.");
    }

    // The one fingerprint a person reads aloud to verify out of band, versus the
    // O(agents) fingerprints verification used to demand. Shown whenever a seed
    // exists - it is a public key, not a secret.
    if let Some(fingerprint) = &seed.fingerprint {
        println!();
        println!("  Operator fingerprint");
        println!("  {fingerprint}");
        println!("  This is how a colleague verifies, out of band, that they are talking");
        println!("  to you and not someone else.");
    } else if seed.state == "absent" {
        println!();
        // Names the command that actually creates one.
        //
        // This used to say "run 'ferry enable'" - printed BY `ferry enable`, on the first
        // screen a new user ever sees. Running it again printed the same sentence, and
        // `ferry operator list` offered only to *import* a file a new user does not have.
        // A stranger following the README had no way out of that loop at all. Found by
        // installing on a machine that had never run Ferryman, which nobody had done.
        println!("  No operator identity yet. To create yours:");
        println!("      ferry operator create --name <your-name>");
        println!("  or, if you already have one elsewhere:");
        println!("      ferry identity recover          # from your 24-word phrase");
        println!("      ferry operator import --file <file>");
    }

    println!();
    println!("  Key      {}", outcome.public_key);
    println!(
        "           This is how every other machine will know your work is yours.\n\
         \x20          Nothing signs as you without it, and it never leaves this machine."
    );
    println!();
    println!("  Project  {}", outcome.project);
    println!(
        "  Engine   {} {}",
        outcome.config.command,
        outcome.config.args.join(" ")
    );
    println!("  Review   {}", outcome.config.review.as_str());
    if !outcome.command_found {
        println!(
            "  WARNING  '{}' is not on this machine's PATH - tasks would fail to \
             start. Install it, or edit command/args in .ferryman/agent.toml \
             (see docs/ENGINE_SETUP.md). Run 'ferry doctor' after fixing.",
            outcome.config.command
        );
    }
    if outcome.omniroute_unused {
        println!(
            "  TIP      OmniRoute answers on this machine ({}): a free gateway to many \
             providers. Add it as an engine - `ferry engines policy recommend` shows the \
             lines for .ferryman/agent.toml, and docs/ENGINE_SETUP.md explains it.",
            ferryman_ops::omniroute::DEFAULT_URL
        );
    }
    println!();
    println!("  Written:");
    for step in &outcome.steps {
        println!(
            "    {:<16} {}  {}",
            step.what,
            if step.created { "created" } else { "present" },
            step.path.display()
        );
    }
    println!();
    match dashboard {
        Some(DashboardOutcome::Created { operator, .. }) => {
            println!("  dashboard  operator '{operator}' created");
            println!("             run `ferry dashboard` and sign in as {operator}");
        }
        Some(DashboardOutcome::Deferred) => {
            println!("  dashboard  run `ferry dashboard` and create the operator in the browser");
        }
        None => {}
    }
    println!();
    match &outcome.syncthing {
        Some(setup) if setup.available => {
            println!("  syncthing  folder '{}' registered", setup.folder_id);
            if setup.shared_with.is_empty() {
                println!("             no other devices paired yet");
            } else {
                for peer in &setup.shared_with {
                    println!("             shared with {}", peer.name);
                }
            }
            if let Some(id) = &setup.device_id {
                println!("             this device: {id}");
            }
        }
        Some(setup) => println!("  syncthing  not wired: {}", setup.note),
        None => println!("  syncthing  skipped (--no-syncthing)"),
    }
    println!();
    // What to do next, told to the person who is actually standing here.
    //
    // This used to end with two more commands to type, which assumes the reader is
    // comfortable at a terminal. The stated goal is the opposite: setup is a form in a
    // browser, and "no command line bullshit" for the end user. So the last thing setup
    // says is how to stop using the command line - and `ferry dashboard` is one command,
    // once, after which everything happens in a page.
    //
    // The worker commands stay, below, because a headless machine has no browser and
    // that is exactly how every machine in this fleet but the operator's runs.
    println!("Next, open the dashboard - everything else happens there:");
    println!("  ferry dashboard        # then open the address it prints");
    println!();
    println!("On a headless machine, with no browser:");
    println!("  ferry agent run        # does work");
    println!("  ferry agent review     # judges results");
    if outcome.counted.over_limit() {
        eprint!(
            "{}",
            ferryman_channel::licensing::over_limit_notice(&outcome.counted)
        );
    }
}

/// How an artifact's signature reads in a log line.
///
/// An unsigned artifact is not an error - older peers wrote them - but a log that does
/// not distinguish them is a log that quietly implies provenance it cannot show.
fn signed_suffix(signed_by: Option<&str>) -> String {
    match signed_by {
        Some(who) => format!("  [signed {who}]"),
        None => "  [unsigned]".to_string(),
    }
}

async fn jobs(cli: &Cli, command: Jobs) -> Result<()> {
    match command {
        Jobs::Submit {
            project,
            input,
            requires_approval,
            requires_review,
            max_attempts,
            idempotency_key,
        } => {
            let input: Value = serde_json::from_str(&input).context("--input must be JSON")?;
            call(cli,"POST",format!("/v1/projects/{project}/jobs"),Some(json!({"input":input,"requires_approval":requires_approval,"requires_review":requires_review,"max_attempts":max_attempts,"idempotency_key":idempotency_key}))).await?
        }
        Jobs::Get { project, job } => {
            call(
                cli,
                "GET",
                format!("/v1/projects/{project}/jobs/{job}"),
                None,
            )
            .await?
        }
        Jobs::AwaitingReview { project } => {
            call(
                cli,
                "GET",
                format!("/v1/projects/{project}/jobs/awaiting-review"),
                None,
            )
            .await?
        }
        Jobs::Accept {
            project,
            reviewer,
            job,
        } => {
            call(
                cli,
                "POST",
                format!("/v1/projects/{project}/jobs/{job}/accept"),
                Some(serde_json::json!({ "reviewer": reviewer })),
            )
            .await?
        }
        Jobs::RequestChanges {
            project,
            reviewer,
            notes,
            job,
        } => {
            call(
                cli,
                "POST",
                format!("/v1/projects/{project}/jobs/{job}/request-changes"),
                Some(serde_json::json!({ "reviewer": reviewer, "notes": notes })),
            )
            .await?
        }
        Jobs::Approve { project, job } => {
            call(
                cli,
                "POST",
                format!("/v1/projects/{project}/jobs/{job}/approve"),
                None,
            )
            .await?
        }
        Jobs::Reject { project, job } => {
            call(
                cli,
                "POST",
                format!("/v1/projects/{project}/jobs/{job}/cancel"),
                None,
            )
            .await?
        }
        Jobs::List {
            project,
            status,
            limit,
            cursor,
        } => {
            let mut query = Vec::new();
            if let Some(status) = status {
                query.push(format!("status={status}"));
            }
            if let Some(limit) = limit {
                query.push(format!("limit={limit}"));
            }
            if let Some(cursor) = cursor {
                query.push(format!("cursor={cursor}"));
            }
            let suffix = if query.is_empty() {
                String::new()
            } else {
                format!("?{}", query.join("&"))
            };
            call(
                cli,
                "GET",
                format!("/v1/projects/{project}/jobs{suffix}"),
                None,
            )
            .await?
        }
        Jobs::Tail { project, job } => tail_events(cli, &project, &job).await?,
    };
    Ok(())
}
async fn tail_events(cli: &Cli, project: &str, job: &str) -> Result<()> {
    let response = reqwest::Client::new()
        .get(format!(
            "{}/v1/projects/{project}/jobs/{job}/events",
            cli.endpoint
        ))
        .bearer_auth(server_token(cli)?)
        .send()
        .await?
        .error_for_status()?;
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        print!("{}", String::from_utf8_lossy(&chunk?));
    }
    Ok(())
}
async fn download_artifact(
    cli: &Cli,
    project: &str,
    artifact: &str,
    output: &PathBuf,
) -> Result<()> {
    let response = reqwest::Client::new()
        .get(format!(
            "{}/v1/projects/{project}/artifacts/{artifact}/content",
            cli.endpoint
        ))
        .bearer_auth(server_token(cli)?)
        .send()
        .await?
        .error_for_status()?;
    let bytes = response.bytes().await?;
    std::fs::write(output, bytes)?;
    println!("wrote {}", output.display());
    Ok(())
}
/// The token for a server call, with an error that says what to do rather than a panic.
fn server_token(cli: &Cli) -> Result<&str> {
    cli.token.as_deref().filter(|t| !t.is_empty()).context(
        "this command talks to a Ferryman server, which needs --token or FERRYMAN_TOKEN. \
         The `ferry channel` commands need no server and no token.",
    )
}

async fn call(cli: &Cli, method: &str, path: String, body: Option<Value>) -> Result<()> {
    let client = reqwest::Client::new();
    let mut request = client
        .request(method.parse()?, format!("{}{}", cli.endpoint, path))
        .bearer_auth(server_token(cli)?);
    if let Some(body) = body {
        request = request.json(&body)
    };
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        anyhow::bail!("bridge returned {status}: {text}")
    };
    println!("{text}");
    Ok(())
}
async fn call_memory(cli: &Cli, method: &str, path: String, body: Option<Value>) -> Result<()> {
    let client = reqwest::Client::new();
    let mut request = client
        .request(method.parse()?, format!("{}{}", cli.endpoint, path))
        .bearer_auth(server_token(cli)?);
    if let Some(token) = &cli.memory_token {
        request = request.header("x-ferryman-memory-token", token);
    };
    if let Some(body) = body {
        request = request.json(&body)
    };
    let response = request.send().await?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        anyhow::bail!("bridge returned {status}: {text}")
    };
    println!("{text}");
    Ok(())
}
async fn call_approver(cli: &Cli, method: &str, path: String, approver: &str) -> Result<()> {
    let response = reqwest::Client::new()
        .request(method.parse()?, format!("{}{}", cli.endpoint, path))
        .bearer_auth(server_token(cli)?)
        .header("x-ferryman-approver", approver)
        .send()
        .await?;
    let status = response.status();
    let text = response.text().await?;
    if !status.is_success() {
        anyhow::bail!("bridge returned {status}: {text}")
    };
    println!("{text}");
    Ok(())
}

/// Channel commands, all of which work with nothing running.
///
/// Every one of these reads or writes the synced folder directly. There is no server to
/// start, no port to open and no token to mint: locating the channel is a walk up the
/// directory tree, and delivering a message is writing a file that Syncthing then
/// carries. The server offers the same operations over HTTP for callers that want them,
/// but it was never doing anything a local process could not do for itself.
/// Licence accounting.
async fn license_command(command: License) -> Result<()> {
    let route_for = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };
    match command {
        License::Keygen { out } => {
            let path = match out {
                Some(path) => path,
                None => licensor::default_path()
                    .context("no machine state directory to write a licensor key into")?,
            };
            println!("This mints the key that signs every Ferryman licence you sell.");
            println!("Only the person selling Ferryman needs it, and only once.");
            println!();
            let password = rpassword::prompt_password("password for the licensor key: ")?;
            let again = rpassword::prompt_password("again: ")?;
            if password != again {
                bail!("those did not match; nothing was written");
            }
            let record = licensor::keygen(&path, &password)?;
            println!();
            println!("sealed key   {}", path.display());
            println!("public key   {}", record.public_key_hex);
            println!();
            println!("  The public key goes into the binary, as LICENSOR_PUBLIC_KEY in");
            println!("  crates/ferryman-channel/src/entitlement.rs. It is public: paste it");
            println!("  anywhere.");
            println!();
            println!("  The sealed key is ciphertext, so it is safe to back up and safe to");
            println!("  send to yourself over an end-to-end encrypted messenger. Send the");
            println!("  PASSWORD by a different route than the file - together they are");
            println!("  simply the key. Anyone holding both can issue licences as you.");
            println!();
            println!("  Losing it is worse than losing a release key: minting a replacement");
            println!("  invalidates every licence already issued, and your customers find");
            println!("  out before you do.");
        }
        License::Issue {
            to,
            seats,
            computers,
            mobile,
            until,
            note,
            referred_by,
            key,
            out,
        } => {
            let key_path = match key {
                Some(path) => path,
                None => licensor::default_path().context("no licensor key path to read")?,
            };
            let covers_builds_before = match until {
                None => None,
                Some(day) => Some(
                    chrono::NaiveDate::parse_from_str(&day, "%Y-%m-%d")
                        .context("--until must be a date, as YYYY-MM-DD")?
                        .and_hms_opt(0, 0, 0)
                        .map(|at| at.and_utc())
                        .context("that date has no midnight")?,
                ),
            };
            let password = rpassword::prompt_password("password for the licensor key: ")?;
            let signing = licensor::open(&key_path, &password)?;

            let mut entitlement = ferryman_channel::entitlement::Entitlement {
                id: uuid::Uuid::new_v4().to_string(),
                subject: to.trim().to_string(),
                seats,
                computers,
                mobile_devices: mobile,
                issued: chrono::Utc::now(),
                covers_builds_before,
                note,
                referred_by: referred_by
                    .map(|who| who.trim().to_string())
                    .filter(|who| !who.is_empty()),
                signed_by: None,
                signature: None,
            };
            entitlement.sign(&signing);

            let path = out.unwrap_or_else(|| {
                PathBuf::from(format!("{}.ferryman-licence", entitlement.subject))
            });
            std::fs::write(&path, serde_json::to_vec_pretty(&entitlement)?)
                .with_context(|| format!("write {}", path.display()))?;

            let allowance = |value: Option<usize>| match value {
                Some(count) => count.to_string(),
                None => "unlimited".to_string(),
            };
            println!("licence     {}", path.display());
            println!("id          {}", entitlement.id);
            println!("subject     {}", entitlement.subject);
            println!("seats       {}", allowance(entitlement.seats));
            println!("computers   {}", allowance(entitlement.computers));
            println!("phones      {}", allowance(entitlement.mobile_devices));
            println!(
                "covers      {}",
                entitlement.covers_builds_before.map_or_else(
                    || "every build, for good".to_string(),
                    |at| format!("builds released before {}", at.format("%Y-%m-%d"))
                )
            );
            if let Some(referrer) = &entitlement.referred_by {
                println!("referred by {referrer}");
            }
            println!();
            println!("  Send that file to the customer. It is signed, not secret: it grants");
            println!("  only to the fingerprint named in it, so it is useless to anyone else.");
            println!("  They install it with:  ferry license install <file>");
        }
        License::Install { file } => {
            let entitlement = ferryman_channel::entitlement::install(&file)?;
            println!(
                "installed. {}",
                ferryman_channel::entitlement::standing().describe()
            );
            println!("  id       {}", entitlement.id);
            if !entitlement.note.trim().is_empty() {
                println!("  note     {}", entitlement.note);
            }
            println!();
            println!("  ferry license status shows what this machine now counts as.");
        }
        License::Status { workspace, json } => license::status(&route_for(workspace)?, json)?,
        License::Register {
            workspace,
            email,
            device,
            all,
        } => {
            let kind = ferryman_channel::licensing::DeviceKind::parse(&device)?;
            if all {
                let routes = target_routes(&Targets {
                    workspace: None,
                    comms: None,
                })?;
                let mut failed = 0;
                for route in &routes {
                    println!("{}:", route.project_id);
                    if let Err(error) = license::register(route, &email, kind) {
                        failed += 1;
                        eprintln!("  not registered: {error:#}");
                    }
                }
                println!(
                    "registered in {} of {} channel(s)",
                    routes.len() - failed,
                    routes.len()
                );
            } else {
                license::register(&route_for(workspace)?, &email, kind)?;
            }
        }
        License::Checkin { workspace, dry_run } => {
            license::check_in(&route_for(workspace)?, dry_run).await?
        }
    }
    Ok(())
}

/// The agentic loop.
///
/// A pass that fails does not stop the loop: an agent CLI that is briefly missing, or a
/// single task whose reply cannot be parsed, must not take the whole machine off the
/// fleet. The failure is printed and the next pass tries again.
/// What the worker loops report through: the terminal, and this machine's run log.
///
/// The loops themselves did not change to gain a log - deciding where their output goes
/// is the caller's job, which is what the `Progress` trait was separated out for.
/// Answer the read-only questions other machines asked this worker (`ferry_ask_machine`).
/// Best effort and quiet when there are none; sent over whatever carries the channel.
async fn serve_asks(
    route: &ferryman_channel::ProjectRoute,
    config: &agent::AgentConfig,
    report: &dyn ferryman_ops::Progress,
) {
    let Ok(identity) =
        ferryman_channel::AgentIdentity::load_or_create(&config.agent, &route.attachment)
    else {
        return;
    };
    let send = |message: &ferryman_channel::Message| {
        let mut engine = match lane::carried_by_iroh(route) {
            Some(_) => ferryman_channel::system_delivery_engine_carried("iroh"),
            None => ferryman_channel::system_delivery_engine(),
        };
        engine.send(route, message).map(|_| ())
    };
    let root = ferryman_channel::ferry::find_root();
    ferryman_ops::askmachine::serve(
        route,
        config,
        &identity,
        root.as_ref(),
        &send,
        &|line| mcp_agent::secret_shape(line).is_some(),
        report,
    )
    .await;
}

fn worker_progress() -> ferryman_ops::runlog::Logged<ferryman_ops::Stdout> {
    ferryman_ops::runlog::Logged {
        inner: ferryman_ops::Stdout,
    }
}

/// Hands a bulk command the master's identity for each project it is about to write into:
/// the operator's, unlocked once with their password, or a machine master's key beside a
/// checkout. Never called for a project that needs nothing written.
fn bulk_signer(
    root: &ferryman_channel::ferry::Root,
) -> impl FnMut(&ferryman_channel::ferry::Entry, &str) -> Result<ferryman_channel::AgentIdentity> {
    let attachments: Vec<PathBuf> = root
        .read()
        .projects
        .iter()
        .filter_map(ferryman_channel::ferry::Entry::attachment)
        .chain([root.path.clone()])
        .collect();
    // A failed unlock is remembered: the same wrong password is not asked for once per
    // project.
    let mut failure: Option<String> = None;
    move |entry: &ferryman_channel::ferry::Entry, declared: &str| {
        if let Some(why) = &failure {
            bail!("{why}");
        }
        if let Some(held) =
            held_operator().filter(|held| held.name().eq_ignore_ascii_case(declared))
        {
            return Ok(held);
        }
        for attachment in entry.attachment().iter().chain(attachments.iter()) {
            match hold_operator(attachment, declared) {
                Ok(true) => {
                    if let Some(held) = held_operator() {
                        return Ok(held);
                    }
                }
                Ok(false) => {
                    if let Some(identity) =
                        ferryman_channel::AgentIdentity::load_existing(declared, attachment)?
                    {
                        return Ok(identity);
                    }
                }
                Err(error) => {
                    failure = Some(format!("could not unlock '{declared}': {error:#}"));
                    return Err(error);
                }
            }
        }
        bail!("this machine holds no signing key or operator identity for '{declared}'")
    }
}

/// `ferry team revoke --name <name> --all`: end one identity's access in every project the
/// signing master owns, channel-only and archived ones included.
fn team_revoke_all(name: &str, reason: &str, as_master: Option<String>) -> Result<()> {
    use ferryman_ops::fleet::{self, Revocation};
    let root = ferryman_channel::ferry::find_root()
        .context("no ferry root yet - make one with `ferry root init`")?;
    let master = match as_master {
        Some(master) => master,
        None => fleet::dominant_master(&root).context(
            "no project here has a master yet; claim them with 'ferry root master', or say \
             who signs with --as",
        )?,
    };
    println!("revoking '{name}' where {master} is master: {reason}");
    let mut signer = bulk_signer(&root);
    let done = fleet::revoke_everywhere(&root, name, reason, &master, &mut signer);
    let (mut revoked, mut there, mut other) = (0, 0, 0);
    for (project, outcome) in &done {
        match outcome {
            Revocation::Revoked => {
                revoked += 1;
                println!("  {project}: revoked (signed by {master})");
                unshare_revoked_devices(&root, project, name);
            }
            Revocation::AlreadyRevoked => {
                there += 1;
                println!("  {project}: already revoked");
            }
            Revocation::NotMaster { master: theirs } => {
                other += 1;
                println!("  {project}: skipped - its master is {theirs}, not {master}");
            }
            Revocation::NoMaster => {
                other += 1;
                println!("  {project}: skipped - no master yet ('ferry root master')");
            }
            Revocation::NotAMember => {
                other += 1;
                println!("  {project}: nothing to revoke - '{name}' never joined it");
            }
            Revocation::Skipped(why) => {
                other += 1;
                println!("  {project}: skipped - {why}");
            }
        }
    }
    println!(
        "'{name}': {revoked} revoked, {there} already revoked, {other} skipped or not a member"
    );
    println!("note: what already synced is on their disk; rotate any secret sealed to them");
    Ok(())
}

/// Unshare a project's folder from the devices an invitation paired for `name`, as the
/// single-project `team revoke` does. Best effort: the revocation is the part that counts.
fn unshare_revoked_devices(root: &ferryman_channel::ferry::Root, project: &str, name: &str) {
    use ferryman_channel::invite;
    let Some(entry) = root
        .read()
        .projects
        .into_iter()
        .find(|entry| entry.project_id == project)
    else {
        return;
    };
    let Ok((route, _)) = (ferryman_channel::ferry::Entry {
        repo: None,
        ..entry
    })
    .route(root) else {
        return;
    };
    let Ok(invites) = invite::list(&route) else {
        return;
    };
    let devices: Vec<String> = invites
        .into_iter()
        .filter(|(i, _)| {
            i.operator
                .as_deref()
                .is_some_and(|o| o.eq_ignore_ascii_case(name))
                || invite::read_acceptance(&route, &i.id)
                    .ok()
                    .flatten()
                    .is_some_and(|a| a.operator.eq_ignore_ascii_case(name))
        })
        .filter_map(|(i, _)| i.accepted_device)
        .collect();
    if devices.is_empty() {
        return;
    }
    match ferryman_channel::syncthing_unshare_folder(&route, &devices) {
        Ok(_) => println!("    folder unshared from {} device(s)", devices.len()),
        Err(error) => println!("    could not unshare the folder: {error:#}"),
    }
}

/// `ferry team approve <name> --all`: one identity, every project the signing master owns.
fn team_approve_all(
    name: &str,
    role: Option<String>,
    as_master: Option<String>,
    given_key: Option<String>,
) -> Result<()> {
    use ferryman_ops::fleet::{self, Enrolment};
    let root = ferryman_channel::ferry::find_root()
        .context("no ferry root yet - make one with `ferry root init`")?;
    let role = role.unwrap_or_else(|| "worker".to_owned());
    // The key is the one this machine holds for the name, or the one the master typed.
    // Never one read off a roster: a channel is a folder anyone in the project can write,
    // and a key found there is whatever the last writer of that file chose. Enrolling it
    // in every project at once would hand that writer all of them.
    let here = std::env::current_dir()
        .ok()
        .and_then(|dir| ferryman_channel::discover_attachment(&dir));
    let key = match (
        fleet::machine_key(&root, here.as_deref(), name)?,
        given_key.map(|key| key.trim().to_ascii_lowercase()),
    ) {
        (Some(held), Some(given)) if held != given => bail!(
            "--key is not the key this machine holds for '{name}' ({}...). One of them is \
             the wrong identity; nothing was written",
            &held[..12]
        ),
        (Some(held), _) => held,
        (None, Some(given)) => given,
        (None, None) => bail!(
            "this machine holds no key for '{name}', and a roster is not a place to take \
             one from. Run this where '{name}' lives, or pass its public key: --key <64 hex \
             characters>"
        ),
    };
    fleet::check_enrolment(name, &role, &key)?;
    let master = match as_master {
        Some(master) => master,
        None => fleet::dominant_master(&root).context(
            "no project here has a master yet; claim them with 'ferry root master', or say \
             who signs with --as",
        )?,
    };
    println!(
        "enrolling '{name}' as {role} ({}), signing as {master}",
        &key[..key.len().min(12)]
    );
    let mut signer = bulk_signer(&root);
    let done = fleet::enrol(&root, name, &role, &key, &master, &mut signer);
    let (mut added, mut there, mut not_master, mut other) = (0, 0, 0, 0);
    for (project, outcome) in &done {
        match outcome {
            Enrolment::Added { roster, grant } => {
                added += 1;
                let what = match (roster, grant) {
                    (true, true) => "roster entry and grant",
                    (true, false) => "roster entry",
                    _ => "grant",
                };
                println!("  {project}: added ({what}, signed by {master})");
            }
            Enrolment::AlreadyThere => {
                there += 1;
                println!("  {project}: already there");
            }
            Enrolment::NotMaster { master: theirs } => {
                not_master += 1;
                println!("  {project}: skipped - its master is {theirs}, not {master}");
            }
            Enrolment::NoMaster => {
                other += 1;
                println!("  {project}: skipped - no master yet ('ferry root master')");
            }
            Enrolment::Skipped(why) => {
                other += 1;
                println!("  {project}: skipped - {why}");
            }
        }
    }
    println!(
        "'{name}' as {role}: {added} added, {there} already there, {not_master} skipped (not \
         master), {other} skipped (other)"
    );
    println!(
        "serve them all with: ferry agent run --all-projects   (--dry-run says what it would do)"
    );
    Ok(())
}

#[derive(Subcommand, Clone)]
enum AccessCommand {
    /// Show each agent's level and whether it is enforced for the project.
    Show {
        /// A project id filed in the ferry root. Omit for the project in the current
        /// directory, or every project when you are not in one.
        #[arg(long)]
        project: Option<String>,
    },
    /// Set an agent's level. Only the project's master can: it signs the grant.
    Set {
        /// The project id.
        project: String,
        /// The agent's name on the roster.
        agent: String,
        /// worker, member or orchestrator.
        level: String,
    },
    /// Admit agents that registered after the first Worker was set, as Members. They stay
    /// Workers until you do; with no names this only lists who is waiting.
    Admit {
        /// The project id.
        project: String,
        /// Who to admit.
        agents: Vec<String>,
        /// Admit everyone on the list (read the list first).
        #[arg(long)]
        all: bool,
    },
}

fn print_expiry(report: &ferryman_channel::ttl::Report) {
    let (verb, purge) = if report.dry_run {
        ("would expire", "would delete from quarantine")
    } else {
        ("expired", "deleted from quarantine")
    };
    if let Some(note) = &report.note {
        println!("{note}");
    }
    for file in &report.expired {
        println!("{verb} {file}");
    }
    for batch in &report.purged {
        println!("{purge} {batch}");
    }
    if report.note.is_none() {
        println!(
            "{verb} {} file(s); {} not old enough yet; {} link(s) left alone",
            report.expired.len(),
            report.waiting,
            report.links_skipped
        );
    }
}

/// `ferry channel ttl`: the master's expiry rule for hand-ins and the outbox.
fn ttl_command(command: TtlCommand) -> Result<()> {
    use ferryman_channel::ttl;
    match command {
        TtlCommand::Show { project } => {
            let route = access_route(&project)?;
            let summary = ttl::summary(&route);
            println!("{project}: {}", summary.line().1);
            if let ttl::Rule::Active(rule) = &summary.rule {
                println!(
                    "  rule {} signed by {} at {}",
                    rule.seq,
                    rule.signed_by,
                    rule.at.format("%Y-%m-%d %H:%M UTC")
                );
            }
        }
        TtlCommand::Set {
            project,
            days,
            paths,
        } => {
            let route = access_route(&project)?;
            let master = master_of(&route, &project)?;
            let rule = ttl::set(&route, &signing_identity(&route, &master)?, days, &paths)?;
            println!(
                "{project}: files under {} expire after {} days (rule {}). Each machine \
                 applies it itself; nothing is sent to delete anything.",
                rule.paths.join(", "),
                rule.days,
                rule.seq
            );
        }
        TtlCommand::Clear { project } => {
            let route = access_route(&project)?;
            let master = master_of(&route, &project)?;
            let rule = ttl::clear(&route, &signing_identity(&route, &master)?)?;
            println!("{project}: expiry switched off (rule {})", rule.seq);
        }
    }
    Ok(())
}

fn master_of(route: &ferryman_channel::ProjectRoute, project: &str) -> Result<String> {
    let Some(declaration) = ferryman_channel::master::read_master(route)? else {
        bail!("{project} has no master yet; claim it with 'ferry root master'");
    };
    Ok(declaration.master)
}

fn access_route(project: &str) -> Result<ferryman_channel::ProjectRoute> {
    let root = ferryman_channel::ferry::find_root().context(
        "no ferry root here; run this in the project, or make a root with 'ferry root init'",
    )?;
    let entry = root
        .read()
        .projects
        .into_iter()
        .find(|entry| entry.project_id == project)
        .with_context(|| {
            format!(
                "no project '{project}' in {}",
                root.manifest_path().display()
            )
        })?;
    Ok(entry.route(&root)?.0)
}

/// `ferry seat` - one identity, key and charter for one chat session on one project.
#[derive(Subcommand, Clone)]
enum SeatCommand {
    /// Make a seat for a chat session. Until the master approves it, it is a Worker.
    Create {
        /// The seat's name, e.g. reports-chat.
        #[arg(value_parser = agent_name)]
        alias: String,
        /// The project id filed in the ferry root.
        #[arg(long)]
        project: String,
        /// What the seat is for and may touch. Defaults to a plain reports-and-asks charter.
        #[arg(long, default_value = "")]
        charter: String,
        /// Let the seat hand an order to another name (`--to`). Off by default: a seat files
        /// its own reports and asks.
        #[arg(long)]
        may_assign: bool,
    },
    /// The master's one tap: make the seat a Member, so it may file orders.
    Approve {
        #[arg(value_parser = agent_name)]
        alias: String,
        #[arg(long)]
        project: String,
    },
    /// Put the approval on the master's dashboard as one Approve button, signed by this
    /// machine's agent, for a master who does not use a terminal.
    Request {
        #[arg(value_parser = agent_name)]
        alias: String,
        #[arg(long)]
        project: String,
        /// Who asks. Defaults to this machine's agent.
        #[arg(long)]
        agent: Option<String>,
    },
}

fn seat_command(command: SeatCommand) -> Result<()> {
    match command {
        SeatCommand::Create {
            alias,
            project,
            charter,
            may_assign,
        } => {
            let route = access_route(&project)?;
            let identity = ferryman_channel::seat::create(&route, &alias, &charter, may_assign)?;
            println!(
                "seat {name} made on {project} (key {key}). It is a Worker until the master \
                 approves: ferry seat approve {name} --project {project}\n\
                 Use it: ferry mcp serve --as {name}, or --as {name} on ferry channel \
                 order/claim/submit.",
                name = identity.name(),
                key = &identity.public_key_hex()[..12],
            );
        }
        SeatCommand::Approve { alias, project } => {
            let route = access_route(&project)?;
            let Some(master) = ferryman_channel::master::read_master(&route)?.map(|d| d.master)
            else {
                bail!("{project} has no master yet; claim it with 'ferry root master'");
            };
            let identity = signing_identity(&route, &master)?;
            ferryman_channel::seat::approve(&route, &identity, &alias)?;
            println!("seat {alias} is now a Member of {project} (signed by {master})");
        }
        SeatCommand::Request {
            alias,
            project,
            agent,
        } => {
            let route = access_route(&project)?;
            if !ferryman_channel::seat::is_seat(&route, &alias) {
                bail!("'{alias}' is not a seat on {project}");
            }
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &agent)?;
            let id = format!("seat-{}", ferryman_channel::canonical_agent_name(&alias));
            let asked = ferryman_channel::seat::ask_approval(&route, &identity, &alias)?;
            println!(
                "{} {id} in {project}",
                if asked { "asked" } else { "already asked" }
            );
        }
    }
    Ok(())
}

/// `ferry access` - who may do what in a project.
fn access_command(command: AccessCommand) -> Result<()> {
    use ferryman_channel::access;
    match command {
        AccessCommand::Show { project } => {
            // Showing changes nothing: no filing of the project in the root, no update of
            // what this machine remembers of the master's grants.
            ferryman_channel::known::read_only();
            access::read_only();
            let routes = match project {
                Some(project) => vec![access_route(&project)?],
                None => {
                    let here = std::env::current_dir().context("read the current directory")?;
                    if let Ok(route) = ferryman_channel::route_for(&here) {
                        vec![route]
                    } else {
                        let root = ferryman_channel::ferry::find_root()
                            .context("not in a project, and no ferry root to list")?;
                        root.read()
                            .projects
                            .iter()
                            .filter(|entry| entry.channel.is_dir())
                            .filter_map(|entry| entry.route(&root).ok().map(|(route, _)| route))
                            .collect()
                    }
                }
            };
            for route in routes {
                let channel = &route.communications;
                let grants = access::grants(channel, &route.project_id);
                println!(
                    "{}  ({})",
                    route.project_id,
                    if access::enforced(channel, &route.project_id) {
                        "enforced: hand-ins are kept apart from the channel"
                    } else {
                        "recorded only: this project's hand-ins sit inside its channel, so a \
                         Worker has nowhere else to write"
                    }
                );
                for (agent, level) in access::levels(channel, &route.project_id) {
                    let source = if grants.contains_key(&agent) {
                        "granted by the master"
                    } else if level == access::Level::Worker {
                        "not admitted by the master, so a Worker"
                    } else {
                        "default"
                    };
                    println!("  {agent:<24} {:<13} {source}", level.as_str());
                }
                let waiting = access::pending_admission(channel, &route.project_id);
                if !waiting.is_empty() {
                    println!(
                        "  waiting for the master to admit: {} (ferry access admit {})",
                        waiting.join(", "),
                        route.project_id
                    );
                }
            }
        }
        AccessCommand::Admit {
            project,
            agents,
            all,
        } => {
            let route = access_route(&project)?;
            let waiting = access::pending_admission(&route.communications, &route.project_id);
            if agents.is_empty() && !all {
                if waiting.is_empty() {
                    println!("nobody is waiting for admission on {project}");
                } else {
                    println!("waiting for admission on {project}: {}", waiting.join(", "));
                    println!("admit by name, or all of them with --all");
                }
                return Ok(());
            }
            let names = if all { waiting } else { agents };
            let Some(master) = ferryman_channel::master::read_master(&route)?.map(|d| d.master)
            else {
                bail!("{project} has no master yet; claim it with 'ferry root master'");
            };
            let identity = signing_identity(&route, &master)?;
            let done = access::admit(&route, &identity, &names)?;
            println!("admitted as Members on {project}: {}", done.join(", "));
        }
        AccessCommand::Set {
            project,
            agent,
            level,
        } => {
            let level = access::Level::parse(&level)?;
            let route = access_route(&project)?;
            let Some(master) = ferryman_channel::master::read_master(&route)?.map(|d| d.master)
            else {
                bail!(
                    "{} has no master yet; claim it with 'ferry root master'",
                    route.project_id
                );
            };
            let identity = signing_identity(&route, &master)?;
            let grant = access::set_level(&route, &identity, &agent, level)?;
            println!(
                "{} is now a {} in {} (signed by {master})",
                grant.agent,
                level.as_str(),
                route.project_id
            );
            // On the agent's own machine the grant also shapes Syncthing: a Worker's
            // channel folder becomes receive-only, so it hears the fleet and sends nothing
            // back through it. Every other machine refuses the Worker's channel writes
            // regardless, so this is the second lock, not the only one.
            let local = ferryman_ops::agent::AgentConfig::load(&route.attachment)
                .ok()
                .map(|config| config.agent);
            if local.is_some_and(|name| {
                ferryman_channel::canonical_agent_name(&name)
                    == ferryman_channel::canonical_agent_name(&agent)
            }) {
                let worker = level == access::Level::Worker;
                match ferryman_channel::syncthing_set_folder_type(&route.shared_remote, worker) {
                    Ok(true) => println!(
                        "  Syncthing folder {} is now {}",
                        route.shared_remote,
                        if worker {
                            "receive-only"
                        } else {
                            "send and receive"
                        }
                    ),
                    Ok(false) => println!(
                        "  Syncthing is not running or does not sync {}; nothing to change there",
                        route.shared_remote
                    ),
                    Err(error) => {
                        println!("  could not change the Syncthing folder type: {error:#}")
                    }
                }
                if worker {
                    let moved = access::sweep_worker_writes(&route, &agent);
                    if !moved.is_empty() {
                        println!(
                            "  moved {} file(s) this machine had written into the channel to its \
                             hand-ins folder",
                            moved.len()
                        );
                    }
                }
            }
        }
    }
    Ok(())
}
async fn team_command(command: TeamCommand) -> Result<()> {
    use ferryman_channel::invite;
    let here = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };
    match command {
        TeamCommand::Approve {
            workspace,
            name,
            role,
            all,
            key,
            as_master,
        } => {
            if all {
                return team_approve_all(&name, role, as_master, key);
            }
            let route = here(workspace)?;
            let roster = ferryman_channel::read_agent_roster(&route.communications)?;
            let Some(agent) = roster.iter().find(|a| a.name.eq_ignore_ascii_case(&name)) else {
                bail!(
                    "{name} is not on {}'s roster yet; it joins first, then it can be approved",
                    route.project_id
                );
            };
            let Some(public_key) = agent.public_key.clone().filter(|key| !key.is_empty()) else {
                bail!("{name} has not come online yet, so there is no key to approve");
            };
            let role = role.unwrap_or_else(|| agent.role.clone());
            let Some(master) = ferryman_channel::master::read_master(&route)?.map(|d| d.master)
            else {
                bail!(
                    "{} has no master yet; claim it with 'ferry root master'",
                    route.project_id
                );
            };
            let identity = signing_identity(&route, &master)?;
            let grant = ferryman_channel::master::grant_member(
                &route,
                &identity,
                &agent.name,
                &public_key,
                vec![route.project_id.clone()],
                vec![role.clone()],
                Vec::new(),
            )?;
            println!(
                "{} may now work in {} as {role} (signed by {master})",
                grant.grantee, route.project_id
            );
            if role.eq_ignore_ascii_case("worker") {
                println!(
                    "  A worker needs no approval from 0.5.15 on; this one helps machines \
                     still on an older version."
                );
            }
        }
        TeamCommand::Invite {
            action:
                InviteAction::Create {
                    workspace,
                    as_identity,
                    machine,
                    name,
                    agent,
                    roles,
                    expires_days,
                    access,
                    signer,
                },
        } => {
            let route = here(workspace)?;
            let signer_name = match (&as_identity, signer) {
                // --as-identity says who is signing AND who owns what joins; asking
                // for it twice, in two flags that could disagree, helps nobody.
                (Some(identity), _) => identity.clone(),
                (None, Some(s)) => s,
                (None, None) => ferryman_ops::identity::resolve(None, &route.attachment)?,
            };
            let identity = signing_identity(&route, &signer_name)?;
            let device = ferryman_channel::syncthing_my_id().context(
                "the inviter's Syncthing must be running so the code can carry its device id",
            )?;

            if let Some(owner) = as_identity {
                if name.is_some() || agent.is_some() || roles.is_some() {
                    bail!(
                        "--as-identity adds a machine under your own access; it has no name, agent or roles of its own"
                    );
                }
                let Some(machine) = machine else {
                    bail!(
                        "say which machine this is for: --machine laptop (it joins as {})",
                        invite::machine_name(&owner, "laptop")
                    );
                };
                let (invite, code) = invite::create_for_identity(
                    &route,
                    &identity,
                    &machine,
                    chrono::Duration::days(expires_days.max(1)),
                    &device,
                )?;
                let joined_as = invite.operator.as_deref().unwrap_or(&machine);
                println!("adding {joined_as} to {}", route.project_id);
                println!("  inherits    everything {owner} can do here, and nothing else");
                println!("  master      not needed; nothing new is granted");
                println!(
                    "  expires     {}",
                    invite.expires_at.format("%Y-%m-%d %H:%M UTC")
                );
                println!();
                println!("Run this on {machine}:");
                println!();
                println!("  ferry team invite accept {code}");
                println!();
                println!("Then, back here, once it has synced:  ferry team pending --as {owner}");
                return Ok(());
            }
            if machine.is_some() {
                bail!("--machine only means something with --as-identity");
            }

            let roles: Vec<String> = roles
                .unwrap_or_default()
                .split(',')
                .map(str::trim)
                .filter(|r| !r.is_empty())
                .map(str::to_string)
                .collect();
            // clap requires --access here; the error is for a caller that skipped clap.
            let Some(access) = access else {
                bail!("say how long their access lasts: --access <DAYS|forever>");
            };
            let access_days = match access {
                AccessLength::Days(days) => Some(days),
                AccessLength::Forever => None,
            };
            let (invite, code) = invite::create(
                &route,
                &identity,
                name.as_deref(),
                agent.as_deref(),
                roles,
                access_days,
                chrono::Duration::days(expires_days.max(1)),
                &device,
            )?;
            println!(
                "invited {} to {}",
                invite
                    .operator
                    .as_deref()
                    .unwrap_or("someone (they pick their name)"),
                route.project_id
            );
            if let Some(agent) = &invite.agent {
                println!("  with agent {agent}");
            }
            println!(
                "  code valid until {}",
                invite.expires_at.format("%Y-%m-%d %H:%M UTC")
            );
            match invite.access_days {
                Some(days) => println!(
                    "  access: {days} days once they join (you are asked about renewing a few days before it ends)"
                ),
                None => println!("  access: no expiry"),
            }
            println!();
            println!("Send them this. It is not a secret, but it is one-use.");
            println!();
            println!("  Windows (PowerShell):");
            println!(
                "    irm {} | iex; ferry-join {code}",
                ferryman_channel::product::JOIN_PS1_URL
            );
            println!("  macOS / Linux:");
            println!(
                "    curl -fsSL {} | sh -s -- {code}",
                ferryman_channel::product::JOIN_SH_URL
            );
            println!();
            println!("  Or, with ferry already installed:  ferry team invite accept {code}");
        }
        TeamCommand::Invite {
            action: InviteAction::Accept { code, into, email },
        } => accept_invite(&code, into, email).await?,
        TeamCommand::Invite {
            action: InviteAction::List { workspace },
        } => {
            let route = here(workspace)?;
            let now = chrono::Utc::now();
            let invites = invite::list(&route)?;
            if invites.is_empty() {
                println!("no invitations on {}", route.project_id);
            }
            for (invite, check) in invites {
                let state = if invite.granted_at.is_some() {
                    "granted"
                } else if invite.accepted_device.is_some() {
                    "device paired, waiting for keys"
                } else if !invite::is_open(&invite, now) {
                    "expired"
                } else {
                    "waiting for them"
                };
                let who = invite::read_acceptance(&route, &invite.id)
                    .ok()
                    .flatten()
                    .map(|a| a.operator)
                    .or_else(|| invite.operator.clone())
                    .unwrap_or_else(|| "(anyone)".to_string());
                println!(
                    "{}  {:<14} {:<30} {}  [{check:?}]",
                    invite.id,
                    who,
                    state,
                    invite.agent.as_deref().unwrap_or("-")
                );
            }
        }
        TeamCommand::Claim { workspace, name } => {
            let route = here(workspace)?;
            use ferryman_channel::invite::NameCheck;
            match invite::claim_name(&route, &name)? {
                NameCheck::Free => {
                    // The placeholder agent becomes this person's: <name>-<machine>, a
                    // fresh key registered under it, agent.toml pointed at it, and the
                    // placeholder dropped from this copy before it can matter.
                    if let Some(code) = invite::read_pending_code(&route) {
                        let host = ferryman_ops::identity::machine_name()
                            .unwrap_or_else(|_| "machine".into())
                            .to_lowercase();
                        let agent_name = format!("{name}-{host}");
                        let placeholder = format!("guest-{}", code.id);
                        let identity = ferryman_channel::AgentIdentity::load_or_create(
                            &agent_name,
                            &route.attachment,
                        )?;
                        ferryman_channel::register_agent_key(
                            &route,
                            &ferryman_channel::AgentRoute {
                                name: agent_name.clone(),
                                role: "worker".into(),
                                capabilities: vec!["messages.receive".into()],
                                public_key: None,
                                encryption_key: None,
                            },
                            &identity,
                        )?;
                        let toml_path = route.attachment.join("agent.toml");
                        if let Ok(text) = std::fs::read_to_string(&toml_path) {
                            let rewritten: Vec<String> = text
                                .lines()
                                .map(|l| {
                                    if l.trim_start().starts_with("agent =") {
                                        format!("agent = \"{agent_name}\"")
                                    } else {
                                        l.to_string()
                                    }
                                })
                                .collect();
                            std::fs::write(&toml_path, rewritten.join("\n") + "\n")?;
                        }
                        let _ = std::fs::remove_file(
                            route
                                .communications
                                .join("agents")
                                .join(format!("{placeholder}.json")),
                        );
                        let _ = std::fs::remove_file(
                            route
                                .attachment
                                .join("keys")
                                .join(format!("{placeholder}.key")),
                        );
                        let mut code = code;
                        code.agent = Some(agent_name.clone());
                        invite::save_pending_code(&route, &code)?;
                        println!(
                            "free: {name} is yours on {}; your agent here is {agent_name}.",
                            route.project_id
                        );
                    } else {
                        println!("free: {name} is yours on {}.", route.project_id);
                    }
                    println!("It is filled in when you open the dashboard.");
                }
                NameCheck::Taken => {
                    println!(
                        "taken: someone on {} already holds {name}. Pick another.",
                        route.project_id
                    );
                    std::process::exit(2);
                }
                NameCheck::Reserved => {
                    println!(
                        "reserved: {name} is held for someone else on {}. Pick another.",
                        route.project_id
                    );
                    std::process::exit(2);
                }
                NameCheck::NotSyncedYet => {
                    println!(
                        "not yet: the project has not arrived on this machine, so no name can be checked. \
                         The inviter's Ferryman has to be open to let this device in; try again in a minute."
                    );
                    std::process::exit(3);
                }
            }
        }
        TeamCommand::Revoke {
            workspace,
            name,
            reason,
            signer,
            all,
        } => {
            if all {
                return team_revoke_all(&name, &reason, signer);
            }
            let route = here(workspace)?;
            let signer_name = match signer {
                Some(s) => s,
                None => ferryman_ops::identity::resolve(None, &route.attachment)?,
            };
            let identity = signing_identity(&route, &signer_name)?;
            // The master ends anyone on the project. Everybody else ends their own
            // machines and agents, and can do it from any of them.
            let signed_in_as_master = ferryman_channel::master::read_master(&route)?
                .is_some_and(|d| d.master.eq_ignore_ascii_case(identity.name()));
            if signed_in_as_master {
                ferryman_channel::master::revoke_member(&route, &identity, &name, &reason)?;
            } else {
                ferryman_channel::owner::revoke_machine(&route, &identity, &name, &reason)?;
            }
            let devices: Vec<String> = invite::list(&route)?
                .into_iter()
                .filter(|(i, _)| {
                    i.operator
                        .as_deref()
                        .is_some_and(|o| o.eq_ignore_ascii_case(&name))
                        || invite::read_acceptance(&route, &i.id)
                            .ok()
                            .flatten()
                            .is_some_and(|a| a.operator.eq_ignore_ascii_case(&name))
                })
                .filter_map(|(i, _)| i.accepted_device)
                .collect();
            if !devices.is_empty() {
                ferryman_channel::syncthing_unshare_folder(&route, &devices)?;
                println!("folder unshared from {} device(s)", devices.len());
            }
            println!("revoked {name} on {}: {reason}", route.project_id);
            println!(
                "note: what already synced is on their disk; rotate any secret sealed to them"
            );
        }
        TeamCommand::Delegate {
            name,
            scopes,
            expires_days,
            project,
            workspace,
        } => {
            let all = project.is_none() && workspace.is_none();
            let expires_at =
                expires_days.map(|days| chrono::Utc::now() + chrono::Duration::days(days));
            let mut me: Option<String> = None;
            let mut done = 0;
            for (project, channel, attachment) in
                mastered_targets(project.as_ref(), workspace.as_ref())?
            {
                let signed = mastered_signer(&channel, &attachment, me.as_deref()).and_then(
                    |(master, identity)| {
                        me.get_or_insert(master);
                        ferryman_channel::delegation::grant(
                            &channel, &project, &identity, &name, &scopes, expires_at,
                        )
                    },
                );
                match signed {
                    Ok(delegation) => {
                        done += 1;
                        println!(
                            "  {project}: {} may act for {} ({})",
                            delegation.delegate,
                            delegation.principal,
                            delegation.scopes.join(", ")
                        );
                    }
                    Err(error) if all => println!("  {project}: skipped - {error:#}"),
                    Err(error) => return Err(error),
                }
            }
            println!(
                "{name} delegated in {done} project(s){}",
                expires_at.map_or_else(String::new, |at| format!(
                    ", until {}",
                    at.format("%Y-%m-%d")
                ))
            );
        }
        TeamCommand::Undelegate {
            name,
            project,
            workspace,
            reason,
        } => {
            let all = project.is_none() && workspace.is_none();
            let mut me: Option<String> = None;
            let mut done = 0;
            for (project, channel, attachment) in
                mastered_targets(project.as_ref(), workspace.as_ref())?
            {
                if all && ferryman_channel::delegation::read(&channel, &name).is_none() {
                    continue;
                }
                let revoked = mastered_signer(&channel, &attachment, me.as_deref()).and_then(
                    |(master, identity)| {
                        me.get_or_insert(master);
                        ferryman_channel::delegation::revoke(
                            &channel, &project, &identity, &name, &reason,
                        )
                    },
                );
                match revoked {
                    Ok(true) => {
                        done += 1;
                        println!("  {project}: {name} no longer acts for anyone");
                    }
                    Ok(false) => println!("  {project}: {name} held no delegation"),
                    Err(error) if all => println!("  {project}: skipped - {error:#}"),
                    Err(error) => return Err(error),
                }
            }
            println!("{name} revoked in {done} project(s)");
        }
        TeamCommand::Delegations { json } => {
            let now = chrono::Utc::now();
            let mut rows = Vec::new();
            for (project, channel, _) in mastered_targets(None, None)? {
                for (delegation, standing) in
                    ferryman_channel::delegation::list(&channel, &project, now)
                {
                    rows.push(json!({
                        "project": project,
                        "delegate": delegation.delegate,
                        "principal": delegation.principal,
                        "scopes": delegation.scopes,
                        "issued_at": delegation.issued_at,
                        "expires_at": delegation.expires_at,
                        "standing": standing.describe(),
                    }));
                }
            }
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if rows.is_empty() {
                println!("no delegations; make one with 'ferry team delegate <agent>'");
            } else {
                for row in &rows {
                    println!(
                        "{:<22} {:<22} for {:<10} {:<22} {}",
                        row["project"].as_str().unwrap_or_default(),
                        row["delegate"].as_str().unwrap_or_default(),
                        row["principal"].as_str().unwrap_or_default(),
                        row["scopes"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .filter_map(Value::as_str)
                            .collect::<Vec<_>>()
                            .join(","),
                        row["standing"].as_str().unwrap_or_default()
                    );
                }
            }
        }
        TeamCommand::Anchor { action } => anchor_command(action).await?,
        TeamCommand::Pending { workspace, signer } => {
            let route = here(workspace)?;
            let settled = invite::settle_pending(&route)?;
            for (id, device) in &settled.paired {
                println!("paired {device} for invite {id} and shared the folder");
            }
            for (_, accept) in &settled.ready_to_grant {
                let fingerprint = ferryman_channel::read_agent_roster(&route.communications)
                    .unwrap_or_default()
                    .into_iter()
                    .find(|a| a.name.eq_ignore_ascii_case(&accept.operator))
                    .and_then(|a| a.public_key)
                    .map(|key| ferryman_channel::key_fingerprint(&key))
                    .unwrap_or_else(|| "not synced yet".to_string());
                println!(
                    "{} has joined (key {fingerprint}); open the dashboard as the master to sign \
                     their access",
                    accept.operator
                );
            }
            // Machines joining under an existing identity finish here rather than in
            // the dashboard, because the key that has to sign is the owner's and this
            // is the machine the owner is standing at.
            for (invite, accept) in &settled.ready_to_attest {
                let Some(owner) = invite.owner.as_deref() else {
                    continue;
                };
                if signer
                    .as_deref()
                    .is_some_and(|s| !s.eq_ignore_ascii_case(owner))
                {
                    println!(
                        "{} is waiting for {owner} to claim it: ferry team pending --as {owner}",
                        accept.operator
                    );
                    continue;
                }
                let identity = match signing_identity(&route, owner) {
                    Ok(identity) => identity,
                    Err(err) => {
                        println!(
                            "{} is waiting for {owner} to claim it, and {owner}'s key is not usable here: {err:#}",
                            accept.operator
                        );
                        continue;
                    }
                };
                let key = ferryman_channel::read_agent_roster(&route.communications)?
                    .into_iter()
                    .find(|a| a.name.eq_ignore_ascii_case(&accept.operator))
                    .and_then(|a| a.public_key);
                let Some(key) = key else {
                    println!("{}'s key has not synced here yet", accept.operator);
                    continue;
                };
                ferryman_channel::owner::attest_owner(&route, &identity, &accept.operator, &key)?;
                invite::mark_granted(&route, &invite.id)?;
                let _ = ferryman_channel::ledger::append_ledger_entry(
                    &route,
                    &identity,
                    "own",
                    identity.name(),
                    &format!(
                        "{} claimed {} as their machine on {}; it inherits their access",
                        owner, accept.operator, route.project_id
                    ),
                    None,
                );
                println!(
                    "{} is yours now and inherits your access on {}",
                    accept.operator, route.project_id
                );
            }
            if settled.paired.is_empty()
                && settled.ready_to_grant.is_empty()
                && settled.ready_to_attest.is_empty()
            {
                println!("nothing waiting");
            }
        }
    }
    Ok(())
}

/// Stop sharing the channel with the devices of people whose timed access has run out.
///
/// The iroh lane turns a lapsed person away by itself (the revocation check it already runs
/// counts a lapse). Syncthing does not look: the device stays trusted and the folder shared
/// until somebody unshares it. This is that somebody, and it needs no key - the end date is
/// in the person's signed grant. It asks Syncthing which devices still have the folder
/// first, so a device already unshared is not written again on every pass.
fn unshare_lapsed_devices(route: &ferryman_channel::ProjectRoute, report: &impl Progress) {
    let now = chrono::Utc::now();
    let lapsed = ferryman_channel::invite::lapsed_devices(route, now);
    if lapsed.is_empty() {
        return;
    }
    let Ok(shared) = ferryman_channel::syncthing_folder_device_ids(route) else {
        return;
    };
    let still: Vec<(String, String)> = lapsed
        .into_iter()
        .filter(|(_, device)| shared.contains(device))
        .collect();
    if still.is_empty() {
        return;
    }
    let devices: Vec<String> = still.iter().map(|(_, device)| device.clone()).collect();
    if let Err(error) = ferryman_channel::syncthing_unshare_folder(route, &devices) {
        report.warn(&format!(
            "{}: could not unshare the folder from {} lapsed device(s): {error:#}",
            route.project_id,
            devices.len()
        ));
        return;
    }
    // The roster as the channel has it now: the route's may be older than a grant.
    let mut live = route.clone();
    if let Ok(agents) = ferryman_channel::read_agent_roster(&route.communications) {
        live.agents = agents;
    }
    let people: std::collections::BTreeSet<&str> =
        still.iter().map(|(person, _)| person.as_str()).collect();
    for person in people {
        let count = still.iter().filter(|(who, _)| who == person).count();
        let ended = ferryman_channel::master::access_end_of(&live, person).map_or_else(
            || "its date".to_string(),
            |at| at.format("%Y-%m-%d").to_string(),
        );
        report.info(&format!(
            "{}: access for {person} ended on {ended}: folder unshared from {count} device(s)",
            route.project_id
        ));
    }
}

/// Claiming a git account, checking a claim, and reporting where one stands.
///
/// The only place in Ferryman that asks a git provider anything about ownership. It
/// asks unauthenticated wherever it can, because `<login>.keys` being public is what
/// lets every member of a project watch its master rather than only the master's own
/// machine.
async fn anchor_command(action: AnchorAction) -> Result<()> {
    use ferryman_channel::anchor;
    let here = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };
    match action {
        AnchorAction::Claim {
            workspace,
            account,
            signer,
            ssh_key,
        } => {
            let route = here(workspace)?;
            let signer_name = match signer {
                Some(name) => name,
                None => ferryman_ops::identity::resolve(None, &route.attachment)?,
            };
            let identity = signing_identity(&route, &signer_name)?;

            // The account this project's own remote points at. Asking for it was the
            // wrong default: the repository already says whose it is.
            let account = match account.or_else(|| anchor::remote_owner(&route.git_remote)) {
                Some(account) => account,
                None => {
                    bail!("this project has no git remote to read an account from; pass --account")
                }
            };
            let facts = match gitanchor::fetch_account(&account).await? {
                Ok(facts) => facts,
                Err(gitanchor::NotChecked(why)) => bail!("cannot claim {account}: {why}"),
            };
            println!("{} is account {}", facts.login, facts.account_id);

            // Find the key ourselves. A machine that already holds a key this account
            // publishes needs no instructions and no flag - that IS the proof, sitting
            // there. Asking for it was the reason this felt like paperwork.
            let key = match ssh_key {
                Some(key) => key,
                None => match gitanchor::proving_key(&facts) {
                    Some((path, _)) => {
                        println!("  proving key {}", path.display());
                        path
                    }
                    None => bail!(
                        "nothing on this machine matches a key {} publishes.\n\
                         Add one at https://github.com/settings/keys as a SIGNING key - it \
                         grants no access, it only proves the account is yours:\n  {}",
                        facts.login,
                        gitanchor::local_signing_keys().first().map_or_else(
                            || "ssh-keygen -t ed25519 -C ferryman-anchor".to_string(),
                            |(_, line)| line.clone()
                        )
                    ),
                },
            };
            let payload =
                anchor::ssh_payload("github", facts.account_id, &identity.public_key_hex());
            let armoured = gitanchor::sign_with_ssh(&payload, &key, &route.attachment.join("tmp"))?;

            // Which published key actually signed it. The record has to carry that one,
            // and a key that is not on the account proves nothing about the account.
            let signing_key = anchor::signing_key_of(&armoured)
                .context("ssh-keygen produced a signature this cannot read")?;
            let Some(published) = facts
                .published_keys
                .iter()
                .find(|line| anchor::parse_public_key(line) == Some(signing_key))
            else {
                bail!(
                    "the key at {} is not published on {}, so it proves nothing about that \
                     account. Add it to the account, or sign with one that is already there.",
                    key.display(),
                    facts.login
                );
            };

            let mut claim = anchor::GitAnchor {
                provider: "github".into(),
                account_id: facts.account_id,
                login: facts.login.clone(),
                account_type: anchor::AccountType::User,
                ferryman_key: identity.public_key_hex(),
                ssh_key: published.clone(),
                ssh_signature: armoured,
                claimed_at: chrono::Utc::now(),
                evidence_url: format!(
                    "https://api.github.com/users/{}/ssh_signing_keys",
                    facts.login
                ),
                evidence_read_at: chrono::Utc::now(),
                signed_by: None,
                signature: None,
            };
            anchor::sign_anchor(&mut claim, &identity)?;
            anchor::publish(&route, &claim)?;

            println!("claimed by {}", identity.name());
            println!("  account     {} ({})", facts.login, facts.account_id);
            println!("  proven with the key already published there");
            println!("  verifies offline from now on; nothing re-asks github to use it");

            // Once, not once per project. Every project on this machine whose remote
            // this account owns learns about it now, and anything enabled later picks
            // it up on the next sync.
            spread_claims(&[claim]);
        }
        AnchorAction::Sync { signer } => {
            let Some(root) = ferryman_channel::ferry::find_root() else {
                bail!("no ferry root here, so there are no projects to spread a claim across");
            };
            let signer_name = match signer {
                Some(name) => name,
                None => ferryman_ops::identity::resolve(None, &root.path)?,
            };
            let held = anchor::held_by(&root, &signer_name);
            if held.is_empty() {
                println!("{signer_name} has claimed no git account on any project here");
                return Ok(());
            }
            for claim in &held {
                println!("{signer_name} holds {} {}", claim.provider, claim.login);
            }
            spread_claims(&held);
        }
        AnchorAction::Check {
            workspace,
            master,
            signer,
        } => {
            let route = here(workspace)?;
            let master = match master {
                Some(name) => name,
                None => match ferryman_channel::master::read_master(&route)? {
                    Some(declaration) => declaration.master,
                    None => bail!("this project has no master, so there is no anchor to check"),
                },
            };
            let signer_name = match signer {
                Some(name) => name,
                None => ferryman_ops::identity::resolve(None, &route.attachment)?,
            };
            let observer = signing_identity(&route, &signer_name)?;

            let Some(claim) = anchor::claim_for_project(&route, &master)? else {
                println!("{master} has claimed no account that owns this project's repository");
                return Ok(());
            };
            let dotenv = gitanchor::read_dotenv(&route.workspace);

            // The anchor question first, because it needs no credential and anyone can
            // corroborate it.
            let mut verdict = None;
            match gitanchor::fetch_account(&claim.login).await? {
                Ok(facts) => verdict = Some(anchor::judge_account(&claim, &facts)),
                Err(gitanchor::NotChecked(why)) => println!("not checked: {why}"),
            }

            // Then ownership, which is the one an acquisition actually trips.
            if let Some((owner, name)) = gitanchor::remote_repository(&route.git_remote) {
                let token = gitanchor::token_for(&claim.login, &dotenv);
                match gitanchor::fetch_repository(&owner, &name, token.as_deref()).await? {
                    Ok(facts) => {
                        let owned = anchor::judge_repository(&claim, &facts);
                        // A contradiction from either question is a contradiction.
                        if owned.0 == anchor::Outcome::Contradicted || verdict.is_none() {
                            verdict = Some(owned);
                        }
                    }
                    Err(gitanchor::NotChecked(why)) => println!("not checked: {why}"),
                }
            }

            match verdict {
                Some((outcome, detail)) => {
                    anchor::record(
                        &route,
                        &observer,
                        &master,
                        claim.account_id,
                        outcome,
                        &detail,
                    )?;
                    println!("{outcome:?}: {detail}");
                }
                None => println!(
                    "nothing recorded - being unable to reach github is not evidence about anybody"
                ),
            }
            print_standing(&route, &master)?;
        }
        AnchorAction::Status { workspace } => {
            let route = here(workspace)?;
            let Some(declaration) = ferryman_channel::master::read_master(&route)? else {
                println!("this project has no master");
                return Ok(());
            };
            let held = anchor::claims(&route, &declaration.master)?;
            if held.is_empty() {
                println!("{} has claimed no git account here", declaration.master);
            }
            for claim in &held {
                println!(
                    "{} claims {} {} ({})",
                    declaration.master, claim.provider, claim.login, claim.account_id
                );
            }
            if let Some(claim) = anchor::claim_for_project(&route, &declaration.master)? {
                println!("this project answers to {}", claim.login);
            }
            print_standing(&route, &declaration.master)?;
        }
    }
    Ok(())
}

/// Keeping anchors current without anybody present.
///
/// # What a loop may and may not do here
///
/// The loop holds this machine's key, not a person's. A machine key sits in plaintext
/// because nobody is there at 3am; an operator's is sealed under their password
/// because they are a person and there IS someone there. `refuse_person_as_machine`
/// exists because blurring those two once put a whole fleet at a password prompt all
/// night.
///
/// So this does the two things that need no password, and they are most of it:
///
/// - **Spreading** copies claims that are already signed into projects that do not yet
///   have them. No key is involved at all, so a project enabled or synced since the
///   last pass picks its master's anchor up on its own.
/// - **Checking** signs an OBSERVATION, and an observation is the machine's own - it
///   says what this machine saw, under this machine's name, which is exactly what it
///   is entitled to say.
///
/// Making the first claim is the one thing left for a person, because it binds THEIR
/// key and only their password opens it. The dashboard does that, holding the key they
/// already unlocked to sign in.
async fn anchor_maintenance<Config>(
    served: &[(ferryman_channel::ProjectRoute, Config)],
    report: &impl ferryman_ops::Progress,
) {
    use ferryman_channel::anchor;

    // Spreading first, and it is local and cheap. Whoever's claims are already here go
    // to every project on this machine that the account owns.
    if let Some(root) = ferryman_channel::ferry::find_root() {
        let mut spread_for: Vec<String> = Vec::new();
        for (route, _) in served {
            if let Ok(Some(declaration)) = ferryman_channel::master::read_master(route)
                && !spread_for.contains(&declaration.master)
            {
                spread_for.push(declaration.master);
            }
        }
        for master in spread_for {
            let held = anchor::held_by(&root, &master);
            if held.is_empty() {
                continue;
            }
            for (project, outcome) in anchor::spread(&root, &held) {
                if outcome == anchor::Spread::Published {
                    report.info(&format!("{project}: picked up {master}'s git anchor"));
                }
            }
        }
    }

    for (route, _) in served {
        let Ok(Some(declaration)) = ferryman_channel::master::read_master(route) else {
            continue;
        };
        let Ok(Some(claim)) = anchor::claim_for_project(route, &declaration.master) else {
            continue;
        };
        let Ok(observer_name) = ferryman_ops::identity::resolve(None, &route.attachment) else {
            continue;
        };
        if !due_for_a_check(route, &declaration.master, &observer_name) {
            continue;
        }
        let Ok(Some(observer)) = sign_as(route, &observer_name) else {
            continue;
        };

        let mut verdict = None;
        if let Ok(Ok(facts)) = gitanchor::fetch_account(&claim.login).await {
            verdict = Some(anchor::judge_account(&claim, &facts));
        }
        if let Some((owner, name)) = gitanchor::remote_repository(&route.git_remote) {
            let dotenv = gitanchor::read_dotenv(&route.workspace);
            let token = gitanchor::token_for(&claim.login, &dotenv);
            if let Ok(Ok(facts)) =
                gitanchor::fetch_repository(&owner, &name, token.as_deref()).await
            {
                let owned = anchor::judge_repository(&claim, &facts);
                if owned.0 == anchor::Outcome::Contradicted || verdict.is_none() {
                    verdict = Some(owned);
                }
            }
        }

        // No verdict means the provider could not be reached, and that is not evidence
        // about anybody. Nothing is written and nothing is said: a fleet that is offline
        // would otherwise log this on every pass forever.
        let Some((outcome, detail)) = verdict else {
            continue;
        };
        if anchor::record(
            route,
            &observer,
            &declaration.master,
            claim.account_id,
            outcome,
            &detail,
        )
        .is_ok()
            && outcome == anchor::Outcome::Contradicted
        {
            report.warn(&format!(
                "{}: {}'s git anchor does not verify - {detail}",
                route.project_id, declaration.master
            ));
        }
    }
}

/// Whether this machine's last look was long enough ago to look again.
///
/// Days, and never the same gap twice. A fixed schedule is a window an attacker can
/// work around, and a fleet on a fixed schedule hits the provider's rate limit all at
/// once. The jitter is derived from the machine's own name so two machines do not
/// drift into step with each other.
fn due_for_a_check(route: &ferryman_channel::ProjectRoute, master: &str, observer: &str) -> bool {
    use ferryman_channel::anchor;
    let Ok(seen) = anchor::observations(route, master) else {
        return true;
    };
    let Some(mine) = seen.iter().rfind(|observation| {
        observation
            .signed_by
            .as_deref()
            .is_some_and(|who| who.eq_ignore_ascii_case(observer))
    }) else {
        return true;
    };
    // 3 to 11 days, spread by name so a fleet does not stampede.
    let spread = i64::from(
        observer
            .bytes()
            .fold(0u32, |sum, byte| sum.wrapping_add(u32::from(byte)))
            % 8,
    );
    chrono::Utc::now() - mine.observed_at >= chrono::Duration::days(3 + spread)
}

/// Spread claims across every project in this machine's ferry root, and say what
/// happened to each. Quiet about the ordinary cases; a project that could not verify
/// the claim is the one worth naming.
fn spread_claims(held: &[ferryman_channel::anchor::GitAnchor]) {
    use ferryman_channel::anchor::Spread;
    let Some(root) = ferryman_channel::ferry::find_root() else {
        return;
    };
    let mut published = 0;
    let mut already = 0;
    for (project, outcome) in ferryman_channel::anchor::spread(&root, held) {
        match outcome {
            Spread::Published => {
                published += 1;
                println!("  {project}: claim published");
            }
            Spread::AlreadyThere => already += 1,
            Spread::NotVerifiable => println!(
                "  {project}: owned by a claimed account, but this identity is not on its \
                 roster - register there first and run `ferry team anchor sync`"
            ),
            // Somebody else's repository, or a project with nothing to write to.
            // Neither is a problem and neither is worth a line.
            Spread::NotOurs { .. } | Spread::NoProject => {}
        }
    }
    if published == 0 && already > 0 {
        println!("  every project that this account owns already had it");
    }
}

fn print_standing(route: &ferryman_channel::ProjectRoute, master: &str) -> Result<()> {
    use ferryman_channel::anchor::Standing;
    match ferryman_channel::anchor::standing(route, master)? {
        Standing::NotChecked => {
            println!("standing    not checked (which means nothing either way)")
        }
        Standing::Verified => println!("standing    verified"),
        Standing::Contradicted { since } => println!(
            "standing    contradicted since {} - pauses in {} hours if it keeps disagreeing",
            since.format("%Y-%m-%d %H:%M UTC"),
            (chrono::Duration::hours(ferryman_channel::anchor::PAUSE_AFTER_HOURS)
                - (chrono::Utc::now() - since))
                .num_hours()
                .max(0)
        ),
        Standing::Paused { since } => {
            println!("standing    PAUSED since {}", since.format("%Y-%m-%d"));
            println!("            {master} grants nothing new and issues no new orders here.");
            println!("            Work already in flight finishes; everyone else is unaffected.");
            println!("            Re-publish the key to the account, or transfer the role.");
        }
    }
    Ok(())
}

/// The newcomer's whole join, in order, stopping with a plain reason at the first thing
/// it cannot do. Runs `ferry enable` as a child so its prompts - password, recovery
/// phrase - reach the person exactly as they always have.
async fn accept_invite(code: &str, into: Option<PathBuf>, email: Option<String>) -> Result<()> {
    use ferryman_channel::invite;
    let code = invite::decode_code(code)?;
    match &code.operator {
        Some(name) => println!("joining {} as {}", code.project, name),
        None => println!(
            "joining {} (you pick your name in the browser)",
            code.project
        ),
    }

    // 1. Syncthing, running and ours.
    let health = ferryman_ops::syncthing::start().context("start Syncthing")?;
    println!("  syncthing   running at {}", health.api_base);

    // 2. Announce ourselves under the invite's name and trust the inviter.
    ferryman_channel::syncthing_set_my_name(&invite::handshake_name(&code.id))?;
    if !health.peers.iter().any(|p| p.device_id == code.device) {
        ferryman_channel::syncthing_add_device(&code.device, "inviter")?;
    }
    println!("  inviter     trusted");

    // 3. The project folder on this machine.
    let workspace = match into {
        Some(path) => path,
        None => {
            let home = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                .context("no home directory")?;
            home.join("Ferryman").join(&code.project)
        }
    };
    std::fs::create_dir_all(&workspace)
        .with_context(|| format!("create {}", workspace.display()))?;
    println!("  folder      {}", workspace.display());

    // 4. Enable: channel, keys, folder registered under the invite's folder id and
    //    shared with the inviter's device, and this person's operator identity.
    let email = match email {
        Some(e) => e,
        None => {
            if !std::io::stdin().is_terminal() {
                bail!("pass --email when not at a terminal");
            }
            print!("Your email (for the licence seat count, nothing else): ");
            use std::io::Write;
            std::io::stdout().flush()?;
            let mut line = String::new();
            std::io::stdin().read_line(&mut line)?;
            line.trim().to_string()
        }
    };
    let exe = std::env::current_exe().context("find ferry")?;
    let mut cmd = ferryman_channel::proc::command(exe);
    cmd.arg("enable")
        .arg("--workspace")
        .arg(&workspace)
        .arg("--project")
        .arg(&code.project)
        .arg("--email")
        .arg(&email)
        .arg("--share-with")
        .arg(&code.device)
        .arg("--dashboard")
        .arg("--joining");
    if let Some(operator) = &code.operator {
        cmd.arg("--dashboard-operator").arg(operator);
    }
    match &code.agent {
        Some(agent) => {
            cmd.arg("--agent").arg(agent);
        }
        // No name yet, so no name for the agent either. A placeholder that cannot
        // collide with anyone: the hostname would - the first test joined as "beastly",
        // which was the inviter's own agent. `ferry team claim` replaces it.
        None if code.operator.is_none() => {
            cmd.arg("--agent").arg(format!("guest-{}", code.id));
        }
        None => {}
    }
    let status = cmd.status().context("run ferry enable")?;
    if !status.success() {
        bail!("ferry enable did not finish; fix what it reported and run this again");
    }

    // 5. The acceptance. It names who joined, so it is written when that is known: now,
    //    for a named invite (signed by this machine's agent); otherwise when the person
    //    creates their identity in the browser and picks a name - the code waits for
    //    them in the attachment, private to this machine.
    let route = ferryman_channel::route_for(&workspace)?;
    let my_device = ferryman_channel::syncthing_my_id()?;
    match &code.operator {
        Some(operator) => {
            let agent_name = ferryman_ops::identity::resolve(None, &route.attachment)?;
            let identity = signing_identity(&route, &agent_name)?;
            invite::write_acceptance(
                &route,
                &identity,
                &code,
                &my_device,
                operator,
                code.agent.as_deref(),
            )?;
        }
        None => invite::save_pending_code(&route, &code)?,
    }
    // The device keeps the handshake name until the inviter has acted on it: the
    // synced invite record will say so, and `invite::finish_handshake` renames then.

    println!();
    println!(
        "done. {} will appear on this machine as soon as the inviter's Ferryman",
        code.project
    );
    println!("lets your device in - usually within a minute while theirs is running.");
    println!(
        "Open the dashboard:  ferry dashboard    (in {})",
        workspace.display()
    );
    Ok(())
}

/// Start the managed Syncthing if this machine has one and it is not answering.
/// Best-effort and quiet on success; a person's own Syncthing is never touched.
fn keep_syncthing_up(report: &impl ferryman_ops::Progress) {
    if !ferryman_channel::syncthing_managed_configured()
        || ferryman_ops::syncthing::managed_running()
    {
        return;
    }
    match ferryman_ops::syncthing::start() {
        Ok(health) => report.info(&format!(
            "syncthing was not running; started the managed instance at {}",
            health.api_base
        )),
        Err(err) => report.warn(&format!(
            "syncthing is not running and could not be started: {err}"
        )),
    }
}

/// Watch the channels in `fleet`, until stopped or after one pass.
///
/// The loop `--comms` and `--all-projects` share: one worker lock per channel, a pass
/// over each channel beside the others (they share one `max_parallel`), a process of its own
/// for each walled project, the
/// weekly improvement loop for those that ask for it, and self-update between passes.
///
/// `serving_everywhere` is `--all-projects`: one worker over many projects it did not each
/// choose, so one project it cannot take (another worker holds its lock, its lock file
/// cannot be written) is named and left out rather than stopping the rest, and each pass
/// asks again whether the project is still one it may work in.
/// What an `--all-projects` worker needs to ask, every pass, which projects have become
/// open to it since it started: the root, where its key and `agent.toml` are, and the
/// Before the all-projects worker starts: wait while the folders it works from are not
/// there (a drive that did not mount at boot), saying so plainly once, instead of failing
/// and being restarted over and over. The operator hears of it through `ferry notify`, and
/// again when it is back; every machine's iroh lane also raises it on the peers.
fn wait_for_storage(paths: &[Option<PathBuf>]) {
    let missing = |paths: &[Option<PathBuf>]| -> Option<PathBuf> {
        paths.iter().flatten().find(|path| !path.exists()).cloned()
    };
    let Some(first) = missing(paths) else {
        return;
    };
    let since = std::time::Instant::now();
    let tell = |state: &str, text: String| {
        if let Some(dir) = ferryman_channel::notices::dir() {
            let _ = ferryman_channel::notices::submit(
                &dir,
                &ferryman_channel::notices::Notice {
                    source: "worker".into(),
                    subject: "storage".into(),
                    state: state.into(),
                    level: ferryman_channel::notices::Level::Urgent,
                    text,
                    at: chrono::Utc::now(),
                },
            );
        }
    };
    let machine = ferryman_ops::identity::machine_name().unwrap_or_else(|_| "this machine".into());
    eprintln!(
        "{} is not there (a drive that did not mount?). The worker waits for it and starts when it is back.",
        first.display()
    );
    tell(
        "missing",
        format!(
            "{machine}: {} is missing, so no project can be worked there. Usually a drive that did not mount at boot.",
            first.display()
        ),
    );
    let mut last_said = std::time::Instant::now();
    while let Some(still) = missing(paths) {
        std::thread::sleep(std::time::Duration::from_secs(30));
        if last_said.elapsed() >= std::time::Duration::from_secs(600) {
            eprintln!("still waiting for {}", still.display());
            last_said = std::time::Instant::now();
        }
    }
    let minutes = since.elapsed().as_secs() / 60;
    eprintln!("{} is back after {minutes} min; starting", first.display());
    tell(
        "back",
        format!(
            "{machine}: {} is back after {minutes} min; work resumes.",
            first.display()
        ),
    );
}

/// config it started with (before any project's own rules were laid over it).
struct Reevaluate {
    root: ferryman_channel::ferry::Root,
    home: std::path::PathBuf,
    config: agent::AgentConfig,
}

async fn run_fleet(
    fleet: agent::Fleet,
    watching: &std::path::Path,
    once: bool,
    serving_everywhere: bool,
    iroh: Option<lane::WorkerLane>,
    reevaluate: Option<Reevaluate>,
    report: &ferryman_ops::runlog::Logged<ferryman_ops::Stdout>,
) -> Result<()> {
    // A scheduled-task wrapper written before 0.6.2 does not say it will restart a failing
    // exit. Mark it now, once, so the update that comes later does not leave this worker
    // dead (the restart also recognises the old wrapper without this; see `restart`).
    if cfg!(windows)
        && let Some(root) = ferryman_channel::ferry::find_root()
        && let Ok(true) = ferryman_ops::setup::refresh_worker_wrapper(&root)
    {
        report.info("marked the worker's scheduled-task wrapper so it restarts after an update");
    }
    // One worker per identity per channel. Two under one name resume each other's
    // claims and run the same order twice; see WorkerLock.
    let mut fleet = fleet;
    let mut locks = std::collections::BTreeMap::new();
    let mut contested = Vec::new();
    let mut held_by: Vec<String> = Vec::new();
    let mut taken = Vec::new();
    for (route, config) in std::mem::take(&mut fleet.served) {
        match agent::WorkerLock::take(&route.attachment, &config.agent) {
            Ok(Some(lock)) => {
                locks.insert(route.project_id.clone(), lock);
                taken.push((route, config));
            }
            Ok(None) => {
                let who = agent::WorkerLock::holder(&route.attachment, &config.agent);
                held_by.push(format!("{} held by {who}", route.project_id));
                if serving_everywhere {
                    report.warn(&format!(
                        "  not watching {}: another worker on this machine ({who}) already \
                         holds its lock as the same agent. Two under one identity run the \
                         same order twice",
                        route.project_id
                    ));
                } else {
                    contested.push(format!("{} ({who})", route.project_id));
                }
            }
            Err(error) if serving_everywhere => {
                report.warn(&format!(
                    "  not watching {}: no worker lock ({error:#})",
                    route.project_id
                ));
            }
            Err(error) => return Err(error),
        }
    }
    fleet.served = taken;
    if !serving_everywhere && fleet.served.len() > 1 {
        // Only the all-projects worker gives a walled project a process of its own.
        fleet.served.retain(|(route, _)| {
            let walled = ferryman_channel::wall::walled(route);
            if walled {
                locks.remove(&route.project_id);
                report.warn(&format!(
                    "  not watching {}: it is walled, so it is never worked beside other \
                     projects; run a worker with --workspace for it alone, or --all-projects",
                    route.project_id
                ));
            }
            !walled
        });
    }
    if !contested.is_empty() {
        bail!(
            "another worker on this machine is already watching {} as the same \
             agent. Two workers under one identity resume each other's claims and \
             run the same order twice - stop the other one first.",
            contested.join(", ")
        );
    }
    if fleet.served.is_empty() && !serving_everywhere {
        let n = ferryman_ops::watchdog::note_failed_start("no project could be taken");
        bail!(
            "no project could be taken (failed start {n}): each is held by another worker or              has no lock to take. Held: {}",
            if held_by.is_empty() {
                "none".into()
            } else {
                held_by.join("; ")
            }
        );
    }
    ferryman_ops::watchdog::note_started();
    // While sync works, keep this machine's saved copy of the rescue keys current, so a
    // rescue still works on the day sync does not.
    if let Ok(machine) = ferryman_ops::identity::machine_name() {
        let _ = ferryman_ops::rescue::cache_keys(&machine);
    }
    // Before announcing anything: is each channel the folder Syncthing actually syncs?
    // A worker reading a copy that never leaves the machine claims nothing anyone sent
    // and sends nothing anyone sees, while every reading says healthy. Repair what can
    // be repaired safely (copy, then repoint; Syncthing untouched, nothing deleted) and
    // say loudly what cannot.
    let mut not_synced = Vec::new();
    for (route, _) in &mut fleet.served {
        if let ferryman_ops::syncthing::ChannelSync::Split { syncs } =
            ferryman_ops::syncthing::channel_sync(route)
        {
            match ferryman_ops::syncthing::repoint_channel(
                &route.attachment,
                &route.communications,
                &syncs,
            ) {
                Ok(done) => {
                    report.warn(&format!(
                        "  repaired {}: it was reading {}, which Syncthing does not sync; now \
                         reads {} (copied {} file(s) that had not left this machine)",
                        route.project_id,
                        done.from.display(),
                        done.to.display(),
                        done.copied
                    ));
                    route.communications = done.to;
                }
                Err(error) => {
                    report.warn(&format!(
                        "  NOT SYNCED {}: reads {} but Syncthing syncs {}. Nothing sent to \
                         this machine reaches it and nothing it writes leaves. Could not \
                         repair: {error:#}",
                        route.project_id,
                        route.communications.display(),
                        syncs.display()
                    ));
                    not_synced.push(route.project_id.clone());
                }
            }
        }
    }
    report.info(&format!(
        "worker watching {} channel(s) under {}{}",
        fleet.served.len(),
        watching.display(),
        if not_synced.is_empty() {
            String::new()
        } else {
            format!(
                " - {} NOT SYNCED: {}",
                not_synced.len(),
                not_synced.join(", ")
            )
        }
    ));
    for (route, config) in &fleet.served {
        report.info(&format!(
            "  {} as '{}' running '{}'",
            route.project_id,
            config.agent,
            config
                .engines
                .iter()
                .map(|engine| format!("{} ({})", engine.name, engine.tier.as_str()))
                .collect::<Vec<_>>()
                .join(" > ")
        ));
    }
    // The shortest poll wins. A fleet paced by its slowest channel would leave the
    // one that asked for attention every ten seconds waiting five minutes.
    let poll = fleet
        .served
        .iter()
        .map(|(_, config)| config.poll)
        .min()
        .unwrap_or(std::time::Duration::from_secs(300));
    // Stamp this machine's version on each channel it serves, so the fleet
    // page and doctor can say which machine is behind (item 7 of the
    // onboarding findings). Quiet, idempotent, and never a reason to stop.
    for (route, _) in &fleet.served {
        let _ =
            ferryman_channel::licensing::refresh_device_version(route, env!("CARGO_PKG_VERSION"));
    }
    // After an update nothing is run by a person: the first start on the new version makes
    // the hand-in folders and shares them (ADR 0023).
    prepare_work_folders(fleet.served.iter().map(|(route, _)| route), report);
    // The iroh lane, when this machine has it on: the channels as repaired above, served
    // and synced in the background beside Syncthing for as long as this worker runs.
    let mut live_lane = None;
    let mut last_expiry_pass: Option<std::time::Instant> = None;
    // The email lane, when `[email]` is set and this machine has its key: the fallback for
    // peers the iroh lane cannot reach (ADR 0032). The all-projects worker only.
    let mut mail_lane = match (
        serving_everywhere,
        ferryman_channel::ferry::find_root(),
        &iroh,
    ) {
        (true, Some(root), Some(iroh)) => {
            mail::MailLane::for_worker(&root, iroh.identity().name(), report)
        }
        _ => None,
    };
    // The gpu lane is the machine's, so the all-projects worker keeps it turning.
    let gpu_lane = if serving_everywhere {
        ferryman_channel::ferry::find_root()
            .and_then(|root| ferryman_ops::gpu::GpuConfig::load(&root.path).ok())
            .zip(ferryman_ops::gpu::state_dir())
            .map(|(config, dir)| ferryman_ops::gpu::Gpu::new(dir, config))
    } else {
        None
    };
    // Notices tools hand in for the operator: the all-projects worker delivers them.
    // They go out on their own clock, not between jobs: the loop below can sit in one long
    // job for hours, and on 5 Dec grouchly's alarms waited three hours behind one.
    if serving_everywhere {
        match notify::NoticesPass::for_worker(report) {
            Some(notices) => {
                report.info("notices: delivering every 30 s");
                spawn_notices(notices);
            }
            None => report.warn("notices: no machine state folder, so none are delivered"),
        }
    }
    fn spawn_notices(mut notices: notify::NoticesPass) {
        tokio::spawn(async move {
            // Its warnings go to worker.log: a hidden scheduled task has nobody reading stdout.
            let report = ferryman_ops::runlog::Logged {
                inner: ferryman_ops::Silent,
            };
            loop {
                notices.pass(&report).await;
                tokio::time::sleep(std::time::Duration::from_secs(30)).await;
            }
        });
    }
    // Services, jobs and mounts the operator named in `[health]`: one notice on failure,
    // one on recovery.
    let mut health = if serving_everywhere {
        ferryman_channel::ferry::find_root()
            .and_then(|root| ferryman_ops::health::Health::for_worker(&root.path))
    } else {
        None
    };
    if let Some(iroh) = iroh {
        let mut routes: Vec<ferryman_channel::ProjectRoute> = fleet
            .served
            .iter()
            .map(|(route, _)| route.clone())
            .collect();
        // The fleet's own folder, when this root has one: its channel is carried like any
        // other (ADR 0026). The worker goes on its roster first, so its record can be written.
        if let Some(root) = ferryman_channel::ferry::find_root()
            && ferryman_channel::fleethome::exists(&root)
        {
            fleethome::WorkerPass::enrol_worker(&root, iroh.identity());
            routes.push(ferryman_channel::fleethome::route(&root));
        }
        live_lane = iroh.start(routes, report).await;
    }
    // What was last said about each project that is not open to this worker, so a pass says
    // it again only when the reason changes.
    let mut told = reevaluate
        .as_ref()
        .map(|reevaluate| told_at_startup(reevaluate, &fleet))
        .unwrap_or_default();
    let mut home_pass = fleethome::WorkerPass::default();
    let mut propagation = Propagation::default();
    // Each project's pass runs on its own, so a long job in one never holds up the others.
    let desk = ferryman_ops::desk::Desk::new(
        fleet
            .served
            .iter()
            .map(|(_, config)| config.max_parallel)
            .max()
            .unwrap_or(1),
    );
    let busy = Busy::default();
    let mut lanes = Lanes::default();
    let program = std::env::current_exe().unwrap_or_else(|_| "ferry".into());
    let mut build = build_stamp(&program);
    let mut last_found = build;
    // Why this worker is to stop once what it is running has finished.
    let mut leaving: Option<String> = None;
    loop {
        // The fleet folder (ADR 0026): publish this machine's entries, say what the fleet has
        // said, and act on what the master ordered. Best-effort: it never stops the work.
        {
            let mut engines: Vec<String> = fleet
                .served
                .iter()
                .flat_map(|(_, config)| {
                    config
                        .engines
                        .iter()
                        .map(|engine| format!("{} ({})", engine.name, engine.tier.as_str()))
                })
                .collect();
            engines.sort();
            engines.dedup();
            let projects: Vec<String> = fleet
                .served
                .iter()
                .map(|(route, _)| route.project_id.clone())
                .collect();
            if leaving.is_none()
                && let fleethome::Next::Stop(why) = home_pass.run(&engines, &projects, report).await
            {
                report.info(&format!(
                    "restarting so the next start is fresh, once {} running project(s) finish: {why}",
                    busy.count()
                ));
                leaving = Some(why.to_owned());
            }
        }
        // Keeping a long-running worker current.
        //
        // `keep_current` on startup was not enough, and the gap is the whole
        // problem: these run for weeks under a supervisor and never restart, so
        // the machines doing the most work were the last to get any fix. Checking
        // only at start means "auto-update" that never updates anything.
        //
        // So it checks here too, between passes - rate-limited to once every six
        // hours inside `keep_current`, which costs one API call.
        //
        // And when it does update, this process stops. It has to: the binary on
        // disk is new and this process is still the old code, and nothing else
        // will ever bring it forward. Stopping BETWEEN passes rather than mid-task
        // is what makes that safe - every task in flight has already finished, and
        // a supervisor with `Restart=always` brings it straight back on the new
        // version. Without a supervisor it stays stopped, which is why this says
        // so rather than exiting silently.
        if leaving.is_none() && update::update_and_hand_over().await {
            report.info("updated on disk; restarting on the new version once running work ends");
            leaving = Some("updated on disk".to_owned());
        }
        // The machine's updater put another build in this one's place. It used to wait for an
        // idle moment to stop the worker, and projects side by side hardly leave one.
        let found = build_stamp(&program);
        // Seen the same on two passes, so never a file still being copied.
        let settled = found.is_some() && std::mem::replace(&mut last_found, found) == found;
        if leaving.is_none() && settled && found != build {
            build = found;
            if ferryman_ops::setup::exit_code_is_lost() {
                report.info(
                    "another build was installed; nothing would start this worker again if it \
                     stopped, so it carries on until its task is restarted",
                );
            } else {
                report.info(&format!(
                    "another build was installed; restarting on it once {} running project(s) \
                     finish",
                    busy.count()
                ));
                leaving = Some("another build was installed".to_owned());
            }
        }
        // Nothing new starts while leaving, so this is reached within one job's budget. The
        // lanes finish their own job and exit by themselves.
        if busy.count() == 0
            && let Some(why) = leaving.take()
        {
            if restart::ask() {
                return Ok(());
            }
            report.warn(&format!(
                "not restarting ({why}): either this worker has already restarted {} times in \
                 the last hour or there is nowhere to keep that count, so it carries on",
                restart::MAX_PER_HOUR
            ));
        }

        // The transport is a process too, and one that nothing else supervises
        // when Ferryman runs its own. A worker that keeps polling a folder its
        // Syncthing stopped carrying is alive and useless; better to notice.
        keep_syncthing_up(report);
        for (route, _) in &fleet.served {
            let _ = ferryman_channel::invite::finish_handshake(route);
            match ferryman_channel::invite::settle_pending(route) {
                Ok(settled) => {
                    for (id, device) in settled.paired {
                        report.info(&format!(
                            "{}: let in device {device} for invite {id}",
                            route.project_id
                        ));
                    }
                    for (_, accept) in settled.ready_to_grant {
                        report.info(&format!(
                            "{}: {} has joined and is waiting for the master's grant (open the dashboard)",
                            route.project_id, accept.operator
                        ));
                    }
                    // The loop holds this machine's agent key, not a person's,
                    // so it can say the machine arrived but not claim it.
                    for (invite, accept) in settled.ready_to_attest {
                        let owner = invite.owner.as_deref().unwrap_or("its owner");
                        report.info(&format!(
                            "{}: {} has joined and is waiting for {owner} to claim it (ferry team pending --as {owner})",
                            route.project_id, accept.operator
                        ));
                    }
                }
                Err(err) => report.warn(&format!("{}: invites: {err:#}", route.project_id)),
            }
            unshare_lapsed_devices(route, report);
        }

        // Who is on each roster and which projects are open to this worker are read again
        // every pass: an approval (`ferry team approve <agent> --all`) reaches a running
        // worker now, not at its next restart.
        if let Some(reevaluate) = &reevaluate {
            ferryman_ops::fleet::refresh_rosters(&mut fleet.served);
            // A project another machine of the fleet created arrives here as a channel, is
            // cloned and attached, and is served by the re-plan just below, in this same
            // pass or the next. No restart (ADR 0030).
            propagation.run(reevaluate, report).await;
            reconcile_manifest(
                reevaluate,
                (&mut fleet, &busy),
                &mut locks,
                live_lane.as_ref(),
                report,
            );
            take_newly_approved(
                reevaluate,
                &mut fleet,
                &mut locks,
                &mut told,
                live_lane.as_ref(),
                report,
            );
            // The fleet folder can appear after the lane started (it arrives by Syncthing, or
            // the master makes it): it joins the lane on the pass that finds it, the way a
            // project does.
            if let Some(lane) = live_lane.as_ref() {
                follow_fleet_home(reevaluate, lane, report);
            }
        }

        anchor_maintenance(&fleet.served, report).await;

        // The iroh lane's health: a peer failing or gone quiet, or no relay. Raised once,
        // cleared once, and shown by `ferry doctor`, the dashboard and the fleet folder.
        if let Some(lane) = live_lane.as_ref() {
            lane.check_health(report);
        }
        if let Some(mail) = mail_lane.as_mut() {
            let routes: Vec<ferryman_channel::ProjectRoute> = fleet
                .served
                .iter()
                .map(|(route, _)| route.clone())
                .collect();
            mail.pass(&routes, report).await;
        }
        if let Some(health) = health.as_mut() {
            tokio::task::block_in_place(|| health.pass());
        }
        // Join requests nobody has answered by their deadline go back to the head, on the
        // machine that serves the head's project.
        if let Some((head, config)) = fleet
            .served
            .iter()
            .find(|(route, _)| route.project_id == intake::HEAD_PROJECT)
            && let Some(dir) = intake::root_dir()
        {
            let signer =
                ferryman_channel::AgentIdentity::load_existing(&config.agent, &head.attachment)
                    .ok()
                    .flatten();
            for problem in intake::sweep_and_notify(&dir, head, signer.as_ref()) {
                report.warn(&problem);
            }
        }
        // The gpu lane: stop idle tenant servers and take back grants whose holder is gone,
        // even when nobody is asking for the card.
        if let Some(lane) = gpu_lane.as_ref() {
            match tokio::task::block_in_place(|| lane.step()) {
                Ok(problems) => {
                    for problem in problems {
                        report.warn(&format!("gpu lane: {problem}"));
                    }
                }
                Err(error) => report.warn(&format!("gpu lane: {error:#}")),
            }
            // The GPU job queue runs on its own; this is one of its watchdogs (the operating
            // system is the other). Cheap: a lock check when it is already running.
            match ferryman_ops::gpu_jobs::ensure(lane.dir()) {
                Ok(true) => report.info("gpu queue: `ferry gpu serve` was not running; started it"),
                Ok(false) => {}
                Err(error) => report.warn(&format!("gpu queue: {error:#}")),
            }
        }

        // The projects the fleet is focused on are looked at first, then the rest,
        // background and paused last, and an archived one after them all. Read afresh each
        // pass, so a change of focus is felt on the next one. A project's own orders are
        // never held by its tier; only the order changes (and `start_hold` holds an
        // improvement order in a background or paused one).
        let focus = ferryman_channel::focus::current();
        ferryman_ops::fleet::in_focus_order(&mut fleet.served, &focus, chrono::Utc::now());
        // Expiry (opt-in, ADR 0027) is looked at every ten minutes, not every pass.
        let expiry_pass = last_expiry_pass.is_none_or(|at| at.elapsed() >= EXPIRY_EVERY);
        if expiry_pass {
            last_expiry_pass = Some(std::time::Instant::now());
        }
        keep_leads_while_busy(
            fleet
                .served
                .iter()
                .map(|(route, config)| (route.clone(), config.agent.clone()))
                .collect(),
        );
        for (route, config) in &mut fleet.served {
            let closed = if serving_everywhere {
                ferryman_ops::fleet::no_longer_served(route, config)
            } else {
                None
            };
            if serving_everywhere && let Some(lane) = live_lane.as_ref() {
                lane.follow(route, closed.is_none(), report);
            }
            if let Some(why) = closed {
                report.warn(&format!("{} not worked this pass: {why}", route.project_id));
                continue;
            }
            expire_when_due(route, expiry_pass, report);
            // A walled project is never opened here: its own process works it.
            if serving_everywhere && ferryman_channel::wall::walled(route) {
                ferryman_channel::wall::mark(route);
                if leaving.is_none()
                    && let Some(home) = reevaluate.as_ref().map(|r| r.home.as_path())
                {
                    locks.remove(&route.project_id);
                    lanes.keep(route, &config.agent, (&program, home), report);
                }
                continue;
            }
            if leaving.is_some() {
                continue;
            }
            let Some(place) = busy.enter(&route.project_id) else {
                continue;
            };
            let (route, config, desk) = (route.clone(), config.clone(), desk.clone());
            let runtime = tokio::runtime::Handle::current();
            tokio::task::spawn_blocking(move || {
                let _place = place;
                let report = worker_progress();
                runtime.block_on(
                    ferryman_ops::desk::DESK.scope(desk, project_pass(&route, &config, &report)),
                );
            });
        }
        // The weekly improvement loop, for the channels whose agent.toml asks
        // for it. At most hourly, and cheap when nothing is due.
        let improving: Vec<_> = fleet
            .served
            .iter()
            // A walled project is not read beside others, so it has no improvement loop here.
            .filter(|(route, config)| config.improve && !ferryman_channel::wall::walled(route))
            // The loop waits while the person is at this machine; it is theirs to
            // use first. `ferry improve run` by hand is never held back.
            .filter(|(_, config)| {
                !(config.defer_improvements_while_active
                    && ferryman_ops::governor::someone_here(config.idle_after))
            })
            .cloned()
            .collect();
        if leaving.is_none()
            && !improving.is_empty()
            && ferryman_ops::improve::hourly_due(chrono::Utc::now())
        {
            for line in ferryman_ops::improve::run_focused(
                &improving,
                ferryman_ops::improve::DEFAULT_MAX,
                &focus,
                chrono::Utc::now(),
                report,
            )
            .await
            {
                report.info(&format!("improve: {line}"));
            }
        }
        if once {
            while busy.count() > 0 {
                tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            }
            lanes.wait();
            break;
        }
        tokio::time::sleep(poll).await;
    }
    Ok(())
}

/// One pass over one project: its questions, then its orders.
async fn project_pass(
    route: &ferryman_channel::ProjectRoute,
    config: &agent::AgentConfig,
    report: &dyn ferryman_ops::Progress,
) {
    serve_asks(route, config, report).await;
    match agent::work_once(route, config, report).await {
        Ok(0) => {}
        Ok(count) => report.info(&format!("did {count} task(s) on {}", route.project_id)),
        // One project's failure must not stop the others being watched: a broken credential
        // in one channel is not a reason to stop reading the rest.
        Err(error) => report.warn(&format!(
            "{} failed, will retry: {error:#}",
            route.project_id
        )),
    }
}

/// What tells one build of `program` from another: when it was written and how long it is.
fn build_stamp(program: &std::path::Path) -> Option<(std::time::SystemTime, u64)> {
    let file = std::fs::metadata(program).ok()?;
    Some((file.modified().ok()?, file.len()))
}

/// The projects with a pass running now.
#[derive(Clone, Default)]
struct Busy(std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<String>>>);

impl Busy {
    fn set(&self) -> std::sync::MutexGuard<'_, std::collections::BTreeSet<String>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
    fn count(&self) -> usize {
        self.set().len()
    }
    fn has(&self, project: &str) -> bool {
        self.set().contains(project)
    }
    /// Mark `project` as running until the returned value drops (a panic included), or None
    /// when it already is.
    fn enter(&self, project: &str) -> Option<BusyPlace> {
        self.set()
            .insert(project.to_owned())
            .then(|| BusyPlace(self.clone(), project.to_owned()))
    }
}

struct BusyPlace(Busy, String);

impl Drop for BusyPlace {
    fn drop(&mut self) {
        self.0.set().remove(&self.1);
    }
}

/// The processes that work the walled projects, one each (see `ferryman_channel::wall`).
/// Each does one round of its project's work and ends, so none outlives an update for long,
/// and one whose worker stopped still finishes the job it has. Nothing is read from or held
/// open between the two: a pipe waited on at the far end froze the lane on Windows (16 Dec).
#[derive(Default)]
struct Lanes(std::collections::BTreeMap<String, (std::process::Child, std::time::Instant)>);

/// A lane ends after one round. It is started again when there is work, no sooner
/// than [`LANE_AGAIN`] after it last started, and at least every [`LANE_ANYWAY`] for what is
/// not an order (a question put to this machine, an engine to test again).
const LANE_AGAIN: std::time::Duration = std::time::Duration::from_secs(60);
const LANE_ANYWAY: std::time::Duration = std::time::Duration::from_secs(600);

impl Lanes {
    fn keep(
        &mut self,
        route: &ferryman_channel::ProjectRoute,
        agent: &str,
        (program, home): (&std::path::Path, &std::path::Path),
        report: &impl ferryman_ops::Progress,
    ) {
        // Closed to this worker's agent: there is nothing it could claim.
        if !ferryman_channel::may_work_in(route, agent) {
            return;
        }
        if let Some((child, started)) = self.0.get_mut(&route.project_id) {
            let since = started.elapsed();
            if matches!(child.try_wait(), Ok(None))
                || since < LANE_AGAIN
                || (since < LANE_ANYWAY
                    && ferryman_channel::work_for(route, agent).is_ok_and(|work| work.is_empty()))
            {
                return;
            }
        } else {
            report.info(&format!(
                "{} is walled: a process of its own works it",
                route.project_id
            ));
        }
        let mut command = ferryman_channel::proc::command(program);
        command
            .args(["agent", "lane", "--project", &route.project_id])
            .arg("--workspace")
            .arg(home.parent().unwrap_or(home));
        let started = command
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        match started {
            Ok(child) => {
                self.0
                    .insert(route.project_id.clone(), (child, std::time::Instant::now()));
            }
            Err(error) => report.warn(&format!(
                "{}: its own process could not start, so it is not worked: {error}",
                route.project_id
            )),
        }
    }

    fn wait(&mut self) {
        for (child, _) in self.0.values_mut() {
            let _ = child.wait();
        }
    }
}

/// Work one walled project in this process and no other: the project's lock, its orders one
/// at a time.
async fn run_lane(
    fleet: agent::Fleet,
    project: &str,
    report: &dyn ferryman_ops::Progress,
) -> Result<()> {
    let mut served: Vec<_> = fleet
        .served
        .into_iter()
        .filter(|(route, _)| route.project_id == project)
        .collect();
    let Some((route, config)) = served.first() else {
        bail!("{project} is not served by this worker");
    };
    if !ferryman_channel::wall::walled(route) {
        bail!("{project} is not walled; the worker for every project serves it");
    }
    let Some(_lock) = agent::WorkerLock::take(&route.attachment, &config.agent)? else {
        bail!("another process is already working {project}");
    };
    report.info(&format!("{project}: working it in its own process"));
    ferryman_ops::fleet::refresh_rosters(&mut served);
    let (route, config) = &served[0];
    if let Some(why) = ferryman_ops::fleet::no_longer_served(route, config) {
        bail!("{project} is not worked: {why}");
    }
    project_pass(route, config, report).await;
    Ok(())
}

/// What a running all-projects worker remembers about projects that arrive from the fleet
/// (ADR 0030): which clones it tried and when, and which things it has already said.
#[derive(Default)]
struct Propagation {
    state: ferryman_ops::propagate::SyncState,
    told: std::collections::BTreeSet<String>,
}

/// At most this many projects are cloned in one pass, so a burst of new projects is taken a
/// couple per pass and the worker's own work never waits on a long queue of clones.
const CLONES_PER_PASS: usize = 2;

impl Propagation {
    /// One pass: make room for the other machines' workers on the rosters here, file what
    /// the fleet advertised, and clone and attach what is filed with no checkout. The git
    /// work is blocking, so it runs off the async runtime, each command on a clock.
    async fn run(&mut self, reevaluate: &Reevaluate, report: &impl ferryman_ops::Progress) {
        let (root, home, agent) = (
            reevaluate.root.clone(),
            reevaluate.home.clone(),
            reevaluate.config.agent.clone(),
        );
        let state = std::mem::take(&mut self.state);
        let done = tokio::task::spawn_blocking(move || {
            let mut state = state;
            let mut events = Vec::new();
            let Ok(machine) = ferryman_ops::identity::machine_name() else {
                return (state, events);
            };
            let Ok(Some(worker)) = ferryman_channel::AgentIdentity::load_existing(&agent, &home)
            else {
                return (state, events);
            };
            ferryman_ops::propagate::remember_worker(&root, &worker);
            events.extend(ferryman_ops::propagate::make_room(&root, &machine));
            events.extend(ferryman_ops::propagate::receive(&root, &machine, &worker));
            events.extend(ferryman_ops::propagate::sync_arrivals(
                &root,
                &mut state,
                CLONES_PER_PASS,
                ferryman_ops::propagate::GIT_TIMEOUT,
                std::time::Instant::now(),
            ));
            (state, events)
        })
        .await;
        let Ok((state, events)) = done else {
            report.warn("could not look for projects from the fleet: the check stopped");
            return;
        };
        self.state = state;
        for event in events {
            if self.told.insert(event.key.clone()) {
                if event.warn {
                    report.warn(&event.line);
                } else {
                    report.info(&event.line);
                }
            }
        }
    }
}

/// Put the fleet folder in the lane when it has appeared since the lane started. The worker
/// goes on the folder's roster first so its transports record can be written there.
#[derive(clap::Subcommand, Debug, Clone)]
enum DirectivesCommand {
    /// Print the entries newer than VERSION, the current version, and the knowledge file's
    /// dated additions since. Reads the files `[directives]` names in the root's ferry.toml.
    Since {
        version: u32,
        #[arg(long)]
        json: bool,
    },
}

fn directives_since(version: u32, json: bool) -> Result<()> {
    let root = ferryman_channel::ferry::find_root().ok_or_else(|| {
        anyhow::anyhow!("no ferry root found; run this where `ferry root show` works")
    })?;
    let s = ferryman_ops::directives::since_for(&root, version).ok_or_else(|| {
        anyhow::anyhow!(
            "no readable directives file: set `[directives] file` in the root's ferry.toml"
        )
    })?;
    if json {
        println!("{}", serde_json::to_string_pretty(&s)?);
        return Ok(());
    }
    println!(
        "Version: {}",
        s.current.map_or("?".into(), |n| n.to_string())
    );
    for e in &s.entries {
        println!(
            "
{}",
            e.body
        );
    }
    if !s.knowledge.is_empty() {
        println!(
            "
Knowledge added since:"
        );
        for l in &s.knowledge {
            println!("{l}");
        }
    }
    Ok(())
}

fn follow_fleet_home(
    reevaluate: &Reevaluate,
    lane: &lane::LiveLane,
    report: &impl ferryman_ops::Progress,
) {
    use ferryman_channel::fleethome;
    if lane.carries(fleethome::PROJECT) || !fleethome::exists(&reevaluate.root) {
        return;
    }
    let Ok(Some(worker)) =
        ferryman_channel::AgentIdentity::load_existing(&reevaluate.config.agent, &reevaluate.home)
    else {
        return;
    };
    self::fleethome::WorkerPass::enrol_worker(&reevaluate.root, &worker);
    lane.add(&fleethome::route(&reevaluate.root), report);
    report.info("iroh lane: serving the fleet folder, which appeared after this worker started");
}

/// What the worker's startup already said about each project it does not serve, in the form
/// [`take_newly_approved`] compares with: so a pass says a reason only when it is new.
fn told_at_startup(
    reevaluate: &Reevaluate,
    fleet: &agent::Fleet,
) -> std::collections::BTreeMap<String, String> {
    let already = fleet
        .served
        .iter()
        .map(|(route, _)| route.project_id.clone())
        .collect();
    let mut told = std::collections::BTreeMap::new();
    if let Ok((plan, _)) = ferryman_ops::fleet::plan_worker_except(
        &reevaluate.root,
        &reevaluate.home,
        &reevaluate.config,
        &already,
    ) {
        for row in plan.rows {
            if let ferryman_ops::fleet::Standing::Skips(why) = row.standing {
                told.insert(row.project, why);
            }
        }
    }
    told
}

const EXPIRY_EVERY: std::time::Duration = std::time::Duration::from_secs(600);

/// The worker's expiry pass for one project (ADR 0027), when this pass is one of the
/// every-ten-minutes ones. A project without a master-signed `ttl.json` does nothing.
fn expire_when_due(
    route: &ferryman_channel::ProjectRoute,
    due: bool,
    report: &impl ferryman_ops::Progress,
) {
    if !due {
        return;
    }
    match ferryman_channel::ttl::expire(route, chrono::Utc::now(), false) {
        Ok(done) => {
            if !done.expired.is_empty() {
                report.info(&format!(
                    "{}: expired {} file(s) into quarantine",
                    route.project_id,
                    done.expired.len()
                ));
            }
        }
        Err(error) => report.warn(&format!("{}: expiry: {error:#}", route.project_id)),
    }
}

/// Drop removed or moved routes between passes, after the preceding work has finished.
/// An unreadable manifest is not an instruction to drop the entire fleet.
fn reconcile_manifest(
    reevaluate: &Reevaluate,
    (fleet, busy): (&mut agent::Fleet, &Busy),
    locks: &mut std::collections::BTreeMap<String, agent::WorkerLock>,
    lane: Option<&lane::LiveLane>,
    report: &impl ferryman_ops::Progress,
) {
    let manifest = std::fs::read(reevaluate.root.manifest_path())
        .ok()
        .and_then(|bytes| serde_json::from_slice::<ferryman_channel::ferry::Manifest>(&bytes).ok());
    let Some(manifest) = manifest else {
        report
            .warn("could not read the ferry root manifest; keeping current projects for this pass");
        return;
    };
    fleet.served.retain(|(route, config)| {
        // Its lock and its checkout stay until what is running in it has finished.
        if busy.has(&route.project_id) {
            return true;
        }
        let entry = manifest
            .projects
            .iter()
            .find(|entry| entry.project_id == route.project_id);
        let moved = entry.is_some_and(|entry| {
            entry.attachment().as_ref() != Some(&route.attachment)
                || entry.channel != route.communications
        });
        if entry.is_some() && !moved {
            return true;
        }
        if let Some(lane) = lane {
            lane.follow(route, false, report);
        }
        if let Some(mut lock) = locks.remove(&route.project_id)
            && let Some(attachment) = entry.and_then(|entry| entry.attachment())
        {
            lock.follow_moved_checkout(&attachment, &config.agent);
        }
        if moved {
            report.info(&format!(
                "{} moved in the manifest; refreshing its checkout",
                route.project_id
            ));
        } else {
            report.info(&format!(
                "stopped serving {}: removed from the manifest",
                route.project_id
            ));
        }
        false
    });
}

/// Start serving the projects that have become open to a running `--all-projects` worker.
///
/// Each gets what a project gets at startup: the worker lock (one worker per identity per
/// channel), this version stamped on it, its hand-in folders, and a place in the iroh lane.
/// A project still closed is named once, and again only if the reason changes.
fn take_newly_approved(
    reevaluate: &Reevaluate,
    fleet: &mut agent::Fleet,
    locks: &mut std::collections::BTreeMap<String, agent::WorkerLock>,
    told: &mut std::collections::BTreeMap<String, String>,
    lane: Option<&lane::LiveLane>,
    report: &impl ferryman_ops::Progress,
) {
    let found = match ferryman_ops::fleet::newly_served(
        &reevaluate.root,
        &reevaluate.home,
        &reevaluate.config,
        &fleet.served,
    ) {
        Ok(found) => found,
        Err(error) => {
            report.warn(&format!(
                "could not look for newly approved projects: {error:#}"
            ));
            return;
        }
    };
    let mut still_closed = std::collections::BTreeSet::new();
    for (_, why) in &found.skipped {
        let Some((project, reason)) = why.split_once(": ") else {
            continue;
        };
        still_closed.insert(project.to_owned());
        if told.get(project).is_none_or(|said| said != reason) {
            // What startup already said about each project is in `told` (see
            // `told_at_startup`), so this is news: a change of reason, or a project that
            // appeared after the worker started and so was never said anything about. That
            // one used to be recorded without a word, and a project the worker was not
            // serving looked, from the log, like one it had not noticed.
            report.info(&format!("  {project}: not serving yet - {reason}"));
            told.insert(project.to_owned(), reason.to_owned());
        }
    }
    told.retain(|project, _| project.starts_with("lock:") || still_closed.contains(project));
    let mut taken = Vec::new();
    for (route, config) in found.served {
        match agent::WorkerLock::take(&route.attachment, &config.agent) {
            Ok(Some(lock)) => {
                told.remove(&format!("lock:{}", route.project_id));
                locks.insert(route.project_id.clone(), lock);
            }
            Ok(None) => {
                // This project is looked at again every pass until something serves it, so
                // the same sentence would be printed every few seconds. Once, and again if
                // the reason changes.
                if told
                    .insert(format!("lock:{}", route.project_id), "held".to_owned())
                    .is_none()
                {
                    report.warn(&format!(
                        "  not watching {}: another worker on this machine already holds its \
                         lock as the same agent. Two under one identity run the same order twice",
                        route.project_id
                    ));
                }
                continue;
            }
            Err(error) => {
                let said = format!("{error:#}");
                if told
                    .insert(format!("lock:{}", route.project_id), said.clone())
                    .is_none_or(|before| before != said)
                {
                    report.warn(&format!(
                        "  not watching {}: no worker lock ({said})",
                        route.project_id
                    ));
                }
                continue;
            }
        }
        report.info(&format!(
            "now serving {}: it was approved while this worker ran",
            route.project_id
        ));
        let _ =
            ferryman_channel::licensing::refresh_device_version(&route, env!("CARGO_PKG_VERSION"));
        if let Some(lane) = lane {
            lane.add(&route, report);
        }
        taken.push((route, config));
    }
    prepare_work_folders(taken.iter().map(|(route, _)| route), report);
    fleet.served.extend(taken);
}

async fn agent_command(command: Agent) -> Result<()> {
    if let Agent::Run {
        workspace: Some(_),
        comms: Some(_),
        all_projects: false,
        ..
    } = &command
    {
        bail!(
            "--comms cannot be used with --workspace (unless --all-projects says which is which)"
        );
    }
    let route_for = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };
    match command {
        Agent::Lane { project, workspace } => {
            let home = route_for(Some(workspace))?;
            let config = agent::AgentConfig::load(&home.attachment)?;
            let root = ferryman_channel::ferry::find_root().context("no ferry root found")?;
            let (plan, identity) =
                ferryman_ops::fleet::plan_worker(&root, &home.attachment, &config)?;
            let fleet = ferryman_ops::fleet::serve(plan, &identity, &config);
            run_lane(fleet, &project, &worker_progress()).await?;
        }
        Agent::Run {
            workspace,
            comms,
            once,
            dry_run,
            all_projects: true,
            allow_second_worker,
        } => {
            if !dry_run {
                // Only the folders this worker was told to use: the remembered root can be stale
                // (a test once pointed it at a deleted temp folder, and the worker waited on it).
                wait_for_storage(&[workspace.clone(), comms.clone()]);
            }
            let home = route_for(workspace)?;
            let config = agent::AgentConfig::load(&home.attachment)?;
            let root = match &comms {
                Some(folder) => ferryman_channel::ferry::find_root_from(folder),
                None => ferryman_channel::ferry::find_root(),
            }
            .context(
                "no ferry root found. Point --comms at its folder, or make one with \
                 'ferry root init'",
            )?;
            let (plan, identity) =
                ferryman_ops::fleet::plan_worker(&root, &home.attachment, &config)?;
            if dry_run {
                println!(
                    "worker '{}' from {}, over the projects in {}",
                    config.agent,
                    home.attachment.display(),
                    root.path.display()
                );
                for row in &plan.rows {
                    println!("{}  {}", row.project, row.describe(&config));
                    let ferryman_ops::fleet::Standing::Serves { route, .. } = &row.standing else {
                        continue;
                    };
                    let declared =
                        ferryman_ops::fleet::policy::read(&route.workspace, &route.attachment);
                    println!("  {}", declared.summary());
                    for note in &declared.notes {
                        println!("    note: {note}");
                    }
                    if agent::worker_alive(&route.attachment, &config.agent) {
                        println!(
                            "  a worker as '{}' is already running for it here; stop that one \
                             before starting this",
                            config.agent
                        );
                    }
                    match agent::plan(route, &config) {
                        Ok(tasks) => {
                            for (id, what) in &tasks.would_do {
                                println!("  {id}  {what}");
                            }
                        }
                        Err(error) => println!("  could not read its tasks: {error:#}"),
                    }
                }
                println!(
                    "{} of {} project(s) would be served, {} order(s) at a time across all of them",
                    plan.serving(),
                    plan.rows.len(),
                    config.max_parallel
                );
                println!("nothing was claimed, written or sent");
                return Ok(());
            }
            fleetsetup::guard_worker_start(true, allow_second_worker)?;
            let report = worker_progress();
            // The fleet folder's machine record names this worker, so its peers can put it on
            // their rosters (ADR 0030). The public half only.
            ferryman_ops::propagate::remember_worker(&root, &identity);
            let fleet = ferryman_ops::fleet::serve(plan, &identity, &config);
            for (path, why) in &fleet.skipped {
                report.warn(&format!("  not watching {}: {why}", path.display()));
            }
            for note in &fleet.notes {
                report.info(&format!("  {note}"));
            }
            report.info(&format!(
                "worker '{}' serving {} project(s), engines {}, {} order(s) at a time across all of them",
                config.agent,
                fleet.served.len(),
                ferryman_ops::fleet::engines_line(&config),
                config.max_parallel
            ));
            let iroh = lane::for_worker(&root, identity, &report);
            let reevaluate = Reevaluate {
                root: root.clone(),
                home: home.attachment.clone(),
                config: config.clone(),
            };
            run_fleet(
                fleet,
                &root.shared_home(),
                once,
                true,
                iroh,
                Some(reevaluate),
                &report,
            )
            .await?;
        }
        Agent::Run {
            // Without `--all-projects`, `--comms` and `--workspace` are mutually
            // exclusive (checked on entry), so this arm is the fleet and has no single
            // project to speak of.
            workspace: _,
            comms: Some(comms),
            once,
            dry_run,
            all_projects: false,
            allow_second_worker,
        } => {
            // Before the fleet resolves anything.
            //
            // Filing happens inside `route_for`, and `fleet_under` calls that once per
            // channel at startup and never again - it reuses the routes it built. A root
            // created after that has already missed the only nineteen chances it was
            // going to get, which is exactly what happened the first time this was
            // written a dozen lines lower down.
            //
            // A fleet enabled months ago has no root, so without this nothing is ever
            // filed on precisely the machines watching the most channels. Best-effort,
            // and it creates a directory and nothing else: ADR 0019 is that nothing of
            // the operator's ever moves into it.
            let made_root = if ferryman_channel::ferry::find_root().is_none() {
                comms
                    .parent()
                    .and_then(|beside| {
                        ferryman_channel::ferry::Root::create(&beside.join("ferry")).ok()
                    })
                    .map(|root| root.path)
            } else {
                None
            };

            let fleet = agent::fleet_under(&comms)?;
            let report = worker_progress();
            if let Some(path) = made_root {
                report.info(&format!(
                    "filing projects in {} as they are used",
                    path.display()
                ));
            }
            for (path, why) in &fleet.skipped {
                // Named, not swallowed. A project missing from the served list is a
                // project whose orders will sit unread.
                report.warn(&format!("  not watching {}: {why}", path.display()));
            }
            let bare = ferryman_ops::fleet::bare_channels(&comms);
            if bare > 0 {
                report.warn(&format!(
                    "  {bare} folder(s) under {} are channels with no checkout beside them, which \
                     --comms does not watch. To serve every project this worker is enrolled in: \
                     ferry agent run --all-projects",
                    comms.display()
                ));
            }
            if fleet.served.is_empty() {
                bail!(
                    "no Ferryman channels under {}. Each project's folder needs a \
                     .ferryman directory - run 'ferry enable' in it.",
                    comms.display()
                );
            }
            if dry_run {
                for (route, config) in &fleet.served {
                    let plan = agent::plan(route, config)?;
                    println!(
                        "{} as '{}' running '{}'",
                        route.project_id, plan.agent, config.command
                    );
                    for (id, what) in &plan.would_do {
                        println!("  {id}  {what}");
                    }
                }
                println!("nothing was claimed, written or sent");
                return Ok(());
            }
            fleetsetup::guard_worker_start(false, allow_second_worker)?;
            run_fleet(fleet, &comms, once, false, None, None, &report).await?;
        }
        Agent::Run {
            workspace,
            comms: None,
            once,
            dry_run,
            all_projects: false,
            allow_second_worker,
        } => {
            let route = route_for(workspace)?;
            let config = agent::AgentConfig::load(&route.attachment)?;
            if dry_run {
                let plan = agent::plan(&route, &config)?;
                println!("would run as '{}' on {}", plan.agent, route.project_id);
                println!("  command   {}", config.command);
                if let Some(note) = ferryman_ops::governor::paused() {
                    println!("  paused    {note}");
                }
                match ferryman_ops::governor::presence() {
                    ferryman_ops::governor::Presence::Active(idle) => println!(
                        "  presence  last input {}s ago (pauses under {}s)",
                        idle.as_secs(),
                        config.idle_after.as_secs()
                    ),
                    ferryman_ops::governor::Presence::Unknown => {
                        println!("  presence  no desktop session; nobody to wait for");
                    }
                }
                match &plan.gate {
                    ferryman_ops::governor::Decision::Go => {
                        println!("  memory    enough free to start");
                    }
                    ferryman_ops::governor::Decision::Wait(reason) => {
                        println!("  memory    would hold off: {reason}");
                    }
                }
                if plan.would_do.is_empty() {
                    println!("  nothing to do right now");
                } else {
                    for (id, what) in &plan.would_do {
                        println!("  {id}  {what}");
                    }
                }
                println!("nothing was claimed, written or sent");
                return Ok(());
            }
            // Recorded, not only printed: a worker that started and a worker that
            // failed on every pass look the same in an empty log, and "why did nothing
            // happen last night" is the question this has to be able to answer.
            fleetsetup::guard_worker_start(false, allow_second_worker)?;
            let report = worker_progress();
            let _lock = match agent::WorkerLock::take(&route.attachment, &config.agent)? {
                Some(lock) => lock,
                None => bail!(
                    "another worker on this machine is already watching {} as '{}'. Two \
                     workers under one identity resume each other's claims and run the \
                     same order twice - stop the other one first.",
                    route.project_id,
                    config.agent
                ),
            };
            report.info(&format!(
                "worker '{}' started on {}, running '{}'",
                config.agent, route.project_id, config.command
            ));
            // Optional settings are announced because agent.toml ignores keys it does
            // not recognise - which is what lets one machine run a newer Ferryman than
            // another without either config breaking, and is worth keeping. The cost is
            // that a misspelled key does nothing and says nothing. Printing what is
            // actually in force turns that into something visible on the first line:
            // set preamble_file, see no preamble line, check your spelling.
            if let Some(preamble) = &config.preamble {
                report.info(&format!(
                    "  preamble  {} bytes at the front of every prompt, from {}",
                    preamble.len(),
                    config.preamble_file.as_deref().unwrap_or("?")
                ));
            }
            if let Some(window) = &config.claim_window {
                report.info(&format!("  hours     claims work {}", window.describe()));
            }
            prepare_work_folders([&route], &report);
            loop {
                serve_asks(&route, &config, &report).await;
                match agent::work_once(&route, &config, &report).await {
                    Ok(0) => {}
                    Ok(count) => report.info(&format!("did {count} task(s)")),
                    Err(error) => report.warn(&format!("pass failed, will retry: {error:#}")),
                }
                if once {
                    break;
                }
                tokio::time::sleep(config.poll).await;
            }
        }
        Agent::Review { workspace, once } => {
            let route = route_for(workspace)?;
            let config = agent::AgentConfig::load(&route.attachment)?;
            let report = worker_progress();
            report.info(&format!(
                "reviewer '{}' started on {}, authority '{}'",
                config.agent,
                route.project_id,
                config.review.as_str()
            ));
            loop {
                match agent::review_once(&route, &config, &report).await {
                    Ok(0) => {}
                    Ok(count) => report.info(&format!("judged {count} result(s)")),
                    Err(error) => report.warn(&format!("pass failed, will retry: {error:#}")),
                }
                if once {
                    break;
                }
                tokio::time::sleep(config.poll).await;
            }
        }
        Agent::Pending {
            workspace,
            json: as_json,
        } => {
            let route = route_for(workspace)?;
            let waiting = agent::pending(&route)?;
            if as_json {
                let rows: Vec<Value> = waiting
                    .iter()
                    .map(|(check, r)| json!({ "signature": check, "recommendation": r }))
                    .collect();
                println!("{}", serde_json::to_string_pretty(&rows)?);
            } else if waiting.is_empty() {
                println!("nothing waiting on a human");
            } else {
                for (check, r) in &waiting {
                    println!(
                        "  {} r{}  recommends {}  [{check}]",
                        r.order_id,
                        r.revision,
                        if r.accept { "accept" } else { "changes" }
                    );
                    println!("      {}", r.reasoning);
                }
                println!("settle with: ferry channel review --accept <id>   (or --notes \"...\")");
            }
        }
        Agent::Status { workspace, json } => {
            let start = match workspace {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            let status = ferryman_ops::status::examine(&start)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&status)?);
                return Ok(());
            }
            println!(
                "project {} · agent {} · runs '{}'",
                status.project, status.agent, status.engine
            );
            println!(
                "  worker     {}",
                if status.worker_alive {
                    "running".to_string()
                } else {
                    "not running - start with 'ferry agent run'".to_string()
                }
            );
            match &status.current_task {
                Some(task) => {
                    let beat = match task.heartbeat_age_secs {
                        Some(secs) => format!("heartbeat {secs}s ago"),
                        None => "no heartbeat yet".to_string(),
                    };
                    let doing = task
                        .activity
                        .as_deref()
                        .map(|doing| format!(", {doing}"))
                        .unwrap_or_default();
                    println!("  working    {} ({beat}{doing})", task.order_id);
                }
                None => println!("  working    nothing held right now"),
            }
            if let Some(reason) = &status.claim_blocked_reason {
                println!("  new work   waiting: {reason}");
            } else {
                println!("  new work   ready to claim");
            }
            if let Some(since) = &status.no_engine_since {
                println!("  ENGINES    none can work, since {since}");
            }
            for line in &status.engines_out {
                println!("  engine     {line}");
            }
            if !status.held_work.is_empty() {
                println!("  held       {}", status.held_work.join(", "));
            }
            if let Some(window) = &status.claim_window {
                println!("  hours      {window}");
            }
            println!(
                "  memory     {} MB available / keeps {} MB free",
                status
                    .memory_available_mb
                    .map(|mb| mb.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                status.min_free_ram_mb
            );
            if !status.engine_on_path {
                println!(
                    "  WARNING    '{}' is not on PATH - tasks would fail to start; \
                     run 'ferry doctor' for the fix",
                    status.engine
                );
            }
        }
    }
    Ok(())
}

/// The core memory-bank files, in the order the memory bank's own README
/// prescribes. Reference files follow, alphabetically.
const MEMORY_BANK_ORDER: &[&str] = &[
    "projectbrief.md",
    "productContext.md",
    "systemPatterns.md",
    "techContext.md",
    "activeContext.md",
    "progress.md",
];

/// `ferry loadmem`: print the project's persistent memory so an agent that lost
/// its context (or a human) can reload it in one command.
///
/// Deliberately forgiving: it works from the checkout, the channel folder, or
/// anywhere the memory bank is reachable. No channel is required — the memory
/// bank is the recovery record, and a machine that just failed is exactly the
/// machine that must be able to read it.
fn loadmem(
    workspace: Option<PathBuf>,
    project: Option<String>,
    agent: Option<String>,
    list_agents: bool,
    record: Option<String>,
) -> Result<()> {
    let start = match workspace {
        Some(path) => path,
        None => std::env::current_dir().context("read the current directory")?,
    };
    // The route is nice to have (channel path, canonical project id) but not
    // required: memory must be readable even when the attachment is gone.
    let route = ferryman_channel::route_for(&start).ok();
    let slug = project
        .or_else(|| route.as_ref().map(|route| route.project_id.clone()))
        .unwrap_or_else(|| slug_of(&start));

    let bank = find_memory_bank(&start, route.as_ref());
    let log = find_durable_log(&start, &slug, route.as_ref());
    let confidence = confidence_by_agent(route.as_ref());

    // Refresh the derived roster so anyone reading roster.md sees the current
    // profiles. Best-effort: it is a view, not the source of truth.
    if let Some(bank_dir) = bank.as_deref() {
        let _ = ferryman_channel::memory::regenerate_roster(bank_dir);
    }

    // Record mode: append a note to one agent's specialization profile, then fall
    // through so the operator sees the updated profile.
    if let Some(note) = record {
        let name = agent
            .as_deref()
            .ok_or_else(|| anyhow::anyhow!("--record needs --agent <name>"))?;
        let Some(bank_dir) = bank.as_deref() else {
            bail!("no memory bank found to record into for '{slug}'");
        };
        // Signed as that agent, which means only the machine holding that agent's key can
        // record into its profile. Refusing here is the point: `load_or_create` would mint a
        // second key under a name the roster already knows, and every signature it made
        // would then read as an impostor to every other machine.
        let Some(route) = route.as_ref() else {
            bail!("recording into a profile needs a Ferryman channel; run this inside a project");
        };
        let identity = ferryman_channel::AgentIdentity::load_existing(name, &route.attachment)?
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "no signing key for '{name}' on this machine, so its profile cannot be \
                     signed here. A profile is prompt text carried to every machine, so it is \
                     signed by the agent it belongs to - record this on {name}'s own machine, \
                     or use --agent with a name this machine holds a key for."
                )
            })?;
        record_agent_profile(bank_dir, &route.project_id, name, &note, &identity)?;
        println!(
            "recorded into {}",
            ferryman_channel::memory::agent_profile_path(bank_dir, name).display()
        );
        println!();
    }

    // List mode: just the chooser, no shared memory.
    if list_agents {
        if !print_agent_list(bank.as_deref(), &confidence) {
            println!("no agent profiles yet. Create one with:");
            println!("  ferry loadmem --agent <name> --record \"<what this agent is good at>\"");
        }
        return Ok(());
    }

    println!("project   {slug}");
    if let Some(path) = &bank {
        println!("memory    {}", path.display());
    }
    if let Some(path) = &log {
        println!("log       {}", path.display());
    }
    // Who is in charge is the first thing an agent coming back needs, before any memory.
    if let Some(route) = route.as_ref() {
        println!(
            "head      {}",
            head_line(&route.communications, &route.project_id)
        );
    }
    println!();

    let mut printed = false;

    if let Some(dir) = bank.as_deref() {
        let readme = dir.join("README.md");
        if readme.is_file() {
            print_memory_file("## Memory review order (read this first)", &readme)?;
            printed = true;
        }
        for name in MEMORY_BANK_ORDER {
            let path = dir.join(name);
            if path.is_file() {
                print_memory_file(&format!("## {name}"), &path)?;
                printed = true;
            }
        }
        let mut others = Vec::new();
        if let Ok(entries) = std::fs::read_dir(dir) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name = name.to_string_lossy().to_string();
                if name.ends_with(".md")
                    && name != "README.md"
                    && !MEMORY_BANK_ORDER.contains(&name.as_str())
                {
                    others.push(name);
                }
            }
        }
        others.sort();
        for name in others {
            print_memory_file(&format!("## {name}"), &dir.join(&name))?;
            printed = true;
        }
    }

    if let Some(path) = log {
        print_memory_file("## Durable memory (append-only log)", &path)?;
        printed = true;
    }

    // The agent layer: load one agent's specialization, or list them all and ask
    // which one to load.
    match &agent {
        Some(name) => printed |= print_one_agent(bank.as_deref(), name),
        None => printed |= choose_agent(bank.as_deref(), &confidence),
    }

    if !printed {
        bail!(
            "no memory found for '{slug}'. Expected a memory-bank/ directory, or a \
             MEMORY.md under ./memory/, ./ or FERRYMAN_MEMORY_FILE. Run \
             'ferryman-memory-init' (or 'ferryman-memory-record \"<note>\"') to create it"
        );
    }
    Ok(())
}

/// The project slug, derived the way the fleet protocol derives it: the
/// directory name, lowercased, non-alphanumerics collapsed to a dash.
/// Where `ferry soak --send` posts, when the operator has set one.
///
/// Unset means this build cannot send a soak report at all, which is the default and the
/// state every downloaded release is in. Deliberately an environment variable and not an
/// `agent.toml` key: a config file is something a project carries, and carrying it would
/// make a report get sent on a machine whose owner never chose to. This has to be set where
/// the command runs, by whoever runs it.
///
/// `off` is accepted as a synonym for unset, matching `FERRYMAN_CHECKIN_URL`, so a wrapper
/// script can disable it without unsetting the variable.
fn soak_endpoint() -> Option<String> {
    std::env::var("FERRYMAN_SOAK_URL")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty() && value != "off")
}

/// `user-api@1:provides` as `--interface` takes it.
fn parse_interface_ref(value: &str) -> Result<ferryman_channel::interface::InterfaceRef, String> {
    ferryman_channel::interface::InterfaceRef::parse(value).map_err(|error| format!("{error:#}"))
}

/// `code-change` as `--kind` takes it.
fn parse_work_kind(value: &str) -> Result<ferryman_channel::work::WorkKind, String> {
    ferryman_channel::work::WorkKind::parse(value).map_err(|error| format!("{error:#}"))
}

/// `large` as `--size` takes it.
/// `high`, `normal` or `low` as `--priority` takes it.
fn parse_priority(value: &str) -> Result<ferryman_channel::Priority, String> {
    ferryman_channel::Priority::parse(value).map_err(|error| format!("{error:#}"))
}

fn parse_work_size(value: &str) -> Result<ferryman_channel::work::Size, String> {
    ferryman_channel::work::Size::parse(value).map_err(|error| format!("{error:#}"))
}

/// `vision` as `--needs` takes it.
fn parse_modality(value: &str) -> Result<ferryman_channel::capability::Modality, String> {
    ferryman_channel::capability::Modality::parse(value).map_err(|error| format!("{error:#}"))
}

/// Read a shape from a JSON file, refusing keys a shape does not have: a typo in a schema
/// that was silently ignored would weaken the contract it was written to enforce.
fn read_shape_file(path: &std::path::Path) -> Result<ferryman_channel::contract::Shape> {
    let text = std::fs::read_to_string(path)
        .with_context(|| format!("read the schema from {}", path.display()))?;
    let value: serde_json::Value =
        serde_json::from_str(&text).with_context(|| format!("{} is not JSON", path.display()))?;
    ferryman_channel::contract::Shape::parse(&value)
}

/// `ferry contract ...`
fn contract_command(command: ContractCommand) -> Result<()> {
    use ferryman_channel::interface;
    let here = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };
    let shape_of = |value: Option<&serde_json::Value>, what: &str| -> Result<Option<_>> {
        value
            .filter(|value| !value.is_null())
            .map(ferryman_channel::contract::Shape::parse)
            .transpose()
            .with_context(|| format!("the contract's {what}"))
    };
    match command {
        ContractCommand::Propose {
            file,
            workspace,
            agent,
        } => {
            let route = here(workspace)?;
            let text = std::fs::read_to_string(&file)
                .with_context(|| format!("read the contract from {}", file.display()))?;
            let spec: serde_json::Value = serde_json::from_str(&text)
                .with_context(|| format!("{} is not JSON", file.display()))?;
            let field = |key: &str| spec.get(key).and_then(serde_json::Value::as_str);
            let (Some(name), Some(version)) = (field("name"), field("version")) else {
                bail!("the contract file needs a \"name\" and a \"version\" (both strings)");
            };
            for key in spec
                .as_object()
                .into_iter()
                .flat_map(|object| object.keys())
            {
                if !["name", "version", "description", "request", "response"]
                    .contains(&key.as_str())
                {
                    bail!(
                        "unknown key \"{key}\" in the contract file (it has: name, version, \
                         description, request, response)"
                    );
                }
            }
            let Some(response) = shape_of(spec.get("response"), "response")? else {
                bail!("the contract file needs a \"response\" shape");
            };
            let request = shape_of(spec.get("request"), "request")?;
            let proposer = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &proposer)?;
            let contract = interface::propose(
                &route,
                &identity,
                name,
                version,
                field("description").unwrap_or_default(),
                request,
                response,
            )?;
            println!(
                "proposed {} as {}; the master has been asked to lock it",
                contract.reference(),
                contract.proposed_by
            );
            println!("  until it is locked, orders that provide or consume it are held");
        }
        ContractCommand::Lock {
            reference,
            workspace,
            override_reason,
            digest,
            finding,
        } => {
            let route = here(workspace)?;
            let (name, version) = interface::parse_ref(&reference)?;
            let (master, identity) =
                mastered_signer(&route.communications, &route.attachment, None)?;
            let Some(contract) = interface::read_contract(&route, &name, &version) else {
                bail!(
                    "there is no genuine contract {reference} in {} (a forged, unsigned or \
                     edited-after-lock file does not count)",
                    route.project_id
                );
            };
            // What the master looked at is what gets locked: the digest they name, or - at a
            // terminal - the one shown here and confirmed.
            let now = interface::digest(&route.project_id, &contract);
            let finding_now = ferryman_channel::adversary::lock_finding_seen(&route, &contract);
            let (expected, expected_finding) = match digest.as_deref() {
                Some(named) => {
                    let finding = match (&override_reason, finding.as_deref()) {
                        (Some(_), Some(named)) => named.trim().to_string(),
                        (Some(_), None) => bail!(
                            "--override with --digest also needs --finding <digest|none>: the \
                             adversary's word as you read it (`ferry adversary show {reference}`)"
                        ),
                        (None, _) => String::new(),
                    };
                    (named.trim().to_string(), finding)
                }
                None => {
                    println!(
                        "{} proposed by {}",
                        contract.reference(),
                        contract.proposed_by
                    );
                    if !contract.description.trim().is_empty() {
                        println!("  {}", contract.description.trim());
                    }
                    if let Some(request) = &contract.request {
                        println!("request:\n{}", serde_json::to_string_pretty(request)?);
                    }
                    println!(
                        "response:\n{}",
                        serde_json::to_string_pretty(&contract.response)?
                    );
                    for standing in adversary::standings(&route, &contract.reference()) {
                        for line in adversary::lines(&standing, 4) {
                            println!("  {line}");
                        }
                    }
                    println!("digest: {}", now.get(..16).unwrap_or(&now));
                    let looked = adversary::looked_at(
                        None,
                        &now,
                        &format!(
                            "Lock {}{}?",
                            contract.reference(),
                            if override_reason.is_some() {
                                ", overriding the adversary"
                            } else {
                                ""
                            }
                        ),
                        "--digest",
                    )?;
                    (looked, finding_now)
                }
            };
            let locked = match &override_reason {
                Some(why) => interface::lock_overriding(
                    &route,
                    &name,
                    &version,
                    &expected,
                    &expected_finding,
                    &master,
                    &identity,
                    Some(why.as_str()),
                )?,
                None => interface::lock(&route, &name, &version, &expected, &master, &identity)?,
            };
            println!(
                "locked {} as {master}: it will not change; a change is a new version",
                locked.reference()
            );
        }
        ContractCommand::Reject {
            reference,
            workspace,
        } => {
            let route = here(workspace)?;
            let (name, version) = interface::parse_ref(&reference)?;
            let (master, identity) =
                mastered_signer(&route.communications, &route.attachment, None)?;
            let rejected = interface::reject(&route, &name, &version, &master, &identity)?;
            println!(
                "rejected {}: propose a new version instead",
                rejected.reference()
            );
        }
        ContractCommand::Show {
            reference,
            workspace,
            json,
        } => {
            let route = here(workspace)?;
            let (name, version) = interface::parse_ref(&reference)?;
            let Some(contract) = interface::read_contract(&route, &name, &version) else {
                bail!(
                    "there is no genuine contract {reference} in {} (a forged, unsigned or \
                     edited-after-lock file does not count)",
                    route.project_id
                );
            };
            let status = interface::status(&route, &contract);
            let orders = interface::orders_for_interface(&route, &name, &version)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "contract": contract,
                        "status": status,
                        "digest": interface::digest(&route.project_id, &contract),
                        "finding_digest":
                            ferryman_channel::adversary::lock_finding_seen(&route, &contract),
                        "orders": orders,
                        "adversary": adversary::standings(&route, &contract.reference())
                            .iter()
                            .map(ferryman_channel::adversary::Standing::view)
                            .collect::<Vec<_>>(),
                    }))?
                );
                return Ok(());
            }
            print!(
                "{}  {}  proposed by {}",
                contract.reference(),
                status.as_str(),
                contract.proposed_by
            );
            if let Some(lock) = &contract.lock {
                print!(", locked by {}", lock.by);
            }
            println!();
            if !contract.description.trim().is_empty() {
                println!("  {}", contract.description.trim());
            }
            let digest = interface::digest(&route.project_id, &contract);
            println!("  digest: {}", digest.get(..16).unwrap_or(&digest));
            for standing in adversary::standings(&route, &contract.reference()) {
                for line in adversary::lines(&standing, 4) {
                    println!("  {line}");
                }
            }
            if let Some(request) = &contract.request {
                println!("request:\n{}", serde_json::to_string_pretty(request)?);
            }
            println!(
                "response:\n{}",
                serde_json::to_string_pretty(&contract.response)?
            );
            for (label, side) in [
                ("provided by", &orders.providers),
                ("consumed by", &orders.consumers),
            ] {
                for order in side {
                    let state = ferryman_channel::read_task(&route, &order.id)
                        .map(|task| format!("{:?}", task.state()))
                        .unwrap_or_else(|_| "unreadable".to_string());
                    println!("{label}: {} ({state})", order.id);
                }
            }
        }
        ContractCommand::List { workspace, json } => {
            let route = here(workspace)?;
            let contracts = interface::list_contracts(&route);
            if json {
                let items: Vec<_> = contracts
                    .iter()
                    .map(|contract| {
                        serde_json::json!({
                            "contract": contract,
                            "status": interface::status(&route, contract),
                        })
                    })
                    .collect();
                println!("{}", serde_json::to_string_pretty(&items)?);
                return Ok(());
            }
            if contracts.is_empty() {
                println!("no contracts in {}", route.project_id);
            }
            for contract in &contracts {
                let orders =
                    interface::orders_for_interface(&route, &contract.name, &contract.version)?;
                println!(
                    "{:<24} {:<9} by {:<12} {} provider(s), {} consumer(s){}",
                    contract.reference(),
                    interface::status(&route, contract).as_str(),
                    contract.proposed_by,
                    orders.providers.len(),
                    orders.consumers.len(),
                    adversary::headline(&route, &contract.reference())
                        .map(|line| format!("  [{line}]"))
                        .unwrap_or_default()
                );
            }
        }
    }
    Ok(())
}

/// The signing key for a name the OPERATOR named, refusing rather than inventing one.
///
/// # Why this exists, and why it is a function rather than a rule
///
/// `AgentIdentity::load_or_create` mints a fresh key when none is on disk. That is correct in
/// exactly one place - `ferry channel join`, where this machine is establishing its own
/// identity for the first time - and wrong everywhere else, because everywhere else the name
/// came from `--agent`, `--to`, `--reviewer`, or was read out of the channel.
///
/// It was called in fifteen other places, and the consequence was not theoretical. Reproduced
/// during review: a peer holding nothing but the synced folder ran
/// `ferry channel master transfer bob`, which read the *current* master's name out of the
/// channel and called `load_or_create` on it - forging the master's key, overwriting
/// `master.json`, and printing "master role transferred to bob (disclaimed by alice)". Every
/// machine then failed `master status`, `lease` and `grants` with "signature does not verify",
/// and there was no way back: `init` said the project already had a master, and `transfer`
/// failed the signature check it had just broken.
///
/// The general rule: **a machine can only sign as an identity it holds the key for.** A
/// forged key is worse than a refusal, because a refusal is a message and a forged key is a
/// roster the whole fleet rejects.
///
/// This is a function so the rule has one place to live. Fifteen careful call sites is
/// fifteen chances for the sixteenth to be wrong.
/// Fold an agent name as it arrives from the operator, before anything compares it.
///
/// # Why this is a `value_parser` and not a rule
///
/// Same lesson as `signing_identity` directly below, learned the same way. The channel
/// folds names when it *writes* them, so the roster holds one `fang` however it was
/// typed - but the CLI then compared the operator's raw `--agent FANG` against that
/// folded roster with `==`, and told the operator that no such agent had joined while
/// listing `fang` in the very same sentence. Rewriting the four or five comparisons
/// that happen to exist today is how you get a sixth one wrong next month.
///
/// Attached to every argument that names an agent - `--agent`, `--to`, `--reviewer`,
/// `--name` on `expect` - so by the time any handler sees a name, it is already the one
/// spelling the channel uses. Nothing downstream has to remember.
fn agent_name(value: &str) -> Result<String, String> {
    let folded = ferryman_channel::canonical_agent_name(value);
    if folded.is_empty() {
        return Err("an agent name cannot be empty".to_string());
    }
    if !ferryman_channel::is_safe_component(&folded) {
        return Err(format!(
            "'{value}' is not a usable agent name: it must be letters, digits, '-', '_' or '.'"
        ));
    }
    Ok(folded)
}

/// `ferry work ...`: hand-ins (ADR 0023).
fn work_command(command: WorkCommand) -> Result<()> {
    use ferryman_channel::handin;
    let here = |workspace: Option<PathBuf>| -> Result<PathBuf> {
        match workspace {
            Some(path) => Ok(path),
            None => std::env::current_dir().context("read the current directory"),
        }
    };
    match command {
        WorkCommand::HandIn {
            order,
            base,
            workspace,
        } => {
            let checkout = here(workspace)?;
            if handin::is_main_checkout(&checkout) {
                bail!(
                    "{} is the shared checkout, on branch {}. A hand-in cuts the branch you \
                     are on, so hand in from your own work worktree, not from here",
                    checkout.display(),
                    handin::branch_of(&checkout)
                );
            }
            let route = ferryman_channel::route_for(&checkout)?;
            let agent = ferryman_ops::identity::resolve(None, &route.attachment)?;
            let identity = signing_identity(&route, &agent)?;
            // Best effort: the folder syncing is the worker loop's job, but a hand-in made
            // by hand should not depend on the loop having run.
            if let Err(error) = handin::ensure_work_ready(&route) {
                eprintln!("note: could not prepare the work folder: {error:#}");
            }
            let folder = handin::create(
                &route,
                &identity,
                &handin::write_dir(&route, &agent),
                &order,
                &handin::Cut {
                    repo: &checkout,
                    base: base.as_deref(),
                    head: "HEAD",
                    branch: &handin::branch_of(&checkout),
                },
            )?;
            let (manifest, _, _) = handin::read(&route, &folder)?;
            let number = {
                let _ = ferryman_channel::register::number_orders(&route);
                ferryman_channel::register::token_of(
                    &route,
                    ferryman_channel::register::Kind::Order,
                    &order,
                )
                .unwrap_or_else(|| order.clone())
            };
            println!(
                "handed in {number} as {agent}: {} file(s) against {}",
                manifest.files.len(),
                &manifest.base[..12.min(manifest.base.len())]
            );
            println!("  {}", folder.display());
        }
        WorkCommand::List { workspace, json } => {
            let route = ferryman_channel::route_for(&here(workspace)?)?;
            let entries = handin::list(&route, &handin::work_dir(&route))?;
            if json {
                println!("{}", serde_json::to_string_pretty(&entries)?);
            } else if entries.is_empty() {
                println!("no hand-ins in {}", handin::work_dir(&route).display());
            } else {
                for entry in &entries {
                    println!(
                        "  {:<24} {:<10} signature {:<11} {} ({} file(s))",
                        entry.order,
                        entry.status.as_str(),
                        entry.signature,
                        entry.agent,
                        entry.files
                    );
                }
            }
        }
        WorkCommand::Accept {
            order,
            workspace,
            no_push,
            force,
        } => {
            let checkout = here(workspace)?;
            let route = ferryman_channel::route_for(&checkout)?;
            let agent = ferryman_ops::identity::resolve(None, &route.attachment)?;
            let identity = signing_identity(&route, &agent)?;
            let applied = handin::accept(
                &route,
                &handin::work_dir(&route),
                &order,
                &identity,
                &checkout,
                !no_push,
                force,
            )?;
            println!(
                "accepted {order}: applied as {}{}",
                &applied.commit[..12.min(applied.commit.len())],
                if applied.pushed {
                    ", pushed"
                } else {
                    ", not pushed"
                }
            );
        }
        WorkCommand::Reject {
            order,
            reason,
            workspace,
            force,
        } => {
            let route = ferryman_channel::route_for(&here(workspace)?)?;
            let agent = ferryman_ops::identity::resolve(None, &route.attachment)?;
            let identity = signing_identity(&route, &agent)?;
            handin::reject(
                &route,
                &handin::work_dir(&route),
                &order,
                &identity,
                &reason,
                force,
            )?;
            println!("rejected {order}: the worker will see why");
        }
        WorkCommand::AdoptVerdicts { workspace, yes } => {
            let route = ferryman_channel::route_for(&here(workspace)?)?;
            let agent = ferryman_ops::identity::resolve(None, &route.attachment)?;
            let identity = signing_identity(&route, &agent)?;
            let found = handin::adopt_verdicts(&route, &handin::work_dir(&route), &identity, yes)?;
            if found.is_empty() {
                println!("no old unsigned verdicts");
            }
            for old in &found {
                println!("  {:<24} {}", old.order, old.kind);
            }
            if !found.is_empty() {
                if yes {
                    println!("signed {} verdict(s) as {agent}", found.len());
                } else {
                    println!(
                        "{} old verdict(s). Check each against `git log` and `ferry work list`, \
                         then run again with --yes to sign them as {agent}.",
                        found.len()
                    );
                }
            }
        }
    }
    Ok(())
}

/// Before a worker's first pass: make sure each project it serves has its work folder
/// and that Syncthing carries it. Idempotent; this is the whole migration (ADR 0023).
fn prepare_work_folders<'a>(
    routes: impl IntoIterator<Item = &'a ferryman_channel::ProjectRoute>,
    report: &impl ferryman_ops::Progress,
) {
    for route in routes {
        match ferryman_channel::handin::ensure_work_ready(route) {
            Ok(ready) => report.info(&format!(
                "{}: hand-in folder {}{} ({})",
                route.project_id,
                ready.path.display(),
                if ready.created { ", created" } else { "" },
                ready.sync
            )),
            Err(error) => report.warn(&format!(
                "{}: could not prepare the hand-in folder: {error:#}",
                route.project_id
            )),
        }
    }
}

/// Sign as `name`, or establish that signing unsigned is honest here.
///
/// # The distinction this exists to draw
///
/// Every signing site in the CLI was written as `if let Ok(identity) =
/// signing_identity(..)`, which computes the refusal and throws it away. The reasoning
/// was sound and is worth keeping: a fleet that has not adopted signing must keep
/// working, so a missing key cannot be fatal.
///
/// But that reasoning covers one case and was applied to two.
///
///   * Nobody in this channel has a published key. Unsigned is the only thing available
///     and everyone reads it as unsigned. Fine.
///   * The roster knows this sender AND carries a key for them, and this machine does
///     not hold it. Sending unsigned "from" them is claiming to be a person whose
///     signature every reader can check, while supplying none.
///
/// The second is what let `ferry channel send --from op` publish a message from a human
/// who was nowhere near it. Not a forgery - readers see `Unsigned` - but the fleet was
/// told something about who spoke, with nothing behind it, and nothing said so.
///
/// So: refuse when the roster can verify this name and we cannot produce it. Otherwise
/// carry on unsigned, exactly as before.
fn sign_as(
    route: &ferryman_channel::ProjectRoute,
    name: &str,
) -> Result<Option<ferryman_channel::AgentIdentity>> {
    match signing_identity(route, name) {
        Ok(identity) => Ok(Some(identity)),
        Err(error) => {
            let known_key = ferryman_channel::read_agent_roster(&route.communications)
                .unwrap_or_default()
                .into_iter()
                .find(|agent| agent.name.eq_ignore_ascii_case(name))
                .and_then(|agent| agent.public_key)
                .is_some_and(|key| !key.is_empty());
            if known_key {
                return Err(error);
            }
            Ok(None)
        }
    }
}

/// Refuse to configure a machine to work as a person.
///
/// # Why this is worth a hard refusal
///
/// An operator identity is a human's: sealed under their password, opened by typing it.
/// A worker's identity is a machine's: a key on disk, usable with nobody present. They are
/// not two flavours of the same thing, and the difference only shows up later.
///
/// `ferry enable --agent operator` was run in eighteen projects. Nothing objected. What
/// followed: every worker in those channels looked for a machine key called `operator`,
/// found none, fell back to the sealed store, and asked for a password - on headless
/// boxes, with nobody there. A fleet spent its nights at a prompt. The configuration was
/// wrong at the moment it was written and stayed silent for as long as it took someone to
/// notice the machines were idle.
///
/// The operator issues work. The machine does it, as itself. Anything that blurs those two
/// produces a signature that says a person did something a machine did, which is also the
/// one claim this project's whole signing scheme exists to keep honest.
fn refuse_person_as_machine(attachment: &std::path::Path, name: &str) -> anyhow::Result<()> {
    let operators = ferryman_server::operators::OperatorStore::new(attachment);
    if !operators.exists(name) {
        return Ok(());
    }
    anyhow::bail!(
        "'{name}' is an operator identity on this machine - a person's, sealed under their \
         password - so a worker cannot sign as it without someone present to type that \
         password.\n\
         \n\
         A machine works under its own name. The operator issues the work; the machine \
         does it, as itself, and the signature says which.\n\
         \n\
         Leave --agent off to use this machine's own name."
    )
}

/// The project a `ferry register` command is about: the given directory, or this one.
fn register_route(workspace: Option<PathBuf>) -> anyhow::Result<ferryman_channel::ProjectRoute> {
    let start = match workspace {
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    ferryman_channel::route_for(&start)
}

fn signing_identity(
    route: &ferryman_channel::ProjectRoute,
    name: &str,
) -> anyhow::Result<ferryman_channel::AgentIdentity> {
    signing_identity_in(&route.attachment, name)
}

/// A person's identity, unlocked once by them for a long-running process that relays what
/// they say - the Telegram bridge. Held in memory for the life of the process and never
/// written: it is not seated as a key file the way a machine's key is.
static HELD_OPERATOR: std::sync::OnceLock<ferryman_channel::AgentIdentity> =
    std::sync::OnceLock::new();

/// The person this process holds, if any.
pub(crate) fn held_operator() -> Option<ferryman_channel::AgentIdentity> {
    HELD_OPERATOR
        .get()
        .map(|held| ferryman_channel::AgentIdentity::from_seed(held.name(), held.seed_bytes()))
}

/// Unlock `name` once, if it is a person on this machine, and hold it for this process.
///
/// Returns whether it was a person. A machine's name is left to its key file, as before.
/// The password is asked for here, at start, with the person at the terminal - or read
/// from FERRYMAN_OPERATOR_PASSWORD - and not again.
pub(crate) fn hold_operator(attachment: &std::path::Path, name: &str) -> anyhow::Result<bool> {
    let operators = ferryman_server::operators::OperatorStore::new(attachment);
    if !operators.exists(name) {
        return Ok(false);
    }
    let identity = operators.login(name, &operator_password(name)?)?;
    let _ = HELD_OPERATOR.set(identity);
    Ok(true)
}

fn signing_identity_in(
    attachment: &std::path::Path,
    name: &str,
) -> anyhow::Result<ferryman_channel::AgentIdentity> {
    if let Some(held) = held_operator().filter(|held| held.name().eq_ignore_ascii_case(name)) {
        return Ok(held);
    }
    if let Some(identity) = ferryman_channel::AgentIdentity::load_existing(name, attachment)? {
        return Ok(identity);
    }
    // A human operator is not a machine, and their key is not stored like one.
    //
    // Machine keys sit in plaintext in `keys/<name>.key`, which is right for an unattended
    // agent: nobody is present to type a password at 3am. An operator is the opposite -
    // they are a *person*, they move between machines, and there IS someone present. So
    // their seed is sealed under their password in `operators/<name>.json`, and only their
    // password opens it.
    //
    // Both halves already existed; nothing joined them. The dashboard could unseal an
    // operator and the CLI could sign as a machine, so `ferry channel send --from op`
    // found no `keys/op.key`, and rather than refusing it published the message UNSIGNED.
    // That is the worst of the three possible answers: it is not a forgery, because a
    // reader sees `Unsigned` - but it is a message claiming to be from a person, carrying
    // no proof, and saying nothing about it. This project's own rule is that a refusal is
    // a message. Silently downgrading is a fourth option nobody chose.
    let operators = ferryman_server::operators::OperatorStore::new(attachment);
    if operators.exists(name) {
        let password = operator_password(name)?;
        return operators.login(name, &password);
    }
    anyhow::bail!(
        "this machine holds no signing key for '{name}', so it cannot sign as '{name}'.\n\
         \n\
         If '{name}' is this machine, run 'ferry channel join --agent {name}' first.\n\
         If '{name}' is you, and your operator identity lives on another machine, carry it \
         here with 'ferry operator export --name {name}' there and 'ferry operator import' \
         here - the file is sealed under your password, so it is safe to move.\n\
         If '{name}' is another machine, run this command there - a key cannot be created \
         on demand, because a second key under a name the roster already knows makes every \
         signature it produces read as an impostor to every other machine."
    )
}

fn operator_command(command: Operator) -> anyhow::Result<()> {
    let here = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };
    match command {
        Operator::Create {
            workspace,
            name,
            this_project_only,
        } => {
            let route = here(workspace)?;
            let store = ferryman_server::operators::OperatorStore::new(&route.attachment);
            let password = new_operator_password(&name)?;
            let identity = ferryman_server::operators::create_operator_identity_scoped(
                &route,
                &store,
                &name,
                &password,
                this_project_only,
            )?;
            println!("created operator '{}'", identity.name());
            println!("  public key  {}", identity.public_key_hex());
            println!(
                "  fingerprint {} (the master sees this beside your name when letting you in)",
                identity.fingerprint()
            );
            if this_project_only {
                println!("  scope       this project only");
            } else {
                println!("  scope       every project on this machine");
            }
            println!("  published to the roster, so the fleet can verify what they sign");
            println!();
            println!("  the password is the only thing that opens this identity: there is no");
            println!("  reset, because nothing on any machine holds a copy of it.");
        }
        Operator::Export {
            workspace,
            name,
            out,
        } => {
            let route = here(workspace)?;
            let store = ferryman_server::operators::OperatorStore::new(&route.attachment);
            let sealed = store.export(&name)?;
            let path = out.unwrap_or_else(|| PathBuf::from(format!("{name}.ferryman-operator")));
            std::fs::write(&path, &sealed)?;
            // Owner-only even though it is sealed. The seal is one password away from a
            // signing identity the whole fleet trusts, and 600k PBKDF2 iterations is a
            // strong online policy and a weak offline one - so it should not be sitting
            // world-readable in a download directory while it waits to be carried.
            ferryman_channel::restrict_to_owner(&path)?;
            println!("wrote {}", path.display());
            println!("  sealed under your password; safe to carry, useless without it");
            println!(
                "  on the other machine:  ferry operator import --file {}",
                path.display()
            );
            println!("  delete it once imported - it is not a backup, your password is");
        }
        Operator::Import {
            workspace,
            file,
            this_project_only,
        } => {
            let route = here(workspace)?;
            let store = ferryman_server::operators::OperatorStore::new(&route.attachment);
            let sealed =
                std::fs::read(&file).with_context(|| format!("read {}", file.display()))?;
            // Check the record against the roster BEFORE installing it.
            //
            // Fang asked for this explicitly and was right to. An operator record
            // whose public key disagrees with the roster is not a usable identity: every
            // signature it produces reads as `KeyChanged` on every other machine, and the
            // person finds out at the moment their approval is rejected rather than at
            // the moment they imported the wrong file. The roster is the fleet's opinion
            // of who this person is, so it is the thing worth checking against.
            let record = ferryman_server::operators::peek(&sealed)?;
            let roster = ferryman_channel::read_agent_roster(&route.communications)?;
            let known = roster
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(&record.name))
                .and_then(|a| a.public_key.clone())
                .filter(|key| !key.is_empty());
            if let Some(known) = &known
                && known != &record.public_key
            {
                anyhow::bail!(
                    "this file is operator '{}' with key {}, but the roster here already \
                     knows '{}' with key {}.\n\
                     \n\
                     Importing it would install an identity every other machine reads as \
                     KeyChanged. Export from the machine whose key the roster already \
                     carries, or settle which key is the real one first.",
                    record.name,
                    record.public_key,
                    record.name,
                    known
                )
            }
            let name = store.import(&sealed, this_project_only)?;
            println!("imported operator '{name}'");
            if this_project_only {
                println!("  for THIS project only; the rest of the machine is unchanged");
            } else {
                println!("  for every project on this machine, present and future");
            }
            println!("  this machine can now sign as '{name}' when you give the password");
            match known {
                Some(key) => println!("  matches the key the roster already trusts: {key}"),
                None => println!(
                    "  note: '{name}' is not in this project's roster yet, so signatures \
                     will read as UnknownSigner until it syncs"
                ),
            }
        }
        Operator::List { workspace } => {
            let route = here(workspace)?;
            let store = ferryman_server::operators::OperatorStore::new(&route.attachment);
            let names = store.names()?;
            if names.is_empty() {
                println!("this machine holds no operator identity for this project");
                println!("  create one    ferry operator create --name <your-name>");
                println!("  or bring yours from another machine:");
                println!("    from a phrase   ferry identity recover");
                println!("    from a file     ferry operator import --file <file>");
            } else {
                for name in names {
                    // Where an identity comes from is the thing a person actually needs
                    // to know here: whether editing this project changes it, and whether
                    // it follows them to the next one.
                    let scope = if store.is_project_local(&name) {
                        "this project only"
                    } else {
                        "this machine"
                    };
                    println!("  {name:<20} {scope}");
                }
            }
        }
    }
    Ok(())
}

/// What `ferry enable` found or did about the operator seed, ready to report.
///
/// Carries the fingerprint - a public key, safe to print anywhere - but never the
/// phrase: the phrase is returned separately and only ever printed by the human
/// report, exactly once.
struct SeedReport {
    /// "created", "present", or "absent".
    state: &'static str,
    /// The operator fingerprint when a seed exists.
    fingerprint: Option<String>,
}

impl SeedReport {
    fn absent() -> Self {
        Self {
            state: "absent",
            fingerprint: None,
        }
    }
}

/// Make sure this machine has an operator seed, creating it when a person is at a
/// terminal and there is none yet (ADR 0016).
///
/// Returns a report for `ferry enable`'s output, and - only when a seed was created
/// just now, which implies interactive - the recovery phrase to show once. An existing
/// seed is used and never replaced, and its phrase is never re-displayed. A
/// non-interactive run never creates a seed: there would be no one to write the phrase
/// down, and a seed whose phrase was never seen is worse than no seed.
fn ensure_operator_seed(
    machine_dir: &std::path::Path,
    interactive: bool,
) -> Result<(SeedReport, Option<String>)> {
    use ferryman_channel::seed::OperatorSeed;
    if let Some(seed) = OperatorSeed::load(machine_dir)? {
        let report = SeedReport {
            state: "present",
            fingerprint: Some(seed.operator_fingerprint()?),
        };
        return Ok((report, None));
    }
    if !interactive {
        return Ok((SeedReport::absent(), None));
    }
    let seed = OperatorSeed::create_in(machine_dir)?;
    let report = SeedReport {
        state: "created",
        fingerprint: Some(seed.operator_fingerprint()?),
    };
    let phrase = ferryman_channel::seed::seed_to_phrase(seed.expose_bytes())?;
    Ok((report, Some(phrase)))
}

/// The `ferry identity` subcommands: the one fingerprint, and recovery from the phrase.
fn identity_command(command: Identity) -> Result<()> {
    match command {
        Identity::Show => identity_show(),
        Identity::Recover { force } => identity_recover(force),
    }
}

fn identity_show() -> Result<()> {
    use ferryman_channel::seed::OperatorSeed;
    let Some(dir) = ferryman_channel::licensing::machine_state_dir() else {
        bail!("this machine has no per-user state directory, so it cannot hold an operator seed");
    };
    match OperatorSeed::load(&dir)? {
        None => {
            println!("This machine has no operator identity yet.");
            println!();
            println!(
                "  To create one:  ferry enable           # at a terminal; write down the phrase"
            );
            println!("  To restore one: ferry identity recover  # from a phrase you already have");
        }
        Some(seed) => {
            println!("  Operator fingerprint");
            println!("  {}", seed.operator_fingerprint()?);
            println!();
            println!("  This is how a colleague verifies, out of band, that they are talking");
            println!("  to you and not someone else. One fingerprint covers every identity");
            println!("  this machine derives from its seed.");
            println!();
            println!("  Agent identities on this machine:");
            let identities = machine_identities(&dir, &seed)?;
            if identities.is_empty() {
                println!("    (none yet)");
            } else {
                for (name, derives) in identities {
                    let how = if derives {
                        "derives from the seed"
                    } else {
                        "does not derive - rotated, or minted before the seed existed"
                    };
                    println!("    {name:<20} {how}");
                }
            }
        }
    }
    Ok(())
}

/// Every signing identity in this machine's keystore, and whether it derives from the
/// seed. Returns (name, derives) sorted by name.
fn machine_identities(
    machine_dir: &std::path::Path,
    seed: &ferryman_channel::seed::OperatorSeed,
) -> Result<Vec<(String, bool)>> {
    let keys = machine_dir.join("keys");
    let Ok(entries) = std::fs::read_dir(&keys) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        // Signing keys are `name.key`; encryption keys are `name.enc.key` and are not
        // identities, so they are skipped here.
        if !file_name.ends_with(".key") || file_name.ends_with(".enc.key") {
            continue;
        }
        let name = file_name.trim_end_matches(".key").to_owned();
        let Ok(encoded) = std::fs::read_to_string(&path) else {
            continue;
        };
        let Ok(bytes) = hex::decode(encoded.trim()) else {
            continue;
        };
        let Ok(bytes) = <[u8; 32]>::try_from(bytes) else {
            continue;
        };
        let actual = ferryman_channel::AgentIdentity::from_seed(&name, bytes).public_key_hex();
        let derives = match seed.signing_identity(&name) {
            Ok(derived) => derived.public_key_hex() == actual,
            Err(_) => false,
        };
        out.push((name, derives));
    }
    out.sort();
    Ok(out)
}

fn identity_recover(force: bool) -> Result<()> {
    use ferryman_channel::seed::OperatorSeed;
    let Some(dir) = ferryman_channel::licensing::machine_state_dir() else {
        bail!("this machine has no per-user state directory, so it cannot hold an operator seed");
    };
    let existing = OperatorSeed::load(&dir)?;
    if existing.is_some() && !force {
        confirm_replacing_seed(&dir)?;
    }
    // Read and validate the phrase BEFORE touching the existing seed, so a typo can
    // never cost a machine its current identity.
    let mut bytes = None;
    for _ in 0..3 {
        let phrase = read_recovery_phrase()?;
        match ferryman_channel::seed::phrase_to_seed(&phrase) {
            Ok(valid) => {
                bytes = Some(valid);
                break;
            }
            Err(err) => eprintln!("{err:#}\n"),
        }
    }
    let Some(bytes) = bytes else {
        bail!("could not read a valid recovery phrase; nothing was changed");
    };
    let seed = OperatorSeed::from_bytes(bytes);
    // A confirmed replacement moves the old seed aside rather than deleting it, so the
    // operator can change their mind. `restore_in` then finds no file and writes fresh.
    if existing.is_some() {
        move_seed_aside(&dir)?;
    }
    seed.restore_in(&dir)?;
    println!("Restored the operator identity from your recovery phrase.");
    println!();
    println!("  Operator fingerprint");
    println!("  {}", seed.operator_fingerprint()?);
    println!();
    println!("  If this matches the fingerprint you wrote down, you are yourself again.");
    println!("  If it does not, you typed a different phrase - run `ferry identity recover`");
    println!("  again.");
    Ok(())
}

/// Confirm, at a terminal, that the operator means to replace an existing seed.
///
/// Refusing is the default: replacing a seed does not re-key anything already on disk,
/// but it changes what every FUTURE identity derives to, so the old phrase would restore
/// strangers. The refusal names the remedy rather than just saying no.
fn confirm_replacing_seed(dir: &std::path::Path) -> Result<()> {
    let path = ferryman_channel::seed::OperatorSeed::path_in(dir);
    if !std::io::stdin().is_terminal() {
        bail!(
            "an operator seed already exists at {} - refusing to replace it.\n\
             \n\
             Replacing a seed changes what every future identity on this machine derives\n\
             to, and the old phrase would then restore strangers. If you are restoring this\n\
             machine from its recovery phrase and mean to replace the existing seed, run:\n\
             \n\
             ferry identity recover --force\n\
             \n\
             That moves the existing seed aside first (it is not deleted).",
            path.display()
        );
    }
    use std::io::Write;
    print!(
        "An operator seed already exists at {}.\n\
         Replacing it changes what every future identity derives to. Replace it? [y/N] ",
        path.display()
    );
    std::io::stdout().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if !matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
        bail!("nothing changed; the existing seed is still in place");
    }
    Ok(())
}

/// Read the recovery phrase from the operator's terminal, hidden.
///
/// Hidden for the same reason the operator password is: a phrase echoed into a pipe or a
/// scrollback is the one secret that forges every identity, and `rpassword` reads the
/// terminal directly rather than stdin.
fn read_recovery_phrase() -> Result<String> {
    if !std::io::stdin().is_terminal() {
        bail!(
            "restoring needs the recovery phrase typed at a terminal, and there is none \
             here - run `ferry identity recover` yourself"
        );
    }
    let phrase = rpassword::prompt_password("Recovery phrase (24 words): ")?;
    let phrase = phrase.trim().to_string();
    if phrase.is_empty() {
        bail!("no phrase given");
    }
    Ok(phrase)
}

/// Move an existing seed aside, preserving it, before a confirmed replacement writes a
/// new one. `restore_in` refuses to clobber, so this is the deliberate gap-closing step.
fn move_seed_aside(dir: &std::path::Path) -> Result<()> {
    let path = ferryman_channel::seed::OperatorSeed::path_in(dir);
    let unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // `rename` overwrites its destination on both platforms, so a bare timestamp is not
    // enough: two recoveries in the same second - or two runs where the clock read failed
    // to the same fallback - would destroy the earlier backup, which is the one thing this
    // function exists to prevent. Walk until the name is free.
    let mut aside = dir.join(format!("operator.seed.before-{unix}.bak"));
    let mut attempt = 1;
    while aside.exists() {
        aside = dir.join(format!("operator.seed.before-{unix}-{attempt}.bak"));
        attempt += 1;
    }
    std::fs::rename(&path, &aside)
        .with_context(|| format!("move {} to {}", path.display(), aside.display()))?;
    // Named out loud, because if the restore that follows fails the machine is left with
    // no seed, and this path is the only way back to the one it had.
    println!("  previous seed kept at {}", aside.display());
    Ok(())
}

/// The password for an operator being created now.
///
/// Typed twice when a person is present, because there is no recovery: nothing on any
/// machine holds a copy of this, so a typo does not lock you out of a service that can
/// mail you a reset - it destroys an identity before it has signed anything.
///
/// Read once from the environment when it is set, and NOT confirmed, because there is
/// nothing to confirm against: a scripted caller cannot mistype twice differently, and
/// asking a machine to repeat itself only turns a headless setup into a hang. It is the
/// same variable the signing path reads, so an unattended machine has one answer to
/// "where does the operator password come from" rather than two.
///
/// `rpassword` reads the terminal directly rather than stdin - correct, because a
/// password echoed into a pipe is a password in a log - which is also why the environment
/// variable is the only way to reach this without a human. Found by trying to script it,
/// and watching it hang.
fn new_operator_password(name: &str) -> anyhow::Result<String> {
    if let Ok(password) = std::env::var("FERRYMAN_OPERATOR_PASSWORD")
        && !password.is_empty()
    {
        return Ok(password);
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        anyhow::bail!(
            "creating operator '{name}' needs a password, and there is no terminal to ask \
             on. Set FERRYMAN_OPERATOR_PASSWORD to create one unattended."
        )
    }
    let first = rpassword::prompt_password(format!("password for new operator '{name}': "))?;
    let second = rpassword::prompt_password("repeat it: ")?;
    if first != second {
        anyhow::bail!("the passwords did not match; nothing was created")
    }
    Ok(first)
}

/// The operator's password, from the environment when unattended, from the terminal when
/// a person is present.
///
/// The environment variable exists because Ferryman's whole point is loops that run with
/// nobody watching, and a prompt in that setting is a hang rather than a question. It is
/// read once, here, and never placed in a child process's environment - `send` signs in
/// this process and passes on the signature, not the secret.
fn operator_password(name: &str) -> anyhow::Result<String> {
    if let Ok(password) = std::env::var("FERRYMAN_OPERATOR_PASSWORD")
        && !password.is_empty()
    {
        return Ok(password);
    }
    if !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        anyhow::bail!(
            "signing as operator '{name}' needs their password, and there is no terminal to \
             ask on. Set FERRYMAN_OPERATOR_PASSWORD for unattended use."
        )
    }
    Ok(rpassword::prompt_password(format!(
        "password for operator '{name}': "
    ))?)
}

fn slug_of(dir: &std::path::Path) -> String {
    let name = dir
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    ferryman_channel::memory::slugify(&name)
}

/// Locate the memory bank: the channel's synced copy first, then the local
/// checkout's, then an explicit override.
fn find_memory_bank(
    start: &std::path::Path,
    route: Option<&ferryman_channel::ProjectRoute>,
) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Some(route) = route {
        candidates.push(route.communications.join("memory-bank"));
        candidates.push(route.attachment.join("memory-bank"));
    }
    candidates.push(start.join("memory-bank"));
    if let Ok(path) = std::env::var("FERREY_MEM_BANK") {
        candidates.push(std::path::PathBuf::from(path));
    }
    candidates.into_iter().find(|path| path.is_dir())
}

/// Locate the durable append-only log, from the most explicit location down.
fn find_durable_log(
    start: &std::path::Path,
    slug: &str,
    route: Option<&ferryman_channel::ProjectRoute>,
) -> Option<std::path::PathBuf> {
    let mut candidates = Vec::new();
    if let Ok(path) = std::env::var("FERRYMAN_MEMORY_FILE") {
        candidates.push(std::path::PathBuf::from(path));
    }
    candidates.push(start.join("memory").join("MEMORY.md"));
    candidates.push(start.join("MEMORY.md"));
    if let Some(route) = route {
        candidates.push(route.workspace.join("memory").join("MEMORY.md"));
        candidates.push(route.workspace.join(slug).join("MEMORY.md"));
    }
    candidates.into_iter().find(|path| path.is_file())
}

/// Measured confidence per agent identity, keyed by the slugified agent name so it
/// matches the roster's profile file names. Built from live review outcomes only;
/// benchmarks carry no identity and are excluded.
fn confidence_by_agent(
    route: Option<&ferryman_channel::ProjectRoute>,
) -> std::collections::BTreeMap<String, String> {
    let Some(route) = route else {
        return Default::default();
    };
    let Ok(stats) = ferryman_channel::learning::agent_stats(route) else {
        return Default::default();
    };
    stats
        .into_iter()
        .map(|s| (ferryman_channel::memory::slugify(&s.engine), s.describe()))
        .collect()
}

fn print_memory_file(heading: &str, path: &std::path::Path) -> Result<()> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    println!("{heading}");
    println!();
    println!("{text}");
    println!();
    Ok(())
}

/// `ferry memory adopt-v1`: re-sign this project's v1 agent profiles for the project.
fn adopt_v1_profiles(workspace: Option<PathBuf>, project: &str) -> Result<()> {
    let start = match workspace {
        Some(path) => path,
        None => std::env::current_dir().context("read the current directory")?,
    };
    let route = ferryman_channel::route_for(&start)?;
    if !route.project_id.eq_ignore_ascii_case(project) {
        bail!(
            "this folder belongs to project '{}', not '{project}'; run it from {project}'s",
            route.project_id
        );
    }
    let me = ferryman_ops::identity::resolve(None, &route.attachment)?;
    match ferryman_channel::master::read_master(&route)? {
        Some(master) if master.master.eq_ignore_ascii_case(&me) => {}
        Some(master) => bail!(
            "only the project's operator adopts profiles: {} is its master, this machine is {me}",
            master.master
        ),
        None => bail!("{project} has no master, so nobody can adopt its profiles"),
    }
    let Some(bank) = ferryman_channel::memory::memory_bank_checked(&route) else {
        bail!("{project}'s memory bank is not inside its channel, so it is not used");
    };
    let mut adopted = 0;
    for (agent, _) in ferryman_channel::memory::list_agent_profiles(&bank) {
        if ferryman_channel::memory::verify_agent_profile_for(
            &bank,
            &route.project_id,
            &agent,
            &route.agents,
        ) == ferryman_channel::SignatureCheck::Valid
        {
            continue; // already this project's
        }
        let Some(identity) =
            ferryman_channel::AgentIdentity::load_existing(&agent, &route.attachment)?
        else {
            println!("skipped {agent}: this machine does not hold its key");
            continue;
        };
        if ferryman_channel::memory::adopt_v1_profile(
            &bank,
            &route.project_id,
            &agent,
            &route.agents,
            &identity,
        )? {
            adopted += 1;
            println!("adopted {agent}");
        } else {
            println!("skipped {agent}: not a v1 profile with a valid signature");
        }
    }
    println!("adopted {adopted} profile(s) into {project}");
    Ok(())
}

/// Append a dated note to one agent's specialization profile, creating the file
/// and its `agents/` directory on first use, then refresh the derived roster.
fn record_agent_profile(
    bank: &std::path::Path,
    project_id: &str,
    agent: &str,
    note: &str,
    identity: &ferryman_channel::AgentIdentity,
) -> Result<()> {
    let path = ferryman_channel::memory::agent_profile_path(bank, agent);
    // The very first record becomes the one-line summary; later records append a
    // dated history line, so the summary stays readable in the roster.
    let fresh = std::fs::read_to_string(&path)
        .map(|text| text.trim().is_empty())
        .unwrap_or(true);
    let line = if fresh {
        note.to_string()
    } else {
        format!("- {} {note}", chrono::Utc::now().format("%Y-%m-%d"))
    };
    ferryman_channel::memory::append_agent_profile_for(bank, project_id, agent, &line, identity)
        .with_context(|| format!("append to {}", path.display()))?;
    let _ = ferryman_channel::memory::regenerate_roster(bank);
    Ok(())
}

/// Print one agent's specialization profile. Returns true when a profile was
/// actually printed (as opposed to the "no profile yet" hint).
fn print_one_agent(bank: Option<&std::path::Path>, agent: &str) -> bool {
    let Some(bank) = bank else {
        return false;
    };
    match ferryman_channel::memory::load_agent_profile(bank, agent) {
        Some(profile) if !profile.trim().is_empty() => {
            println!("## Agent profile — {agent}");
            println!();
            println!("{}", profile.trim_end());
            println!();
            true
        }
        _ => {
            println!("## Agent profile — {agent}");
            println!();
            println!("no profile yet. Create one with:");
            println!("  ferry loadmem --agent {agent} --record \"<what this agent is good at>\"");
            println!();
            false
        }
    }
}

/// Print the chooser: every agent that has a profile, with a one-line summary and
/// (when measured) its confidence. Returns true when at least one profile exists.
fn print_agent_list(
    bank: Option<&std::path::Path>,
    confidence: &std::collections::BTreeMap<String, String>,
) -> bool {
    let Some(bank) = bank else {
        return false;
    };
    let profiles = ferryman_channel::memory::list_agent_profiles(bank);
    if profiles.is_empty() {
        return false;
    }
    println!("## Agents with memory (load one with --agent <name>)");
    println!();
    for (agent, summary) in &profiles {
        let conf = confidence
            .get(agent)
            .map(|c| format!("  [{c}]"))
            .unwrap_or_default();
        if summary.is_empty() {
            println!("  {agent}{conf}");
        } else {
            println!("  {agent:<16} {summary}{conf}");
        }
    }
    println!();
    true
}

/// The interactive chooser: list every agent that has memory, then — on a
/// terminal — ask which one to load. A piped or headless caller just gets the
/// list and no prompt. Returns true when at least one profile was listed.
fn choose_agent(
    bank: Option<&std::path::Path>,
    confidence: &std::collections::BTreeMap<String, String>,
) -> bool {
    let Some(bank) = bank else {
        return false;
    };
    let profiles = ferryman_channel::memory::list_agent_profiles(bank);
    if profiles.is_empty() {
        return false;
    }
    println!("## Agents with memory");
    println!();
    for (index, (agent, summary)) in profiles.iter().enumerate() {
        let conf = confidence
            .get(agent)
            .map(|c| format!("  [{c}]"))
            .unwrap_or_default();
        if summary.is_empty() {
            println!("  {}  {agent}{conf}", index + 1);
        } else {
            println!("  {}  {agent:<16} {summary}{conf}", index + 1);
        }
    }
    println!();

    // Only a terminal can answer; an agent reading this through a pipe just gets
    // the list above and picks its own profile with --agent <name>.
    if !std::io::stdin().is_terminal() {
        return true;
    }

    use std::io::Write;
    print!(
        "load which agent? [1-{}, 'all', or enter to skip]: ",
        profiles.len()
    );
    std::io::stdout().flush().ok();
    let mut line = String::new();
    if std::io::stdin().read_line(&mut line).is_err() {
        return true;
    }
    let line = line.trim();
    if line.is_empty() {
        return true;
    }
    if line.eq_ignore_ascii_case("all") {
        println!();
        for (agent, _) in &profiles {
            print_one_agent(Some(bank), agent);
        }
        return true;
    }
    let Ok(index) = line.parse::<usize>() else {
        return true;
    };
    if index == 0 || index > profiles.len() {
        return true;
    }
    let (agent, _) = &profiles[index - 1];
    println!();
    print_one_agent(Some(bank), agent);
    true
}

fn cost_command(command: Cost) -> Result<()> {
    match command {
        Cost::Rates => {
            println!(
                "  {:<22} {:>10} {:>14}",
                "engine family", "prompt $/M", "completion $/M"
            );
            for (family, prompt, completion) in ferryman_channel::cost::published_rates() {
                println!("  {family:<22} {prompt:>10.2} {completion:>14.2}");
            }
            println!();
            println!("  list prices, dollars per million tokens; unknown engines fall back");
            println!("  to the default row. `ferry cost plan` prices a whole project.");
        }
        Cost::Plan {
            prompt,
            prompt_file,
            tasks,
            workspace,
        } => {
            let prompt = resolve_prompt(prompt, prompt_file)?;
            let (tasks, prompt_tokens, completion_tokens) =
                ferryman_channel::cost::estimate_project_tokens(&prompt, tasks);
            let route = match &workspace {
                Some(path) => Some(ferryman_channel::route_for(path)?),
                None => None,
            };
            let rates = match &route {
                Some(r) => ferryman_channel::cost::Rates::load(r),
                None => ferryman_channel::cost::Rates::defaults(),
            };
            println!("project scope  ~{tasks} tasks");
            println!(
                "               ~{prompt_tokens} prompt + ~{completion_tokens} completion tokens total \
                 ({} + {} per task, ×{} revisions)",
                ferryman_channel::cost::PROMPT_TOKENS_PER_TASK,
                ferryman_channel::cost::COMPLETION_TOKENS_PER_TASK,
                ferryman_channel::cost::REVISION_FACTOR
            );
            println!();
            println!("  {:<22} {:>12}  quality", "engine", "est. cost");
            for (family, _, _) in ferryman_channel::cost::published_rates() {
                let key = family.split_whitespace().next().unwrap_or(family);
                let cost = ferryman_channel::cost::project_cost(
                    &rates,
                    key,
                    prompt_tokens,
                    completion_tokens,
                );
                let (quality, measured, total, accepted) = match &route {
                    Some(r) => ferryman_channel::cost::effective_quality(r, &rates, key),
                    None => (rates.quality_for(key), false, 0, 0),
                };
                let qs = if measured {
                    format!(
                        "{} ({quality:.2} · {accepted}/{total} accepted)",
                        ferryman_channel::cost::quality_label(quality)
                    )
                } else {
                    format!(
                        "{} ({quality:.2})",
                        ferryman_channel::cost::quality_label(quality)
                    )
                };
                println!("  {family:<22} ${cost:>11.2}  {qs}");
            }
            println!();
            println!("  an estimate, not a bid — recorded spend is in `ferry cost project`.");
            println!("  quality is measured confidence where this project has run that engine,");
            println!("  and a static model-capability hint otherwise.");
        }
        Cost::Project { workspace } => {
            let start = match workspace {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            let route = ferryman_channel::route_for(&start)?;
            let costs = ferryman_channel::cost::engine_costs(&route)?;
            if costs.is_empty() {
                println!("no recorded usage yet; runs and reviews populate this over time");
                return Ok(());
            }
            let mut total = 0.0;
            println!(
                "  {:<16} {:>5} {:>8} {:>12} {:>12} {:>10}",
                "engine", "runs", "accepted", "prompt tok", "completion", "cost"
            );
            for c in &costs {
                total += c.estimated_cost_usd;
                println!(
                    "  {:<16} {:>5} {:>8} {:>12} {:>12} ${:>9.4}",
                    c.engine,
                    c.runs,
                    c.accepted,
                    c.prompt_tokens,
                    c.completion_tokens,
                    c.estimated_cost_usd
                );
            }
            println!(
                "  {:<16} {:>5} {:>8} {:>12} {:>12} ${:>9.4}",
                "total", "", "", "", "", total
            );
        }
    }
    Ok(())
}

/// Resolve a prompt from --prompt, --prompt-file, or piped stdin, in that order.
fn resolve_prompt(prompt: Option<String>, prompt_file: Option<PathBuf>) -> Result<String> {
    if let Some(prompt) = prompt {
        return Ok(prompt);
    }
    if let Some(path) = prompt_file {
        return std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()));
    }
    if !std::io::stdin().is_terminal() {
        use std::io::Read;
        let mut text = String::new();
        std::io::stdin().read_to_string(&mut text)?;
        if !text.trim().is_empty() {
            return Ok(text);
        }
    }
    bail!("no prompt given; use --prompt, --prompt-file, or pipe one in on stdin")
}

/// Read `KEY=value` out of a `.env` file without the value touching anything else.
///
/// Accepts the shapes people actually write: an optional `export `, spaces around `=`,
/// a value in single or double quotes, and a trailing `# comment` on an unquoted value.
/// The last matching line wins, as dotenv loaders do.
fn read_env_value(file: &Path, key: &str) -> Result<String> {
    let text = std::fs::read_to_string(file).with_context(|| format!("read {}", file.display()))?;
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").unwrap_or(line).trim_start();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        if k.trim() != key {
            continue;
        }
        let v = v.trim();
        let value = if let Some(inner) = v.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
            inner.to_string()
        } else if let Some(inner) = v.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
            inner.to_string()
        } else {
            v.split(" #").next().unwrap_or(v).trim().to_string()
        };
        found = Some(value);
    }
    match found {
        Some(value) if !value.is_empty() => Ok(value),
        Some(_) => bail!("{key} in {} is empty", file.display()),
        None => bail!("no {key}= line in {}", file.display()),
    }
}

/// Quote a value for a `.env` line only when it needs it.
fn env_quote(value: &str) -> String {
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':' | '+' | '='))
    {
        value.to_string()
    } else {
        format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
    }
}

/// Whether a secret name is a label rather than a pasted key: `NVIDIA_API_KEY`, not
/// `nvapi-...`. A key in this slot would become a file name in the channel, which
/// syncs in plain text to every machine.
fn secret_name_ok(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_uppercase())
        && name.len() <= 64
        && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// Every recipient must be on this channel's roster with an encryption key, checked
/// before the value is asked for. Names the ones that can receive, so the fix is
/// on screen.
fn check_secret_recipients(
    route: &ferryman_channel::ProjectRoute,
    recipients: &[String],
) -> Result<()> {
    if recipients.is_empty() {
        bail!("say who can use it: --to <agent>[,<agent>...]");
    }
    let roster = ferryman_channel::read_agent_roster(&route.communications)?;
    let can: Vec<&str> = roster
        .iter()
        .filter(|a| a.encryption_key.is_some())
        .map(|a| a.name.as_str())
        .collect();
    let missing: Vec<&String> = recipients
        .iter()
        .filter(|r| !can.iter().any(|c| c.eq_ignore_ascii_case(r)))
        .collect();
    if !missing.is_empty() {
        bail!(
            "cannot seal to {} on project '{}': not on this channel, or no encryption key \
             published. agents that can receive here: {}. nothing was asked for or saved",
            missing
                .iter()
                .map(|s| s.as_str())
                .collect::<Vec<_>>()
                .join(", "),
            route.project_id,
            if can.is_empty() {
                "none".to_string()
            } else {
                can.join(", ")
            }
        );
    }
    Ok(())
}

fn read_secret_value(name: &str, recipients: &[String], project: &str) -> Result<String> {
    if std::io::stdin().is_terminal() {
        eprintln!();
        eprintln!(
            "sealing {name} for {} on project '{project}'.",
            recipients.join(", ")
        );
        eprintln!();
        eprintln!("paste the key now, then press Enter.");
        eprintln!("  - nothing will show while you paste. that is normal.");
        eprintln!("  - linux terminal: Ctrl+Shift+V. windows: right-click or Ctrl+V. mac: Cmd+V.");
        eprintln!("  - paste only the key, not {name}=");
        eprintln!();
        let value = rpassword::prompt_password(format!("{name}: "))?;
        let value = value.trim_end_matches(['\r', '\n']).to_string();
        if value.is_empty() {
            bail!("nothing was pasted, so nothing was saved. run the same command again");
        }
        if value.contains(['\r', '\n']) {
            bail!(
                "the key has a line break in it, so nothing was saved. copy just the key and run again"
            );
        }
        if value.starts_with(&format!("{name}=")) {
            bail!("paste only the key, without {name}=. nothing was saved");
        }
        return Ok(value);
    }
    use std::io::Read;
    let mut value = String::new();
    std::io::stdin().read_to_string(&mut value)?;
    let value = value.trim_end_matches(['\n', '\r']).to_string();
    if value.is_empty() {
        bail!("a secret value cannot be empty");
    }
    Ok(value)
}

fn secret_command(route: &ferryman_channel::ProjectRoute, command: SecretCommand) -> Result<()> {
    match command {
        SecretCommand::Set {
            name,
            to,
            signer,
            from_env,
            env_file,
        } => {
            let signer_name = match signer {
                Some(s) => s,
                None => ferryman_ops::identity::resolve(None, &route.attachment)?,
            };
            // Everything that can be wrong is checked before the value is asked for:
            // a mistake found after someone has pasted a key means pasting it again.
            if !secret_name_ok(&name) {
                bail!(
                    "the secret name must be a label like DEEPSEEK_API_KEY (capitals, digits, _).\n\
                     nothing was saved. if you typed the key itself there, clear it from your \
                     terminal history; the key is asked for after you press Enter, never on \
                     this line"
                );
            }
            let recipients: Vec<String> = to
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            check_secret_recipients(route, &recipients)?;
            // Signing is not optional for a secret: an unsigned envelope is a
            // forged one. `signing_identity` refuses when this machine cannot
            // sign as the named identity rather than silently downgrading.
            let identity = signing_identity(route, &signer_name)?;
            let value = match from_env {
                Some(key) => {
                    let key = if key.is_empty() { name.clone() } else { key };
                    let file = env_file.unwrap_or_else(|| route.workspace.join(".env"));
                    read_env_value(&file, &key)?
                }
                None => read_secret_value(&name, &recipients, &route.project_id)?,
            };
            let path = ferryman_channel::secrets::set_secret(
                route,
                &identity,
                &name,
                &value,
                &recipients,
            )?;
            println!();
            println!("done: {name} is sealed.");
            println!("  who can use it  {}", recipients.join(", "));
            println!("  project         {}", route.project_id);
            println!("  signed by       {signer_name}");
            println!("  file            {}", path.display());
            println!("it reaches the other machines through the channel on its own.");
        }
        SecretCommand::List => {
            let summaries = ferryman_channel::secrets::list_secrets(route)?;
            if summaries.is_empty() {
                println!("no secrets in this channel");
                return Ok(());
            }
            for s in summaries {
                println!(
                    "{:<24} -> {}  [{}]  by {}  {}",
                    s.name,
                    s.recipients.join(","),
                    s.signature,
                    s.signed_by.as_deref().unwrap_or("nobody"),
                    s.created_at
                );
            }
        }
        SecretCommand::Get { name, env, key } => {
            let agent = ferryman_ops::identity::resolve(None, &route.attachment)?;
            let Some(identity) = ferryman_channel::secrets::EncryptionIdentity::load_existing(
                &agent,
                &route.attachment,
            )?
            else {
                bail!(
                    "this machine's agent ('{agent}') has no encryption key; \
                     run 'ferry channel join' on this machine first"
                );
            };
            let value = ferryman_channel::secrets::open_secret(route, &name, &identity)?;
            if env {
                let key = key.unwrap_or_else(|| name.clone());
                println!("{key}={}", env_quote(&value));
            } else {
                println!("{value}");
            }
        }
        SecretCommand::Reseal { name, to, signer } => {
            let me = ferryman_ops::identity::resolve(signer, &route.attachment)?;
            let add: Vec<String> = to
                .split(',')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            check_secret_recipients(route, &add)?;
            let identity = signing_identity(route, &me)?;
            let Some(holder) = ferryman_channel::secrets::EncryptionIdentity::load_existing(
                &me,
                &route.attachment,
            )?
            else {
                bail!("'{me}' has no encryption key, so it cannot read '{name}' to reseal it");
            };
            let all = ferryman_channel::secrets::reseal(route, &identity, &name, &holder, &add)?;
            println!("done: {name} is sealed to {}", all.join(", "));
        }
        SecretCommand::Rm { name } => {
            if ferryman_channel::secrets::remove_secret(route, &name)? {
                println!("removed secret '{name}'");
            } else {
                println!("no secret named '{name}'");
            }
        }
    }
    Ok(())
}

fn files_command(route: &ferryman_channel::ProjectRoute, command: FilesCommand) -> Result<()> {
    use ferryman_channel::order_files;
    match command {
        FilesCommand::List { json } => {
            let held = order_files::stored(route)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&held)?);
                return Ok(());
            }
            if held.is_empty() {
                println!("no order has files in this channel");
                return Ok(());
            }
            for order in &held {
                println!(
                    "{:<24} {:>3} file(s) {:>12} bytes  {:<18} {}",
                    order.order_id,
                    order.files,
                    order.bytes,
                    order.state,
                    order.expires_at.map_or_else(
                        || "kept while the order is live".to_string(),
                        |at| format!("removed after {}", at.format("%Y-%m-%d %H:%M UTC"))
                    )
                );
            }
        }
        FilesCommand::Show { order, json } => {
            let order = ferryman_channel::register::resolve_order(route, &order);
            let task = ferryman_channel::read_task(route, &order)
                .with_context(|| format!("there is no readable order {order}"))?;
            let rows = order_files::view(route, &task.order);
            if json {
                println!("{}", serde_json::to_string_pretty(&rows)?);
                return Ok(());
            }
            if rows.is_empty() {
                println!("order {order} carries no files");
                return Ok(());
            }
            println!("order {order}");
            for row in &rows {
                let text = |key: &str| row[key].as_str().unwrap_or("").to_string();
                println!(
                    "  {:<28} {:>12} bytes  {:<8} {}{}",
                    text("name"),
                    row["size"].as_u64().unwrap_or(0),
                    text("status"),
                    text("sha256"),
                    if row["sealed"].as_bool().unwrap_or(false) {
                        "  sealed"
                    } else {
                        ""
                    }
                );
                let to: Vec<&str> = row["delivered_to"]
                    .as_array()
                    .map(|list| list.iter().filter_map(serde_json::Value::as_str).collect())
                    .unwrap_or_default();
                if to.is_empty() {
                    println!("      not delivered yet");
                } else {
                    println!("      delivered to {}", to.join(", "));
                }
            }
            if let Some(removed) = order_files::removal_of(route, &order) {
                println!(
                    "  removed from the channel by {} at {}: {}",
                    removed.agent,
                    removed.at.to_rfc3339(),
                    removed.reason
                );
            }
        }
        FilesCommand::Gc { dry_run, agent } => {
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(route, &agent)?;
            let report = order_files::gc(route, &identity, chrono::Utc::now(), dry_run)?;
            for (id, files, bytes) in &report.removed {
                println!(
                    "{} {id}: {files} file(s), {bytes} bytes",
                    if dry_run { "would remove" } else { "removed" }
                );
            }
            for (id, why) in &report.kept {
                println!("kept {id}: {why}");
            }
            if report.removed.is_empty() {
                println!("nothing past its retention");
            }
        }
        FilesCommand::Policy {
            max_file_mb,
            max_order_mb,
            retention_days,
            archive_after_days,
            agent,
        } => {
            let (mut policy, _) =
                ferryman_channel::policy::effective(&route.communications, &route.project_id);
            if max_file_mb.is_none()
                && max_order_mb.is_none()
                && retention_days.is_none()
                && archive_after_days.is_none()
            {
                let limits = order_files::limits(route);
                let mb = |bytes: u64| bytes / (1024 * 1024);
                println!("per file     {} MB", mb(limits.max_file));
                println!("per order    {} MB", mb(limits.max_order));
                println!(
                    "kept         {} days after the order is done or reviewed",
                    limits.retention_days
                );
                println!(
                    "archived     acknowledged messages after {} days",
                    ferryman_channel::compaction::archive_after_days(route)
                );
                return Ok(());
            }
            policy.files.archive_after_days =
                archive_after_days.or(policy.files.archive_after_days);
            policy.files.max_file_mb = max_file_mb.or(policy.files.max_file_mb);
            policy.files.max_order_mb = max_order_mb.or(policy.files.max_order_mb);
            policy.files.retention_days = retention_days.or(policy.files.retention_days);
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(route, &agent)?;
            let changed = ferryman_channel::policy::set_policy(
                &route.communications,
                &route.project_id,
                Some(policy),
                &identity,
            )?;
            println!(
                "{}",
                if changed {
                    "signed into the engine policy; it reaches every machine through the channel"
                } else {
                    "already so"
                }
            );
        }
    }
    Ok(())
}

fn channel(command: Channel) -> Result<()> {
    let here = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };

    match command {
        Channel::Secret { workspace, command } => {
            let route = here(workspace)?;
            secret_command(&route, command)?;
        }
        Channel::Files { workspace, command } => {
            let route = here(workspace)?;
            files_command(&route, command)?;
        }
        Channel::Ttl { command } => ttl_command(command)?,
        Channel::Expire { workspace, dry_run } => {
            let route = here(workspace)?;
            print_expiry(&ferryman_channel::ttl::expire(
                &route,
                chrono::Utc::now(),
                dry_run,
            )?);
        }
        Channel::Status { workspace } => {
            let route = here(workspace)?;
            let (outbox, acknowledgements, oldest, quarantined) =
                ferryman_channel::filesystem_metrics(&route)?;
            let messages = ferryman_channel::list_messages(&route)?;
            println!("project        {}", route.project_id);
            println!("channel        {}", route.communications.display());
            println!(
                "mode           {}",
                if route.is_team() {
                    "team (master-gated)"
                } else {
                    "single-agent / unmanaged"
                }
            );
            // What carries the channel off this machine. An iroh-only channel (`ferry enable
            // --no-syncthing`) has a folder id in its bridge.toml all the same, so naming it
            // as the transport would be wrong.
            let carried = lane::carried_by_iroh(&route);
            if let Some(carried) = &carried {
                println!("transport      iroh lane, endpoint {}", carried.endpoint_id);
                println!("               {}", carried.describe());
            }
            println!(
                "syncthing      {}",
                if route.shared_remote.is_empty() {
                    "(no folder id configured)".to_string()
                } else if carried.is_some()
                    && ferryman_channel::syncthing_channel_state(&route).is_none()
                {
                    "not used for this channel (Syncthing has no folder for it)".to_string()
                } else {
                    format!("folder '{}'", route.shared_remote)
                }
            );
            println!(
                "git backstop   {}",
                if route.git_remote.is_empty() {
                    "(none; Syncthing-only)".to_string()
                } else {
                    route.git_remote.clone()
                }
            );
            println!(
                "head agent     {}",
                head_line(&route.communications, &route.project_id)
            );
            println!("messages       {}", messages.len());
            println!("outbox         {outbox} waiting, {acknowledgements} acknowledgements");
            if let Some(age) = oldest {
                println!("oldest queued  {age}s");
            }
            if quarantined > 0 {
                println!("quarantined    {quarantined} (inspect before retrying)");
            }
            print_order_progress(&route)?;
        }

        Channel::Seat {
            comms,
            agent,
            role,
            dry_run,
        } => {
            // `fleet_under` deliberately excludes a channel whose configured agent has
            // no key there. That is exactly the state `seat` exists to repair, so using
            // the fleet's *served* list here made the repair command skip its targets.
            // Discover routable channels directly; a malformed channel is still named
            // and skipped, but a valid channel with no local identity remains eligible.
            let mut paths: Vec<PathBuf> = std::fs::read_dir(&comms)
                .with_context(|| format!("read {}", comms.display()))?
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.join(".ferryman").is_dir())
                .collect();
            paths.sort();
            let mut routes = Vec::new();
            for path in paths {
                match ferryman_channel::route_for(&path) {
                    Ok(route) => routes.push(route),
                    Err(error) => println!("  skipping {}: {error:#}", path.display()),
                }
            }
            if routes.is_empty() {
                bail!("no Ferryman channels under {}", comms.display());
            }
            // Whose key, resolved once against a channel that has one. Resolving per
            // channel would let a machine seat two different names in one pass.
            let name = ferryman_ops::identity::resolve(agent, &routes[0].attachment)?;
            let Some(identity) = routes.iter().find_map(|route| {
                ferryman_channel::AgentIdentity::load_existing(&name, &route.attachment)
                    .ok()
                    .flatten()
            }) else {
                bail!(
                    "this machine holds no key for '{name}' in any channel under {}. Join \
                     once, in any one of them, and then seat it in the rest - a key cannot \
                     be created here, because a second key under a name the roster already \
                     knows makes every signature it produces read as an impostor.",
                    comms.display()
                )
            };
            println!("seating '{name}' ({})", identity.public_key_hex());
            let mut seated = 0;
            for route in &routes {
                let held =
                    ferryman_channel::AgentIdentity::load_existing(&name, &route.attachment)?;
                if held.is_some() {
                    println!("  {}  already has it", route.project_id);
                    continue;
                }
                if dry_run {
                    println!("  {}  would seat and publish", route.project_id);
                    continue;
                }
                let published = ferryman_channel::AgentRoute {
                    name: name.clone(),
                    role: role.clone(),
                    capabilities: Vec::new(),
                    public_key: None,
                    encryption_key: None,
                };
                match identity.seat_in(&route.attachment).and_then(|()| {
                    ferryman_channel::register_agent_key(route, &published, &identity)
                }) {
                    Ok(_) => {
                        println!("  {}  seated and published", route.project_id);
                        seated += 1;
                    }
                    // Named and stepped over. The case that fails here is a roster that
                    // already knows this name under another key, which is a conflict worth
                    // seeing rather than a reason to abandon the other channels.
                    Err(error) => println!("  {}  refused: {error}", route.project_id),
                }
            }
            if dry_run {
                println!("nothing was written");
            } else {
                println!("seated in {seated} channel(s)");
            }
        }
        Channel::Retire { comms, agent } => {
            // Default to the folder this channel lives in: running `ferry channel retire`
            // from inside a project should find the whole fleet, not just this project.
            let comms = comms.unwrap_or_else(|| {
                std::env::current_dir()
                    .ok()
                    .and_then(|cwd| cwd.parent().map(|parent| parent.to_path_buf()))
                    .unwrap_or_else(|| PathBuf::from("."))
            });
            let fleet = ferryman_ops::agent::fleet_under(&comms)?;
            if fleet.served.is_empty() {
                bail!("no Ferryman channels under {}", comms.display());
            }
            // Refuse while that worker is alive on this machine. Retiring is for a holder
            // that is gone, not one that is mid-task.
            let mut live = Vec::new();
            for (route, _) in &fleet.served {
                if ferryman_ops::agent::worker_alive(&route.attachment, &agent) {
                    live.push(route.project_id.clone());
                }
            }
            if !live.is_empty() {
                bail!(
                    "refusing to retire '{agent}': a worker is alive on this machine in {}",
                    live.join(", ")
                );
            }
            let mut released = 0;
            let mut tasks = 0;
            for (route, _) in &fleet.served {
                // The releaser is this machine, resolved the same way every other
                // command resolves an acting identity - so the record says who retired
                // the name, not merely that someone did.
                let releaser = ferryman_ops::identity::resolve(None, &route.attachment)?;
                let identity = signing_identity(route, &releaser)?;
                for task in ferryman_channel::list_tasks(route)? {
                    if task.holder() != Some(agent.as_str()) {
                        continue;
                    }
                    // Only a claim that is actually holding the task - no result yet - is
                    // released. A claim beside a finished task is history, not a hold.
                    if task.latest_revision().is_some() {
                        continue;
                    }
                    tasks += 1;
                    match ferryman_channel::release_claim(
                        route,
                        &task.order.id,
                        &agent,
                        &releaser,
                        "retired",
                        &identity,
                    ) {
                        Ok(_) => {
                            println!(
                                "  {}: released {}'s claim on {}",
                                route.project_id, agent, task.order.id
                            );
                            released += 1;
                        }
                        Err(error) => {
                            println!(
                                "  {}: refused {}: {error:#}",
                                route.project_id, task.order.id
                            );
                        }
                    }
                }
            }
            println!("retired '{agent}': released {released} of {tasks} held claim(s)");
        }
        Channel::Join {
            workspace,
            name,
            role,
            capabilities,
            mcp,
        } => {
            let route = here(workspace)?;
            // Joining is where a machine takes a name. The same rule as `enable`: it may
            // not take a person's.
            if let Some(name) = &name {
                refuse_person_as_machine(&route.attachment, name)?;
            }
            let agent_name = ferryman_ops::identity::resolve(name, &route.attachment)?;
            // The encryption key is the recipient half of sealed secrets: X25519,
            // kept beside the signing key, never synced. Generated at join so this
            // machine can be a recipient the moment it is registered.
            let encryption = ferryman_channel::secrets::EncryptionIdentity::load_or_create(
                &agent_name,
                &route.attachment,
            )?;
            let agent = ferryman_channel::AgentRoute {
                name: agent_name,
                role,
                capabilities: {
                    let mut caps: Vec<String> = capabilities
                        .split(',')
                        .map(str::trim)
                        .filter(|value| !value.is_empty())
                        .map(ToString::to_string)
                        .collect();
                    if mcp
                        && !caps
                            .iter()
                            .any(|c| c == ferryman_channel::discovery::MCP_CAPABILITY)
                    {
                        caps.push(ferryman_channel::discovery::MCP_CAPABILITY.to_string());
                    }
                    caps
                },
                public_key: None,
                encryption_key: Some(encryption.public_key_hex()),
            };
            // The private key is created here and stays in the attachment, which is
            // machine-local and outside the folder Syncthing carries. Only the public
            // half is published.
            //
            // This is the ONLY place in the CLI that may create a key, and the only one that
            // still calls `load_or_create`. Joining is by definition the act of establishing
            // this machine's own identity; every other command signs as an identity that must
            // already exist, and uses `signing_identity` so a missing key is a refusal rather
            // than a forgery. `register_agent_key` refuses to republish a name under a
            // different key, so joining twice cannot silently take a name over either.
            let identity =
                ferryman_channel::AgentIdentity::load_or_create(&agent.name, &route.attachment)?;
            let path = ferryman_channel::register_agent_key(&route, &agent, &identity)?;
            println!("registered '{}' as {}", agent.name, path.display());
            println!("  public key  {}", identity.public_key_hex());
            println!(
                "  fingerprint {} (the master sees this beside your name when letting you in)",
                identity.fingerprint()
            );
            println!(
                "  private key stays in {}",
                route.attachment.join("keys").display()
            );
            println!("it will appear on the other machines once Syncthing carries the folder");
        }

        Channel::Expect {
            workspace,
            name,
            role,
            capabilities,
            mcp,
        } => {
            let route = here(workspace)?;
            let mut capabilities: Vec<String> = capabilities
                .split(',')
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .map(ToString::to_string)
                .collect();
            if mcp
                && !capabilities
                    .iter()
                    .any(|c| c == ferryman_channel::discovery::MCP_CAPABILITY)
            {
                capabilities.push(ferryman_channel::discovery::MCP_CAPABILITY.to_string());
            }
            let path =
                ferryman_channel::register_expected_agent(&route, &name, &role, &capabilities)?;
            println!("reserved '{name}' as {role}; it can now receive messages");
            println!("  written to {}", path.display());
            println!("  when the real '{name}' registers, its key binds to this name");
        }

        Channel::Agents { workspace, json } => {
            let route = here(workspace)?;
            if json {
                let manifest = ferryman_channel::discovery::manifest(&route)?;
                println!("{}", serde_json::to_string_pretty(&manifest)?);
            } else {
                if route.agents.is_empty() {
                    println!("no agents registered yet - run `ferry channel join`");
                }
                let claimants = ferryman_channel::discovery::mcp_agents(&route);
                if claimants.len() > 1 {
                    eprintln!(
                        "warning: {} agents claim the mcp capability ({}); '{}' is the effective MCP agent",
                        claimants.len(),
                        claimants
                            .iter()
                            .map(|a| a.name.as_str())
                            .collect::<Vec<_>>()
                            .join(", "),
                        ferryman_channel::discovery::mcp_agent(&route)
                            .map(|a| a.name.as_str())
                            .unwrap_or("")
                    );
                }
                for agent in &route.agents {
                    println!(
                        "  {:<20} role={:<12} {}{}",
                        agent.name,
                        agent.role,
                        if ferryman_channel::discovery::is_mcp(agent) {
                            "mcp "
                        } else {
                            ""
                        },
                        agent.capabilities.join(",")
                    );
                }
            }
        }

        Channel::Send {
            workspace,
            from,
            to,
            body,
            reply_expected,
        } => {
            let route = here(workspace)?;
            let sender = ferryman_ops::identity::resolve(from, &route.attachment)?;
            // A body that looks like JSON is kept as JSON; anything else is text. Guessing
            // wrong in either direction would be worse than being explicit about the rule.
            let payload = if body.trim_start().starts_with('{') {
                serde_json::from_str(&body).context("--body looked like JSON but did not parse")?
            } else {
                json!({ "text": body })
            };
            let mut message = ferryman_channel::Message::new(
                route.project_id.clone(),
                sender.clone(),
                to,
                "text/plain",
                payload,
                reply_expected,
                None,
            );
            // Sign it if this agent has a key. Unsigned still works - a fleet that has
            // not adopted signing keeps running - but anything that has joined gets
            // attribution for free, which is the point: on a team, every contribution
            // carries a fingerprint.
            if let Some(identity) = sign_as(&route, &sender)? {
                identity.sign(&mut message);
            }
            // A channel the iroh lane carries is not Syncthing's: do not ask Syncthing about
            // it (that is a wait on a service that may not even run here) and say so.
            let carried = lane::carried_by_iroh(&route);
            let mut engine = match &carried {
                Some(_) => ferryman_channel::system_delivery_engine_carried("iroh"),
                None => ferryman_channel::system_delivery_engine(),
            };
            let receipt = engine.send(&route, &message)?;
            println!("{}", serde_json::to_string_pretty(&receipt)?);
            // The receipt says the file was written. Whether it can leave this machine is
            // a different question, and the one a person sending a message means.
            if let Some(carried) = &carried {
                eprintln!(
                    "saved; {}. It is read once the recipient acknowledges it (ferry channel \
                     inbox --agent {})",
                    carried.describe(),
                    message.recipient
                );
            } else {
                match ferryman_ops::syncthing::channel_sync(&route) {
                    ferryman_ops::syncthing::ChannelSync::Synced => eprintln!(
                        "saved; Syncthing carries it to the other machines. It is read once the \
                     recipient acknowledges it (ferry channel inbox --agent {})",
                        message.recipient
                    ),
                    ferryman_ops::syncthing::ChannelSync::Split { syncs } => eprintln!(
                        "NOT SENT: saved on this machine only. This workspace reads {} but \
                     Syncthing syncs {}. Run `ferry doctor --fix` here, then send again",
                        route.communications.display(),
                        syncs.display()
                    ),
                    ferryman_ops::syncthing::ChannelSync::Unknown => eprintln!(
                        "saved on this machine. Syncthing could not confirm it syncs this \
                     channel, so it may not leave; run `ferry doctor` to check"
                    ),
                }
            }
        }

        Channel::Inbox {
            workspace,
            agent,
            all,
        } => {
            let route = here(workspace)?;
            // An inbox for a name nobody registered is not empty, it is a typo. Printing
            // `[]` for both makes a misspelled name indistinguishable from silence.
            let roster = ferryman_channel::read_agent_roster(&route.communications)?;
            if !roster.iter().any(|entry| entry.name == agent) {
                let known = roster
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ");
                bail!(
                    "no agent called '{agent}' has joined this channel{}",
                    if known.is_empty() {
                        "; nobody has joined yet".to_string()
                    } else {
                        format!("; the roster has: {known}")
                    }
                )
            }
            let messages = if all {
                ferryman_channel::list_messages_with_archive(&route)?
            } else {
                ferryman_channel::list_messages(&route)?
            };
            let mine: Vec<_> = messages
                .into_iter()
                // Case-insensitive against what is STORED: messages written before names
                // were folded carry whatever spelling their sender used, and they are
                // still addressed to this agent.
                .filter(|m| m.recipient.eq_ignore_ascii_case(&agent) || m.recipient == "all")
                .filter(|m| all || !ferryman_channel::is_acknowledged(&route, &m.id))
                .map(|m| {
                    let verdict = ferryman_channel::verify_message(&m, &route.agents);
                    serde_json::json!({ "message": m, "signature": format!("{verdict:?}") })
                })
                .collect();
            if mine.is_empty() {
                println!("nothing waiting for {agent}");
            } else {
                println!("{}", serde_json::to_string_pretty(&mine)?);
            }
        }

        Channel::Order {
            workspace,
            agent,
            id,
            to,
            task,
            task_file,
            requires_review,
            require,
            requires_approval,
            depends_on,
            touches,
            allow_overlap,
            priority,
            interface,
            result_schema,
            kind,
            needs,
            size,
            min_context_k,
            file,
            seal_to,
        } => {
            let route = here(workspace)?;
            let issuer = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            // Before anything is staged or signed: a refusal leaves nothing behind.
            let recipient = to
                .as_deref()
                .map(|name| ferryman_channel::recipient::resolve(&route, name, chrono::Utc::now()))
                .transpose()?;
            let needs = Some(ferryman_channel::work::ExplicitNeeds {
                modalities: needs,
                kind,
                size,
                min_context_k,
                ..ferryman_channel::work::ExplicitNeeds::default()
            })
            .filter(|needs| !needs.is_empty());
            if let Some(k) = min_context_k {
                ferryman_channel::capability::check_context_k(k).context("--min-context-k")?;
            }
            let schema = result_schema
                .as_deref()
                .map(read_shape_file)
                .transpose()
                .context("--result-schema")?;
            let task = match (task, task_file) {
                (Some(task), _) => task,
                (None, Some(path)) if path.as_os_str() == "-" => {
                    let mut buffer = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                        .context("read the order from standard input")?;
                    buffer
                }
                (None, Some(path)) => std::fs::read_to_string(&path)
                    .with_context(|| format!("read the order from {}", path.display()))?,
                // clap's `required_unless_present` makes this unreachable; refusing an
                // empty order beats issuing one nobody can act on.
                (None, None) => bail!("give the work with --task or --task-file"),
            };
            if task.trim().is_empty() {
                bail!("an order with no work in it cannot be acted on")
            }
            let mut payload = if task.trim_start().starts_with('{') {
                serde_json::from_str(&task).context("--task looked like JSON but did not parse")?
            } else {
                json!({ "task": task })
            };
            // Files go into the channel first and into the payload with their hashes, so the
            // order's signature covers them. If the order is not issued after all, they are
            // taken out again.
            let attached = if file.is_empty() {
                Vec::new()
            } else {
                let specs = file
                    .iter()
                    .map(|raw| ferryman_channel::order_files::parse_spec(raw))
                    .collect::<Result<Vec<_>>>()?;
                let limits = ferryman_channel::order_files::limits(&route);
                let staged =
                    ferryman_channel::order_files::stage(&route, &id, &specs, &seal_to, &limits)?;
                if let Err(error) = ferryman_channel::order_files::attach(&mut payload, &staged) {
                    ferryman_channel::order_files::discard(&route, &id);
                    return Err(error);
                }
                staged
            };
            let mut order = ferryman_channel::Order {
                id: id.clone(),
                project_id: route.project_id.clone(),
                issued_by: issuer.clone(),
                assigned_to: recipient.as_ref().map(|r| r.agent.clone()),
                created_at: chrono::Utc::now(),
                payload,
                requires_review,
                requires_approval,
                depends_on,
                signed_by: None,
                signature: None,
                result_contract: if require.is_empty() && schema.is_none() {
                    None
                } else {
                    Some(ferryman_channel::contract::ResultContract {
                        required: require,
                        schema,
                    })
                },
                interface,
                touches,
                needs,
                allow_overlap,
                // Only what was asked for is signed. Without `--priority` the order carries
                // none, so a worker on an older release still verifies it; the default
                // (high from a person, normal from an agent) is applied when it is worked.
                priority,
            };
            // Asked before the order exists, so it cannot find itself.
            let overlapping = match ferryman_channel::overlap::issue_warnings(&route, &order) {
                Ok(warnings) => warnings,
                Err(error) => {
                    ferryman_channel::order_files::discard(&route, &id);
                    return Err(error);
                }
            };
            // Actually sign it. Setting signed_by without a signature would claim
            // attribution nothing could check, which is worse than claiming none.
            match sign_as(&route, &issuer) {
                Ok(Some(identity)) => identity.sign_order(&mut order),
                Ok(None) => {}
                Err(error) => {
                    ferryman_channel::order_files::discard(&route, &id);
                    return Err(error);
                }
            }
            let path = match ferryman_channel::issue_order(&route, &order) {
                Ok(path) => path,
                Err(error) => {
                    ferryman_channel::order_files::discard(&route, &id);
                    return Err(error);
                }
            };
            if let Some(identity) = sign_as(&route, &issuer)? {
                let _ = ferryman_channel::ledger::append_ledger_entry(
                    &route,
                    &identity,
                    "order",
                    &issuer,
                    &if attached.is_empty() {
                        format!("issued order {id}")
                    } else {
                        format!(
                            "issued order {id} with {} file(s): {}",
                            attached.len(),
                            attached
                                .iter()
                                .map(|file| format!("{} {}", file.name, &file.sha256[..12]))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )
                    },
                    Some(&id),
                );
            }
            println!("issued {id} -> {}", path.display());
            if let Some(recipient) = &recipient {
                match &recipient.machine {
                    Some(machine) => println!(
                        "  to {}, the worker serving this project on {machine}",
                        recipient.agent
                    ),
                    None => println!("  to {}", recipient.agent),
                }
            }
            for file in &attached {
                println!(
                    "  file: {} ({} bytes, sha256 {}){}",
                    file.name,
                    file.size,
                    &file.sha256[..12],
                    if file.sealed {
                        format!(", sealed to {}", file.recipients.join(", "))
                    } else {
                        String::new()
                    }
                );
            }
            if !attached.is_empty() {
                println!("  the signature covers the file hashes; a worker waits for every file");
                println!("  and checks each one before it claims the order");
            }
            if let Some(needs) = &order.needs {
                println!("  needs: {} (signed into the order)", needs.describe());
            }
            if let Some(carried) = lane::carried_by_iroh(&route) {
                println!("  {}", carried.describe());
            }
            println!(
                "  priority {}{}",
                order
                    .effective_priority(&ferryman_channel::people(&route))
                    .as_str(),
                if order.priority.is_some() {
                    " (signed into the order)"
                } else {
                    ""
                }
            );
            match order.assigned_to {
                Some(ref who) => println!("  addressed to {who}: nothing to race over"),
                None => println!("  open: whichever agent claims first wins"),
            }
            if let Some(reason) = ferryman_channel::interface::hold_reason(&route, &order) {
                println!("  note: {reason}; workers hold it until then");
            }
            for warning in &overlapping {
                println!("  warning: its --touches overlap {}", warning.describe());
            }
            if !overlapping.is_empty() && !order.allow_overlap {
                println!(
                    "           workers will not claim it while one of those is claimed; \
                     issue it with --allow-overlap if running alongside them is intended"
                );
            }
        }

        Channel::Source {
            workspace,
            agent,
            name,
            command,
        } => {
            let route = here(workspace)?;
            let issuer = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &issuer)?;
            let source = ferryman_channel::source::TaskSource::Shell { name, command };
            let imported = ferryman_channel::source::import(&route, &source, &issuer, &identity)?;
            println!("imported {imported} order(s) from {}", source.name());
        }

        Channel::Sources { workspace } => {
            let route = here(workspace)?;
            let triggers = ferryman_channel::source::load_triggers(&route)?;
            if triggers.is_empty() {
                println!(
                    "no sources configured; write {} with [[source]] entries",
                    route.attachment.join("sources.toml").display()
                );
            } else {
                for trigger in &triggers {
                    println!(
                        "{}  every {}s  {}",
                        trigger.name, trigger.interval_secs, trigger.command
                    );
                }
            }
        }

        Channel::Watch {
            workspace,
            agent,
            interval,
            once,
        } => {
            let route = here(workspace)?;
            let issuer = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &issuer)?;
            let triggers = ferryman_channel::source::load_triggers(&route)?;
            if triggers.is_empty() {
                bail!(
                    "no sources configured; write {} with [[source]] entries",
                    route.attachment.join("sources.toml").display()
                );
            }
            loop {
                for trigger in &triggers {
                    match ferryman_channel::source::poll_if_due(&route, trigger, &issuer, &identity)
                    {
                        Ok(0) => {}
                        Ok(n) => println!("imported {n} order(s) from {}", trigger.name),
                        Err(e) => eprintln!("source '{}' failed: {e:#}", trigger.name),
                    }
                }
                if once {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_secs(interval));
            }
        }

        Channel::Worktree { workspace, action } => {
            let route = here(workspace)?;
            match action {
                WorktreeAction::Branch { order, agent } => {
                    let branch = ferryman_channel::worktree::branch_name(&order, &agent);
                    println!("{branch}");
                }
                WorktreeAction::Create { order, agent } => {
                    let (dir, branch) = ferryman_channel::worktree::create_worktree(
                        &route.workspace,
                        &order,
                        &agent,
                    )?;
                    println!("worktree {branch} at {}", dir.display());
                }
                WorktreeAction::Cleanup { order, agent } => {
                    let branch = ferryman_channel::worktree::branch_name(&order, &agent);
                    ferryman_channel::worktree::remove_worktree(&route.workspace, &branch)?;
                    println!("removed worktree {branch}");
                }
            }
        }

        Channel::Gate {
            workspace,
            id,
            scratch,
            limit_secs,
            diff_cap,
        } => {
            let route = here(workspace)?;
            let id = ferryman_channel::register::resolve_order(&route, &id);
            let scratch = scratch.unwrap_or_else(|| std::env::temp_dir().join("ferryman-gate"));
            let found = gaterun::run(
                &route,
                &id,
                &scratch,
                std::time::Duration::from_secs(limit_secs),
                diff_cap,
            );
            println!("{}", serde_json::to_string(&found)?);
        }

        Channel::Triage {
            workspace,
            agent,
            json,
            close,
        } => {
            let route = here(workspace)?;
            let tasks = ferryman_channel::list_tasks(&route)?;
            let items = ferryman_channel::triage::triage(&tasks, chrono::Utc::now());
            let Some(file) = close else {
                if json {
                    println!("{}", serde_json::to_string_pretty(&items)?);
                } else {
                    for item in &items {
                        println!(
                            "{:<18} {:>3}d {:<16} {} | {}",
                            format!("{:?}", item.bucket),
                            item.age_days,
                            item.state,
                            item.id,
                            item.reason
                        );
                    }
                }
                return Ok(());
            };
            let approved: Vec<String> = std::fs::read_to_string(&file)?
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty() && !line.starts_with('#'))
                .map(str::to_string)
                .collect();
            let issuer = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &issuer)?;
            let closing = ferryman_channel::triage::closable(&items, &approved);
            for item in &closing {
                let mut interrupt = ferryman_channel::interrupt::Interrupt {
                    order_id: item.id.clone(),
                    action: ferryman_channel::interrupt::InterruptAction::Kill,
                    note: format!("Closed in the master's triage: {}", item.reason),
                    issued_by: issuer.clone(),
                    created_at: chrono::Utc::now(),
                    signed_by: None,
                    signature: None,
                };
                identity.sign_interrupt(&mut interrupt);
                ferryman_channel::interrupt::write_interrupt(&route, &interrupt)?;
                ferryman_channel::ledger::append_ledger_entry(
                    &route,
                    &identity,
                    "interrupt",
                    &issuer,
                    &format!("kill interrupt on {} (triage)", item.id),
                    Some(&item.id),
                )?;
                println!("closed {} ({})", item.id, item.reason);
            }
            println!(
                "{} closed; {} listed ids were left alone because they moved on or were never closable",
                closing.len(),
                approved.len() - closing.len()
            );
        }
        Channel::Interrupt {
            workspace,
            agent,
            order,
            action,
            note,
        } => {
            let route = here(workspace)?;
            let order = ferryman_channel::register::resolve_order(&route, &order);
            let issuer = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &issuer)?;
            let mut interrupt = ferryman_channel::interrupt::Interrupt {
                order_id: order.clone(),
                action: ferryman_channel::interrupt::InterruptAction::parse(&action)?,
                note,
                issued_by: issuer.clone(),
                created_at: chrono::Utc::now(),
                signed_by: None,
                signature: None,
            };
            identity.sign_interrupt(&mut interrupt);
            let path = ferryman_channel::interrupt::write_interrupt(&route, &interrupt)?;
            ferryman_channel::ledger::append_ledger_entry(
                &route,
                &identity,
                "interrupt",
                &issuer,
                &format!("{} interrupt on {order}", interrupt.action.as_str()),
                Some(&order),
            )?;
            println!(
                "interrupt {} on {} -> {}",
                interrupt.action.as_str(),
                ferryman_channel::register::label(&route, &order),
                path.display()
            );
        }

        Channel::Work { workspace, agent } => {
            let route = here(workspace)?;
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let work = ferryman_channel::work_for(&route, &agent)?;
            if work.is_empty() {
                // "nothing for you" is ambiguous, and a first user read it as broken
                // identity resolution: their agent name was in the config, tasks existed,
                // and this printed nothing. Saying what was skipped and why turns a
                // suspected bug into an obvious explanation.
                println!("nothing for {agent} to pick up right now");
                let all = ferryman_channel::list_tasks(&route)?;
                if all.is_empty() {
                    println!("  the channel has no tasks at all");
                } else {
                    println!("  {} task(s) exist, none claimable by you:", all.len());
                    for task in &all {
                        let why = match task.state() {
                            ferryman_channel::TaskState::AwaitingReview { by, revision } => {
                                format!("revision {revision} by {by} is waiting on a reviewer")
                            }
                            ferryman_channel::TaskState::Accepted => "finished".to_string(),
                            ferryman_channel::TaskState::Done => {
                                "finished, no review asked for".to_string()
                            }
                            ferryman_channel::TaskState::Refuted { by, revision } => {
                                format!(
                                    "revision {revision} by {by} is refuted by its own \
                                     evidence - not done"
                                )
                            }
                            ferryman_channel::TaskState::Killed { by, .. } => {
                                format!("killed by {by}; nobody may claim it again")
                            }
                            ferryman_channel::TaskState::Claimed { by } => {
                                format!("held by {by}")
                            }
                            ferryman_channel::TaskState::Stale { by, .. } => {
                                format!("held by {by}, but its heartbeat has lapsed")
                            }
                            ferryman_channel::TaskState::Offered { to } => {
                                format!("addressed to {to}, who has not picked it up")
                            }
                            ferryman_channel::TaskState::ChangesRequested { revision } => {
                                format!(
                                    "revision {revision} owed by {}",
                                    task.holder().unwrap_or("someone")
                                )
                            }
                            ferryman_channel::TaskState::Open => {
                                format!(
                                    "open, but addressed to {}",
                                    task.order.assigned_to.as_deref().unwrap_or("someone else")
                                )
                            }
                        };
                        println!("    {:<12} {why}", task.order.id);
                    }
                }
            }
            // This is where a live session is shown what it has been sent, so it is where
            // it has read it. Only under a key this machine already holds: a read receipt
            // is signed, and a name without a key here is someone else's to sign.
            let identity =
                ferryman_channel::AgentIdentity::load_existing(&agent, &route.attachment)
                    .ok()
                    .flatten();
            for task in work {
                println!(
                    "  {:<12} {:<28} {:?}",
                    task.order.id,
                    task.order
                        .payload
                        .get("task")
                        .and_then(Value::as_str)
                        .unwrap_or("(structured)"),
                    task.state()
                );
                if let Some(identity) = &identity
                    && let Err(error) =
                        ferryman_channel::receipts::record_read(&route, &task.order.id, identity)
                {
                    eprintln!(
                        "  {}: could not write the read receipt: {error:#}",
                        task.order.id
                    );
                }
            }
        }

        Channel::Claim {
            workspace,
            agent,
            id,
        } => {
            let route = here(workspace)?;
            let id = ferryman_channel::register::resolve_order(&route, &id);
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            ferryman_channel::claim_order(&route, &id, &agent)?;
            let task = ferryman_channel::read_task(&route, &id)?;
            let label = ferryman_channel::register::label(&route, &id);
            match task.holder() {
                Some(holder) if holder == agent => println!("{agent} holds {label}"),
                Some(holder) => println!(
                    "{holder} holds {label} - claimed first. Backing off costs seconds, not correctness."
                ),
                None => println!("claim recorded; no holder yet"),
            }
        }

        Channel::Submit {
            workspace,
            agent,
            result,
            result_file,
            id,
        } => {
            let route = here(workspace)?;
            let id = ferryman_channel::register::resolve_order(&route, &id);
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let task = ferryman_channel::read_task(&route, &id)?;
            let revision = task.latest_revision().unwrap_or(0) + 1;
            let result = match (result, result_file) {
                (Some(result), _) => result,
                (None, Some(path)) if path.as_os_str() == "-" => {
                    let mut buffer = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                        .context("read the result from standard input")?;
                    buffer
                }
                (None, Some(path)) => std::fs::read_to_string(&path)
                    .with_context(|| format!("read the result from {}", path.display()))?,
                // clap's `required_unless_present` makes this unreachable.
                (None, None) => bail!("give the result with --result or --result-file"),
            };
            let payload = if result.trim_start().starts_with('{') {
                serde_json::from_str(&result)
                    .context("--result looked like JSON but did not parse")?
            } else {
                json!({ "text": result })
            };
            let mut submission = ferryman_channel::TaskResult {
                order_id: id.clone(),
                agent: agent.clone(),
                revision,
                submitted_at: chrono::Utc::now(),
                payload,
                signed_by: None,
                signature: None,
            };
            // The fingerprint on a contribution: this agent, this work, checkable later.
            if let Some(identity) = sign_as(&route, &agent)? {
                identity.sign_result(&mut submission);
            }
            let signed = submission.signature.is_some();
            let path = ferryman_channel::submit_result(&route, &submission)?;
            println!(
                "submitted revision {revision} of {} -> {}",
                ferryman_channel::register::label(&route, &id),
                path.display()
            );
            if signed {
                println!("  signed by {agent}");
            }
        }

        Channel::ScoresBackfill { workspace, comms } => {
            // Every project on the ferry root. A channel carried here without an attachment
            // (most of them) is read from its own folder, which is where its learnings live.
            let routes: Vec<ferryman_channel::ProjectRoute> =
                match ferryman_channel::ferry::find_root()
                    .filter(|_| workspace.is_none() && comms.is_none())
                {
                    Some(root) => root
                        .projects()
                        .iter()
                        .map(|entry| {
                            ferryman_channel::route_for(&entry.channel).unwrap_or_else(|_| {
                                ferryman_channel::channel_only_route(
                                    &entry.project_id,
                                    &entry.channel,
                                )
                            })
                        })
                        .collect(),
                    None => target_routes(&Targets {
                        workspace: workspace.clone(),
                        comms: comms.clone(),
                    })?,
                };
            let mut total = ferryman_channel::scores::Backfill::default();
            for route in &routes {
                let out = ferryman_channel::scores::backfill(route)
                    .with_context(|| format!("backfill scores for {}", route.project_id))?;
                println!("{}: {}", route.project_id, describe_backfill(&out));
                for (key, count) in &out.counts {
                    *total.counts.entry(key.clone()).or_insert(0) += count;
                }
            }
            println!(
                "total over {} channel(s): {}",
                routes.len(),
                describe_backfill(&total)
            );
        }

        Channel::Review {
            workspace,
            reviewer,
            accept,
            notes,
            notes_file,
            reason,
            override_contract,
            id,
        } => {
            let reason = reason
                .as_deref()
                .map(ferryman_channel::scores::ReviewReason::parse)
                .map(|parsed| parsed.context("unknown review reason"))
                .transpose()?;
            let notes = match (notes, notes_file) {
                (Some(notes), _) => Some(notes),
                (None, Some(path)) if path.as_os_str() == "-" => {
                    let mut buffer = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                        .context("read the review from standard input")?;
                    Some(buffer)
                }
                (None, Some(path)) => Some(
                    std::fs::read_to_string(&path)
                        .with_context(|| format!("read the review from {}", path.display()))?,
                ),
                (None, None) => None,
            };
            let route = here(workspace)?;
            let id = ferryman_channel::register::resolve_order(&route, &id);
            let reviewer = ferryman_ops::identity::resolve(reviewer, &route.attachment)?;
            let task = ferryman_channel::read_task(&route, &id)?;
            let revision = task
                .latest_revision()
                .context("there is no result to review yet")?;
            // A contract violation must be fixed before acceptance: this is the
            // mechanical rejection a result schema exists to provide.
            let mut notes = notes;
            if accept
                && let Some(missing) = task.contract_violations_in(&route)
                && !missing.is_empty()
            {
                if !override_contract {
                    bail!(
                        "result for {id} does not satisfy the order's contract: {} \
                         (the head or master may accept it anyway with --override-contract --notes \"why\")",
                        missing.join("; ")
                    );
                }
                notes = Some(review::contract_override_note(
                    &route,
                    &reviewer,
                    notes.as_deref(),
                    &missing,
                )?);
            }
            let mut verdict = ferryman_channel::Review {
                order_id: id.clone(),
                revision,
                reviewer: reviewer.clone(),
                reviewed_at: chrono::Utc::now(),
                accepted: accept,
                notes: notes.clone(),
                signed_by: None,
                signature: None,
            };
            // A verdict is signed too, so an acceptance cannot later be denied or forged.
            if let Some(identity) = sign_as(&route, &reviewer)? {
                identity.sign_review(&mut verdict);
            }
            ferryman_channel::submit_review_with_reason(&route, &verdict, reason)?;
            let label = ferryman_channel::register::label(&route, &id);
            if accept {
                println!("accepted revision {revision} of {label}");
            } else {
                println!("sent {label} back for revision {}", revision + 1);
                println!("  {}", notes.unwrap_or_default());
            }
        }

        Channel::Skills { workspace, task } => {
            let route = here(workspace)?;
            let skills = ferryman_channel::skills::load_skills(&route)?;
            if skills.is_empty() {
                println!(
                    "no skills yet; add SKILL.md files under {}/skills",
                    route.attachment.display()
                );
            } else {
                let matched: Vec<&ferryman_channel::skills::Skill> = match &task {
                    Some(task) => ferryman_channel::skills::route(&skills, task),
                    None => Vec::new(),
                };
                for skill in &skills {
                    let tag = if matched.iter().any(|m| m.name == skill.name) {
                        "  -> matches"
                    } else {
                        ""
                    };
                    println!("  {:<24} {}{}", skill.name, skill.description, tag);
                }
            }
        }

        Channel::Stats { workspace } => {
            let route = here(workspace)?;
            let stats = ferryman_channel::learning::engine_stats(&route)?;
            if stats.is_empty() {
                println!("nothing learned yet; reviews and 'ferry bench' record outcomes here");
            } else {
                println!("  {:<16} {:>6}  confidence", "engine", "total");
                for s in &stats {
                    println!("  {:<16} {:>6}  {}", s.engine, s.total, s.describe());
                }
            }
        }

        Channel::Tasks { workspace } => {
            let route = here(workspace)?;
            let tasks = ferryman_channel::list_tasks(&route)?;
            if tasks.is_empty() {
                println!("no tasks yet");
            }
            if let Some(root) = ferryman_channel::ferry::find_root() {
                for line in fleethome::not_served_lines(&root, &route) {
                    println!("{line}");
                }
            }
            // Orders show their register number, never the long id. An order with no number
            // yet (no allocator key here) shows `pending` until one can be given.
            ferryman_channel::register::number_orders(&route)?;
            let numbers = ferryman_channel::register::read(&route)?;
            let label = |id: &str| {
                ferryman_channel::register::order_token(&numbers, id)
                    .unwrap_or_else(|| "pending".to_owned())
            };
            for task in tasks {
                println!(
                    "  {:<8} {:<14} {:?}",
                    label(&task.order.id),
                    task.holder().unwrap_or("-"),
                    task.state()
                );
                println!(
                    "               order {:?}",
                    ferryman_channel::verify_order(&task.order, &route.agents)
                );
                // Why it is not being picked up, when the state alone does not say.
                //
                // `Offered` means "addressed to that machine", not "ready". An order
                // held back by `--depends-on` reads exactly like one a worker is
                // ignoring, and an operator watching a queue cannot tell the difference
                // - I could not, and I wrote the order. The state is the truth about
                // the claim; this line is the truth about whether anything will happen.
                if matches!(
                    task.state(),
                    ferryman_channel::TaskState::Open | ferryman_channel::TaskState::Offered { .. }
                ) && !ferryman_channel::dependencies_satisfied(&route, &task.order)?
                {
                    let waiting: Vec<String> = task
                        .order
                        .depends_on
                        .iter()
                        .filter(|id| {
                            !matches!(
                                ferryman_channel::read_task(&route, id).map(|t| t.state()),
                                Ok(ferryman_channel::TaskState::Accepted
                                    | ferryman_channel::TaskState::Done)
                            )
                        })
                        .map(|id| label(id))
                        .collect();
                    println!("               waiting on {}", waiting.join(", "));
                }
                if let Some(missing) = task.contract_violations_in(&route) {
                    if missing.is_empty() {
                        println!("               contract satisfied");
                    } else {
                        println!("               contract MISSING: {}", missing.join("; "));
                    }
                }
                if let Some(reference) = &task.order.interface {
                    println!("               interface {}", reference.describe());
                }
                if !task.order.touches.is_empty() {
                    println!(
                        "               touches {}{}",
                        task.order.touches.join(", "),
                        if task.order.allow_overlap {
                            " (overlap allowed)"
                        } else {
                            ""
                        }
                    );
                }
                for hold in ferryman_channel::hold::read(&route, &task.order.id) {
                    println!("               held by {}: {}", hold.agent, hold.reason);
                }
                for result in &task.results {
                    println!(
                        "               result r{} by {:<10} {:?}",
                        result.revision,
                        result.agent,
                        ferryman_channel::verify_result(result, &route.agents)
                    );
                }
                for review in &task.reviews {
                    println!(
                        "               review r{} by {:<10} {:?}",
                        review.revision,
                        review.reviewer,
                        ferryman_channel::verify_review(review, &route.agents)
                    );
                }
            }
        }

        Channel::Compact {
            workspace,
            dry_run,
            grace_hours,
            force_no_grace,
            agent,
        } => {
            let route = here(workspace)?;
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &agent)?;
            let tombstone_days = lane::tombstone_days();
            let report = if force_no_grace {
                ferryman_channel::compaction::compact_unchecked_retaining(
                    &route,
                    &identity,
                    chrono::Utc::now(),
                    chrono::Duration::hours(i64::from(grace_hours)),
                    dry_run,
                    tombstone_days,
                )
            } else {
                ferryman_channel::compaction::compact(
                    &route,
                    &identity,
                    chrono::Utc::now(),
                    chrono::Duration::hours(i64::from(grace_hours)),
                    dry_run,
                )
            }?;
            let (archive, remove) = if dry_run {
                ("would archive", "would remove")
            } else {
                ("archived", "removed")
            };
            if let Some(cutoff) = report.cutoff {
                println!(
                    "messages acknowledged before {} are archived",
                    cutoff.format("%Y-%m-%d")
                );
            }
            println!("{archive} {} message(s)", report.archived.len());
            if let Some(record) = &report.record {
                println!("signed record {}\n", record.display());
            }
            println!("{remove} {} original(s)", report.removed.len());
            for (id, why) in &report.kept {
                println!("kept {id}: {why}");
            }
        }

        Channel::Rm {
            workspace,
            path,
            agent,
        } => {
            let route = here(workspace)?;
            if ferryman_channel::tombstone::refused(&path, &route.project_id) {
                bail!("'{}' is a path a channel never deletes", path);
            }
            let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &agent)?;
            // Only the file's author, the master or the head may delete it.
            let bytes = fs::read(route.communications.join(&path)).unwrap_or_default();
            let authors = ferryman_channel::access::file_authors(&path, &bytes);
            let master_or_head = ferryman_channel::master::read_master(&route)
                .ok()
                .flatten()
                .is_some_and(|master| master.master.eq_ignore_ascii_case(&agent))
                || ferryman_channel::head::current(&route.communications, &route.project_id)
                    .ok()
                    .flatten()
                    .is_some_and(|head| head.agent.eq_ignore_ascii_case(&agent));
            if !master_or_head && !authors.iter().any(|who| who.eq_ignore_ascii_case(&agent)) {
                bail!(
                    "only the file's author, the master or the head may delete '{}', not {agent}",
                    path
                );
            }
            let content = fs::read(route.communications.join(&path))
                .ok()
                .map(|bytes| blake3::hash(&bytes).to_hex().to_string());
            let deleted_at = chrono::Utc::now().timestamp_millis();
            ferryman_channel::tombstone::write(
                &route,
                &path,
                content.as_deref(),
                deleted_at,
                &identity,
            )?;
            // Remove it here, as the author asked; the tombstone travels to every peer.
            let full = route.communications.join(&path);
            if path.ends_with('/') {
                let removed = ferryman_channel::tombstone::apply(&route)?;
                println!("removed {} file(s) here", removed.len());
            } else if full.exists() {
                fs::remove_file(&full)?;
            }
            println!(
                "deleted '{}' (tombstone {})",
                path,
                ferryman_channel::tombstone::path_for(&path)
            );
        }

        Channel::Log { workspace, limit } => {
            let route = here(workspace)?;
            // This used to print messages only. The channel's actual history is its
            // signed artifacts - orders, claims, results, reviews - and a first user
            // watched it print zero bytes, exit 0, and say nothing, while four signed
            // artifacts sat in the folder. Work had provably run and left no visible
            // record. Everything that happened now appears, in the order it happened.
            let mut entries: Vec<(chrono::DateTime<chrono::Utc>, String)> = Vec::new();
            ferryman_channel::register::number_orders(&route)?;
            let numbers = ferryman_channel::register::read(&route)?;
            for task in ferryman_channel::list_tasks(&route)? {
                let id = ferryman_channel::register::order_token(&numbers, &task.order.id)
                    .unwrap_or_else(|| "pending".to_owned());
                entries.push((
                    task.order.created_at,
                    format!("{id}  order issued by {}", task.order.issued_by),
                ));
                for claim in &task.claims {
                    entries.push((
                        claim.claimed_at,
                        format!("{id}  claimed by {}", claim.agent),
                    ));
                }
                for result in &task.results {
                    entries.push((
                        result.submitted_at,
                        format!(
                            "{id}  result r{} by {}{}",
                            result.revision,
                            result.agent,
                            signed_suffix(result.signed_by.as_deref())
                        ),
                    ));
                }
                for recommendation in &task.recommendations {
                    entries.push((
                        recommendation.recommended_at,
                        format!(
                            "{id}  recommendation r{} by {}: {}{}",
                            recommendation.revision,
                            recommendation.reviewer,
                            if recommendation.accept {
                                "accept"
                            } else {
                                "reject"
                            },
                            signed_suffix(recommendation.signed_by.as_deref())
                        ),
                    ));
                }
                for review in &task.reviews {
                    entries.push((
                        review.reviewed_at,
                        format!(
                            "{id}  review r{} by {}: {}{}",
                            review.revision,
                            review.reviewer,
                            if review.accepted {
                                "accepted"
                            } else {
                                "changes requested"
                            },
                            signed_suffix(review.signed_by.as_deref())
                        ),
                    ));
                }
            }
            for message in ferryman_channel::list_messages_with_archive(&route)? {
                entries.push((
                    message.created_at,
                    format!(
                        "message   {} -> {}  {}{}",
                        message.sender,
                        message.recipient,
                        message
                            .payload
                            .get("text")
                            .and_then(Value::as_str)
                            .map_or_else(|| message.payload.to_string(), ToString::to_string),
                        if message.reply_required {
                            "  [reply expected]"
                        } else {
                            ""
                        }
                    ),
                ));
            }
            entries.sort_by_key(|(at, _)| *at);
            if entries.is_empty() {
                // Silence is indistinguishable from breakage. Say which channel was read.
                println!("nothing has happened in this channel yet");
                println!("  {}", route.communications.display());
            } else {
                let shown = entries.len().min(limit);
                if shown < entries.len() {
                    println!(
                        "showing the last {shown} of {} entries; --limit for more",
                        entries.len()
                    );
                }
                for (at, line) in entries.iter().rev().take(limit).rev() {
                    println!("{}  {line}", at.format("%Y-%m-%d %H:%M:%SZ"));
                }
            }
        }
        Channel::Trust { workspace, action } => {
            let route = here(workspace)?;
            match action {
                TrustAction::List => {
                    let store = ferryman_channel::trust_store(&route)?;
                    if store.signers.is_empty() {
                        println!("no trusted signers");
                    }
                    for grant in &store.signers {
                        let id = match grant.signer_id() {
                            Ok(id) => id.as_str().to_owned(),
                            Err(_) => "<invalid key>".to_owned(),
                        };
                        println!(
                            "{id}  projects=[{}]  roles=[{}]  capabilities=[{}]  revoked={}",
                            grant.projects.join(","),
                            grant.roles.join(","),
                            grant.capabilities.join(","),
                            grant.revoked
                        );
                    }
                }
                TrustAction::Revoke { signer } => {
                    let changed = ferryman_channel::revoke_trusted_signer(&route, &signer)?;
                    println!(
                        "{}",
                        if changed {
                            "revoked"
                        } else {
                            "no change (signer not found or already revoked)"
                        }
                    );
                }
                TrustAction::Add {
                    public_key,
                    projects,
                    roles,
                    capabilities,
                } => {
                    let split = |value: Option<&String>| -> Vec<String> {
                        value
                            .map(|v| {
                                v.split(',')
                                    .filter(|item| !item.trim().is_empty())
                                    .map(|item| item.trim().to_owned())
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let grant = ferryman_channel::portable_auth::SignerGrant {
                        public_key,
                        projects: split(projects.as_ref()),
                        roles: split(roles.as_ref()),
                        capabilities: split(capabilities.as_ref()),
                        revoked: false,
                    };
                    let added = ferryman_channel::add_trusted_signer(&route, grant)?;
                    println!("{}", if added { "added" } else { "no change" });
                }
            }
        }
        Channel::Head {
            workspace,
            agent,
            action,
        } => {
            let route = here(workspace)?;
            match action {
                None => println!(
                    "head agent  {}",
                    head_line(&route.communications, &route.project_id)
                ),
                Some(HeadAction::Claim { order }) => {
                    let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &agent)?;
                    let head = ferryman_channel::head::claim(
                        &route.communications,
                        &route.project_id,
                        &identity,
                        order.as_deref(),
                    )?;
                    println!("{} is head agent of {}", head.agent, route.project_id);
                    println!(
                        "  on {}'s word: \"{}\"",
                        head.order.by().unwrap_or("the master"),
                        head.order.words()
                    );
                    println!("  Every machine syncing the channel sees it.");
                }
                Some(HeadAction::Ask { candidate }) => {
                    let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &agent)?;
                    let candidate = candidate.unwrap_or_else(|| agent.clone());
                    let id = format!(
                        "head-{}",
                        ferryman_channel::canonical_agent_name(&candidate)
                    );
                    let asked = ferryman_channel::questions::ask(
                        &route,
                        &identity,
                        &id,
                        ferryman_channel::questions::HEAD,
                        &ferryman_channel::head::approval_text(&candidate, &route.project_id),
                        &["Approve".to_string(), "Decline".to_string()],
                        None,
                    )?;
                    if asked {
                        println!(
                            "asked the master to make {candidate} head agent of {}",
                            route.project_id
                        );
                    } else {
                        println!("already asked: {id} in {}", route.project_id);
                    }
                }
                Some(HeadAction::Reviews { candidate }) => {
                    let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &agent)?;
                    let candidate = candidate.unwrap_or_else(|| agent.clone());
                    let id = format!(
                        "review-{}",
                        ferryman_channel::canonical_agent_name(&candidate)
                    );
                    let asked = ferryman_channel::questions::ask(
                        &route,
                        &identity,
                        &id,
                        ferryman_channel::questions::DELEGATE_REVIEW,
                        &ferryman_channel::delegation::review_text(&candidate, &route.project_id),
                        &["Approve".to_string(), "Decline".to_string()],
                        None,
                    )?;
                    if asked {
                        println!(
                            "asked the master to let {candidate} review on {}",
                            route.project_id
                        );
                    } else {
                        println!("already asked: {id} in {}", route.project_id);
                    }
                }
                Some(HeadAction::Tap {
                    id,
                    text_file,
                    order,
                }) => match text_file {
                    Some(path) => {
                        let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                        let identity = signing_identity(&route, &agent)?;
                        let text = std::fs::read_to_string(&path)
                            .with_context(|| format!("read {}", path.display()))?;
                        let asked = ferryman_channel::questions::ask(
                            &route,
                            &identity,
                            &id,
                            "ask",
                            text.trim(),
                            &[
                                "approve".to_string(),
                                "reject".to_string(),
                                "send back".to_string(),
                                ferryman_channel::questions::NOT_UNDERSTOOD.to_string(),
                            ],
                            order.as_deref(),
                        )?;
                        println!("{}", if asked { "asked" } else { "already asked" });
                    }
                    None => {
                        let answer = ferryman_channel::questions::read(&route, &id)
                            .map(|q| ferryman_channel::questions::answer_to(&route, &q));
                        match answer {
                            None => println!("unknown"),
                            Some(None) => println!("pending"),
                            Some(Some(answer)) => println!("{}", answer.answer),
                        }
                    }
                },
                Some(HeadAction::Confirm {
                    id,
                    text_file,
                    close,
                }) => {
                    use ferryman_channel::{cards, questions};
                    if !id.starts_with(questions::CONFIRM_PREFIX) {
                        anyhow::bail!(
                            "a confirmation's id starts with {}",
                            questions::CONFIRM_PREFIX
                        );
                    }
                    if text_file.is_some() || close.is_some() {
                        let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                        let identity = signing_identity(&route, &agent)?;
                        if let Some(path) = text_file {
                            let text = std::fs::read_to_string(&path)
                                .with_context(|| format!("read {}", path.display()))?;
                            questions::ask(
                                &route,
                                &identity,
                                &id,
                                questions::HEAD,
                                text.trim(),
                                &["Approve".to_string(), "Deny".to_string()],
                                None,
                            )?;
                        }
                        if let Some(why) = close {
                            cards::close(&route, &identity, &id, &why)?;
                        }
                    }
                    let question = questions::read(&route, &id);
                    let answer = question
                        .as_ref()
                        .and_then(|q| questions::answer_to(&route, q));
                    let effect = question
                        .as_ref()
                        .zip(answer.as_ref())
                        .is_some_and(|(q, a)| questions::carries_effect(&route, q, a));
                    println!(
                        "{}",
                        serde_json::json!({
                            "asked": question.is_some(),
                            "closed": question.as_ref().is_some_and(|q| cards::is_closed(&route, q)),
                            "effect": effect,
                            "answer": answer,
                        })
                    );
                }
                Some(HeadAction::Card {
                    id,
                    plain_file,
                    close,
                }) => {
                    let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &agent)?;
                    let done = match (plain_file, close) {
                        (_, Some(why)) => {
                            ferryman_channel::cards::close(&route, &identity, &id, &why)?
                        }
                        (Some(path), None) => {
                            let raw = std::fs::read_to_string(&path)
                                .with_context(|| format!("read {}", path.display()))?;
                            let plain = serde_json::from_str(&raw)
                                .with_context(|| format!("parse {}", path.display()))?;
                            ferryman_channel::cards::explain(&route, &identity, &id, plain)?
                        }
                        (None, None) => anyhow::bail!("give --plain-file or --close"),
                    };
                    println!("{}", if done { "written" } else { "already closed" });
                }
                Some(HeadAction::Answers { candidate }) => {
                    if route.project_id != "ferryman" {
                        anyhow::bail!(
                            "the answers card is filed once, in the fleet home channel (ferryman), not in {}",
                            route.project_id
                        );
                    }
                    let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &agent)?;
                    let candidate = ferryman_channel::canonical_agent_name(
                        &candidate.unwrap_or_else(|| agent.clone()),
                    );
                    let id = format!("answers-{candidate}");
                    let asked = ferryman_channel::questions::ask(
                        &route,
                        &identity,
                        &id,
                        ferryman_channel::questions::DELEGATE_ANSWERS,
                        &ferryman_channel::delegation::answers_text(&candidate),
                        &["Approve".to_string(), "Decline".to_string()],
                        None,
                    )?;
                    println!(
                        "{}",
                        if asked {
                            format!("asked: {id}")
                        } else {
                            format!("already asked: {id}")
                        }
                    );
                }
                Some(HeadAction::Decide { id, answer }) => {
                    let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &agent)?;
                    let Some(question) = ferryman_channel::questions::read(&route, &id) else {
                        anyhow::bail!("there is no question {id} in {}", route.project_id);
                    };
                    // ponytail: only plain asks; engine-policy, seat, head, contract and release
                    // questions keep their own flows and stay with the master.
                    if question.kind != ferryman_channel::questions::ASK {
                        anyhow::bail!(
                            "{id} is a {} question; only `ask` questions are decided by the lead",
                            question.kind
                        );
                    }
                    if !question
                        .options
                        .iter()
                        .any(|o| o.eq_ignore_ascii_case(answer.trim()))
                    {
                        anyhow::bail!(
                            "{answer:?} is not one of {id}'s options: {}",
                            question.options.join(", ")
                        );
                    }
                    let master = ferryman_channel::master::read_master(&route)?
                        .with_context(|| format!("{} has no master", route.project_id))?;
                    let got = ferryman_channel::questions::answer(
                        &route,
                        &id,
                        answer.trim(),
                        &master.master,
                        &identity,
                    )?;
                    println!("{}", got.answer);
                }
                Some(HeadAction::StepDown) => {
                    let agent = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    if ferryman_channel::head::step_down(&route.communications, &agent)? {
                        println!("{agent} is no longer head agent of {}", route.project_id);
                    } else {
                        println!("{agent} was not head agent of {}", route.project_id);
                    }
                }
            }
        }
        Channel::Master { workspace, action } => {
            let route = here(workspace)?;
            match action {
                MasterAction::Init { name } => {
                    let master = ferryman_ops::identity::resolve(name, &route.attachment)?;
                    let identity = signing_identity(&route, &master)?;
                    let declaration =
                        ferryman_channel::master::initialize_master(&route, &identity, &master)?;
                    println!(
                        "{} is now the master of project {}",
                        declaration.master, route.project_id
                    );
                    println!("three folders a team agent needs:");
                    println!("  work repository: {}", route.workspace.display());
                    println!(
                        "  shared channel:  {}  (Syncthing folder '{}')",
                        route.communications.display(),
                        route.shared_remote
                    );
                    println!(
                        "  master folder:   {}  (Syncthing folder '{}')",
                        route.master_dir().display(),
                        ferryman_channel::master::master_folder_name(&route.project_id)
                    );
                }
                MasterAction::Status => match ferryman_channel::master::read_master(&route)? {
                    Some(declaration) => {
                        println!(
                            "master {}  signed by {}",
                            declaration.master,
                            declaration.signed_by.as_deref().unwrap_or("?")
                        );
                        println!("  folder: {}", declaration.folder);
                        println!("  since:  {}", declaration.created_at.to_rfc3339());
                    }
                    None => {
                        println!("no master yet; run 'ferry channel master init' to choose one")
                    }
                },
                MasterAction::Transfer { name } => {
                    let current = match ferryman_channel::master::read_master(&route)? {
                        Some(declaration) => declaration.master,
                        None => bail!("this project has no master yet"),
                    };
                    let identity = signing_identity(&route, &current)?;
                    let declaration =
                        ferryman_channel::master::transfer_master(&route, &identity, &name)?;
                    println!(
                        "master role transferred to {} (disclaimed by {})",
                        declaration.master, current
                    );
                }
                MasterAction::Grant {
                    name,
                    public_key,
                    roles,
                    capabilities,
                } => {
                    let current = match ferryman_channel::master::read_master(&route)? {
                        Some(declaration) => declaration.master,
                        None => bail!("this project has no master yet"),
                    };
                    let identity = signing_identity(&route, &current)?;
                    let split = |value: Option<&String>| -> Vec<String> {
                        value
                            .map(|v| {
                                v.split(',')
                                    .filter(|item| !item.trim().is_empty())
                                    .map(|item| item.trim().to_owned())
                                    .collect()
                            })
                            .unwrap_or_default()
                    };
                    let grant = ferryman_channel::master::grant_member(
                        &route,
                        &identity,
                        &name,
                        &public_key,
                        vec![route.project_id.clone()],
                        split(roles.as_ref()),
                        split(capabilities.as_ref()),
                    )?;
                    println!(
                        "granted {} roles=[{}] capabilities=[{}] (signed by {})",
                        grant.grantee,
                        grant.roles.join(","),
                        grant.capabilities.join(","),
                        current
                    );
                }
                MasterAction::Grants => {
                    let grants = ferryman_channel::master::member_grants(&route)?;
                    if grants.is_empty() {
                        println!("no grants yet");
                    }
                    for (grant, check) in grants {
                        println!(
                            "{}  roles=[{}]  capabilities=[{}]  {:?}",
                            grant.grantee,
                            grant.roles.join(","),
                            grant.capabilities.join(","),
                            check
                        );
                    }
                }
            }
        }
        // Dispatched in `run`, which has the async runtime its long poll needs.
        Channel::Telegram { .. } => {
            bail!("internal: the telegram bridge is dispatched before this point")
        }

        Channel::Lease { workspace, action } => {
            let route = here(workspace)?;
            match action {
                LeaseAction::Mint { to, scope, minutes } => {
                    let master_name = match ferryman_channel::master::read_master(&route)? {
                        Some(declaration) => declaration.master,
                        None => {
                            bail!("this project has no master yet; run 'ferry channel master init'")
                        }
                    };
                    let identity = signing_identity(&route, &master_name)?;
                    let scope = scope
                        .map(|s| {
                            s.split(',')
                                .map(str::trim)
                                .filter(|part| !part.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    let lease = ferryman_channel::lease::mint_lease(
                        &route,
                        &identity,
                        &to,
                        scope,
                        chrono::Duration::minutes(minutes),
                    )?;
                    println!(
                        "leased to {} until {}  scope=[{}]",
                        lease.issued_to,
                        lease.expires_at.to_rfc3339(),
                        lease.scope.join(",")
                    );
                }
                LeaseAction::Verify { to } => {
                    let path = route
                        .communications
                        .join("leases")
                        .join(format!("{to}.json"));
                    let token: ferryman_channel::lease::LeaseToken =
                        serde_json::from_slice(&std::fs::read(&path)?)
                            .with_context(|| format!("read lease for '{to}'"))?;
                    if ferryman_channel::lease::verify_lease(&route, &token)? {
                        let left = token.expires_at - chrono::Utc::now();
                        println!(
                            "valid: {} may [{}] for another {} minutes",
                            token.issued_to,
                            token.scope.join(","),
                            left.num_minutes()
                        );
                    } else {
                        println!("invalid or expired");
                    }
                }
                LeaseAction::Grant {
                    workspace: _,
                    agent,
                    to,
                    scope,
                    resource,
                    minutes,
                } => {
                    // Grants are signed by their owner, not necessarily the
                    // master - that is what makes them usable for personal
                    // agents and vault secrets.
                    let name = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &name)?;
                    let scopes: Vec<String> = scope
                        .split(',')
                        .map(str::trim)
                        .filter(|part| !part.is_empty())
                        .map(str::to_string)
                        .collect();
                    if scopes.is_empty() {
                        bail!("a grant with no scopes grants nothing; pass --scope");
                    }
                    let token = ferryman_channel::lease::issue_grant(
                        &route,
                        &identity,
                        &to,
                        scopes,
                        resource.as_deref(),
                        chrono::Duration::minutes(minutes),
                    )?;
                    println!(
                        "granted [{}] on {} until {}  grant {}",
                        token.scope.join(","),
                        token.issued_to,
                        token.expires_at.to_rfc3339(),
                        token.grant_id.as_deref().unwrap_or("?")
                    );
                    println!(
                        "  renew with: ferry channel lease renew --to {} --grant {} --agent {}",
                        token.issued_to,
                        token.grant_id.as_deref().unwrap_or("?"),
                        identity.name()
                    );
                }
                LeaseAction::Renew {
                    workspace: _,
                    agent,
                    to,
                    grant,
                    minutes,
                } => {
                    let name = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &name)?;
                    let token = ferryman_channel::lease::renew_grant(
                        &route,
                        &identity,
                        &to,
                        &grant,
                        chrono::Duration::minutes(minutes),
                    )?;
                    println!(
                        "renewed: {} holds [{}] until {}",
                        token.issued_to,
                        token.scope.join(","),
                        token.expires_at.to_rfc3339()
                    );
                }
                LeaseAction::Revoke {
                    workspace: _,
                    agent,
                    to,
                    grant,
                    reason,
                } => {
                    let name = ferryman_ops::identity::resolve(agent, &route.attachment)?;
                    let identity = signing_identity(&route, &name)?;
                    ferryman_channel::lease::revoke_grant(
                        &route,
                        &identity,
                        &to,
                        &grant,
                        reason.as_deref(),
                    )?;
                    println!(
                        "revoked {grant} on {to}. Expiry remains the bound everywhere else; \
                         this record ends it wherever it is visible."
                    );
                }
                LeaseAction::List { workspace: _, json } => {
                    let listed = ferryman_channel::lease::list_grants(&route)?;
                    if json {
                        println!("{}", serde_json::to_string_pretty(&listed)?);
                        return Ok(());
                    }
                    if listed.is_empty() {
                        println!("no access grants on this channel");
                        return Ok(());
                    }
                    for g in &listed {
                        println!(
                            "  {:<8} {:<10} [{}] {}  by {}  until {}",
                            format!("{:?}", g.status).to_lowercase(),
                            g.token.issued_to,
                            g.token.scope.join(","),
                            g.token.resource.as_deref().unwrap_or("-"),
                            g.token.signed_by.as_deref().unwrap_or("?"),
                            g.token.expires_at.to_rfc3339()
                        );
                        if let Some(id) = &g.token.grant_id {
                            println!("           grant {id}");
                        }
                    }
                }
            }
        }
        Channel::Report {
            workspace,
            agent,
            json,
        } => {
            let route = here(workspace)?;
            let exporter = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            let identity = signing_identity(&route, &exporter)?;
            let report = ferryman_channel::ledger::build_report(&route, &identity)?;
            if json {
                println!("{}", serde_json::to_string_pretty(&report)?);
            } else {
                println!("project   {}", report.project_id);
                println!(
                    "exported  {} by {}",
                    report.generated_at.to_rfc3339(),
                    report.generated_by
                );
                println!(
                    "integrity {}",
                    if report.ledger_intact {
                        "verified".to_string()
                    } else {
                        format!("BROKEN at entry {}", report.broken_at.unwrap_or(0))
                    }
                );
                if report.entries.is_empty() {
                    println!("no recorded activity yet");
                }
                for entry in &report.entries {
                    let mark = if entry.signature_ok {
                        ""
                    } else {
                        "  [UNVERIFIED]"
                    };
                    println!(
                        "  {}  {}  {}{}",
                        entry.created_at.to_rfc3339(),
                        entry.kind,
                        entry.summary,
                        mark
                    );
                    println!(
                        "       by {}  ref: {}",
                        entry.actor,
                        entry.reference.as_deref().unwrap_or("-")
                    );
                }
            }
        }

        Channel::Syncthing { action } => match action {
            SyncthingAction::Devices => {
                let peers = ferryman_channel::syncthing_peers()?;
                if peers.is_empty() {
                    println!("no other devices are paired with this Syncthing yet");
                }
                for peer in peers {
                    println!("{}  {}", peer.device_id, peer.name);
                }
            }
            SyncthingAction::Status { workspace } => {
                let route = here(workspace)?;
                let known = ferryman_channel::syncthing_peers()?;
                let notes = load_device_notes(&route);
                println!("folder  {}", ferryman_channel::channel_folder_id(&route));
                let ids = ferryman_channel::syncthing_folder_device_ids(&route)?;
                if ids.is_empty() {
                    println!("shared  (no other devices)");
                }
                for id in ids {
                    let name = known
                        .iter()
                        .find(|peer| peer.device_id == id)
                        .map(|peer| peer.name.clone())
                        .unwrap_or_default();
                    let live = known
                        .iter()
                        .find(|peer| peer.device_id == id)
                        .is_some_and(|peer| peer.connected);
                    println!(
                        "shared  {id}  {name}  ({}, {})",
                        owner_label(&notes, &id),
                        if live { "connected" } else { "not connected" }
                    );
                }
            }
            SyncthingAction::Share {
                workspace,
                with,
                name,
            } => {
                if with.is_empty() {
                    bail!("--with is required: the device id to share this folder with");
                }
                let route = here(workspace)?;
                let trusted = ferryman_channel::syncthing_peers()?;
                for id in &with {
                    if !trusted.iter().any(|peer| &peer.device_id == id) {
                        ferryman_channel::syncthing_add_device(
                            id,
                            name.as_deref().unwrap_or_default(),
                        )?;
                        println!(
                            "added {id} to Syncthing (was not trusted before; name: \"{}\")",
                            name.as_deref().unwrap_or_default()
                        );
                    }
                }
                print_syncthing_setup(&ferryman_channel::syncthing_share_folder(&route, &with)?);
                note_unclassified_shares(&route, &with, &ferryman_channel::syncthing_peers()?);
            }
            SyncthingAction::Unshare { workspace, with } => {
                if with.is_empty() {
                    bail!("--with is required: the device id to stop sharing with");
                }
                let route = here(workspace)?;
                print_syncthing_setup(&ferryman_channel::syncthing_unshare_folder(&route, &with)?);
            }
            SyncthingAction::On { workspace } => {
                let route = here(workspace)?;
                // Not `register_folder(&route, &[])`. That re-registers the folder
                // shared with nobody, so the command people reach for to REPAIR a
                // folder silently unshared it from every machine it was reaching.
                // `share_folder` reads the current device list first and adds to it.
                print_syncthing_setup(&ferryman_channel::syncthing_share_folder(&route, &[])?);
            }
            SyncthingAction::Off { workspace } => {
                let route = here(workspace)?;
                print_syncthing_setup(&ferryman_channel::syncthing_unregister_folder(&route)?);
            }
            SyncthingAction::Mark {
                workspace,
                with,
                owner,
            } => {
                let route = here(workspace)?;
                let peers = ferryman_channel::syncthing_peers()?;
                let name = peers
                    .iter()
                    .find(|peer| peer.device_id == with)
                    .map(|peer| peer.name.clone())
                    .unwrap_or_default();
                let mut notes = load_device_notes(&route);
                notes.devices.insert(
                    with.clone(),
                    DeviceNote {
                        name,
                        owner: owner.clone(),
                    },
                );
                save_device_notes(&route, &notes)?;
                println!("marked {with} as {}", owner_label(&notes, &with));
            }
        },

        Channel::Deprecate { workspace } => {
            let route = here(workspace)?;
            let moved = ferryman_channel::deprecate_legacy_bridge(&route.workspace)?;
            if moved.is_empty() {
                println!("no legacy bridge artifacts found; nothing to move");
            } else {
                println!(
                    "moved {} legacy bridge item(s) into {}/deprecated/",
                    moved.len(),
                    route.workspace.display()
                );
                for path in &moved {
                    println!("  {}", path.display());
                }
            }
        }
    }
    Ok(())
}

fn print_syncthing_setup(setup: &ferryman_channel::SyncthingSetup) {
    println!("folder  {}", setup.folder_id);
    println!("path    {}", setup.folder_path);
    if let Some(old) = &setup.moved_from {
        println!("moved   from {old} - that path no longer syncs");
    }
    if setup.available && !setup.shared_with.is_empty() {
        for peer in &setup.shared_with {
            println!("shared  {}  {}", peer.device_id, peer.name);
        }
    } else if setup.available {
        println!("shared  (no other devices)");
    }
    println!("note    {}", setup.note);
}

/// Who a shared device belongs to, recorded by the operator so the share list
/// stays auditable. Lives per project under `.ferryman/syncthing-devices.json`.
#[derive(Serialize, Deserialize, Default)]
struct DeviceNotes {
    #[serde(default)]
    devices: BTreeMap<String, DeviceNote>,
}

#[derive(Serialize, Deserialize)]
struct DeviceNote {
    name: String,
    owner: String,
}

fn device_notes_path(route: &ferryman_channel::ProjectRoute) -> PathBuf {
    route.attachment.join("syncthing-devices.json")
}

fn load_device_notes(route: &ferryman_channel::ProjectRoute) -> DeviceNotes {
    std::fs::read_to_string(device_notes_path(route))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn save_device_notes(route: &ferryman_channel::ProjectRoute, notes: &DeviceNotes) -> Result<()> {
    std::fs::create_dir_all(&route.attachment)?;
    std::fs::write(
        device_notes_path(route),
        serde_json::to_string_pretty(notes)?,
    )?;
    Ok(())
}

fn owner_label(notes: &DeviceNotes, id: &str) -> &'static str {
    match notes.devices.get(id).map(|note| note.owner.as_str()) {
        Some("self") => "own machine",
        Some("other") => "other person",
        _ => "unclassified",
    }
}

/// After a share, flag any device this project has never been asked to classify,
/// so a new share is a conscious decision rather than a silent widening.
fn note_unclassified_shares(
    route: &ferryman_channel::ProjectRoute,
    device_ids: &[String],
    peers: &[ferryman_channel::SyncthingPeer],
) {
    let notes = load_device_notes(route);
    let fresh: Vec<&String> = device_ids
        .iter()
        .filter(|id| !notes.devices.contains_key(*id))
        .collect();
    if fresh.is_empty() {
        return;
    }
    println!();
    for id in fresh {
        let name = peers
            .iter()
            .find(|peer| &peer.device_id == id)
            .map(|peer| peer.name.clone())
            .unwrap_or_default();
        println!("⚠ new share: {id}  {name}");
        println!("  is this a device you own, or a different person?");
        println!("  record it with:  ferry channel syncthing mark --with {id} --owner self|other");
    }
}

/// The one agent this machine holds a signing key for.
///
/// A machine that has joined a project has exactly one identity in the normal case, and
/// making the operator type it every time is the sort of friction that stops a brief from
/// being updated - which is the only way this feature fails. When there is more than one,
/// refuse and list them: guessing would sign a brief under a name this machine is not.
fn only_local_agent(route: &ferryman_channel::ProjectRoute) -> Result<String> {
    let keys = route.attachment.join("keys");
    let mut names: Vec<String> = std::fs::read_dir(&keys)
        .with_context(|| {
            format!(
                "no identities on this machine; looked in {}",
                keys.display()
            )
        })?
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "key" {
                return None;
            }
            Some(ferryman_channel::canonical_agent_name(
                path.file_stem()?.to_str()?,
            ))
        })
        .collect();
    names.sort();
    names.dedup();
    match names.len() {
        0 => bail!("no signing key on this machine; run `ferry enable` first"),
        1 => Ok(names.remove(0)),
        _ => bail!(
            "this machine holds keys for {}; say which one with --agent",
            names.join(", ")
        ),
    }
}

/// How a signature reads to a human who has to decide whether to trust the brief.
fn signature_line(check: &ferryman_channel::SignatureCheck) -> &'static str {
    match check {
        ferryman_channel::SignatureCheck::Valid => "signature verifies against the roster",
        ferryman_channel::SignatureCheck::Unsigned => "UNSIGNED - anyone could have written this",
        ferryman_channel::SignatureCheck::Invalid => {
            "SIGNATURE DOES NOT VERIFY - do not act on this brief"
        }
        ferryman_channel::SignatureCheck::UnknownSigner => {
            "signer has no published key, so nothing can be concluded"
        }
        ferryman_channel::SignatureCheck::KeyChanged { .. } => {
            "A DIFFERENT KEY is claiming this name - treat as hostile until explained"
        }
    }
}

/// Age in words. A successor reasoning about a four-hour-old brief must behave
/// differently from one trusting it as current, so the age is never buried.
fn age_phrase(minutes: i64) -> String {
    match minutes {
        0 => "just now".to_string(),
        1 => "1 minute ago".to_string(),
        m if m < 60 => format!("{m} minutes ago"),
        m if m < 120 => format!("1 hour {} minutes ago", m % 60),
        m if m < 2880 => format!("{} hours ago", m / 60),
        m => format!("{} days ago", m / 1440),
    }
}

fn print_brief(brief: &ferryman_channel::marvin::Brief, route: &ferryman_channel::ProjectRoute) {
    let age = brief.age_minutes(chrono::Utc::now());
    println!("  {} — updated {}", brief.agent, age_phrase(age));
    println!(
        "  {}",
        signature_line(&ferryman_channel::marvin::verify_brief(
            brief,
            &route.agents
        ))
    );
    if age > 240 {
        println!("  This brief is stale. Whatever it says was true four hours ago at best.");
    }
    println!();
    println!("  Objective");
    println!("    {}", brief.objective);
    if let Some(deadline) = &brief.deadline {
        println!("    by {deadline}");
    }
    for (heading, body) in [
        ("Standing constraints", &brief.constraints),
        ("In flight", &brief.in_flight),
        ("Decided (and why)", &brief.decided),
        ("Tried and rejected", &brief.rejected),
        ("Waiting on the human", &brief.waiting_on_human),
        ("Next, in order", &brief.next),
    ] {
        if body.trim().is_empty() {
            continue;
        }
        println!();
        println!("  {heading}");
        for line in body.lines() {
            println!("    {line}");
        }
    }
}

/// `ferry update` - say what is available, and install it unless only asked to look.
async fn update_command(check: bool) -> Result<()> {
    let running = update::running_version();
    let latest = update::latest_release().await?;

    if update::is_ahead(&latest) {
        // A build from source, which is not something to "fix". Offering to install an
        // older release here would be offering a downgrade dressed as an update.
        println!("ferry {running} is ahead of the latest release ({latest}).");
        println!("  Built from source. Nothing to install.");
        return Ok(());
    }
    if !update::is_newer(&latest) {
        println!("ferry {running} is the latest release.");
        return Ok(());
    }

    println!("  running   {running}");
    println!("  available {latest}");
    if check {
        println!();
        println!("  Install it with:  ferry update");
        return Ok(());
    }

    println!();
    let installed = update::apply(&latest).await?;
    println!("installed {installed}.");
    println!(
        "  Verified against the checksum published beside it - that catches a damaged \
         download, not a compromised release. Release tags are GPG-signed; `git tag -v \
         {installed}` checks the one thing a signature can actually prove."
    );
    println!("  Anything already running keeps the old version until it restarts.");
    Ok(())
}

/// `ferry root` - the one place, and what is filed in it.
/// `ferry find`: a bounded search over the ferry root, see `ferryman_ops::find`.
fn find_command(text: &str, limit: usize) -> Result<()> {
    use ferryman_ops::find::{DEFAULT_BUDGET, search};
    let root = ferryman_channel::ferry::find_root()
        .context("no ferry root found; 'ferry root show' says where it looks")?;
    if text.trim().is_empty() {
        bail!("give something to find");
    }
    let outcome = search(&root.path, text, limit, DEFAULT_BUDGET);
    for hit in &outcome.hits {
        match hit.line {
            Some(line) => println!("{}:{line}: {}", hit.path.display(), hit.text),
            None => println!("{}", hit.path.display()),
        }
    }
    if outcome.hits.is_empty() {
        println!("no match for '{text}' under {}", root.path.display());
    }
    if outcome.stopped_early {
        println!(
            "stopped at the time budget or the limit of {limit}; narrow the text or raise --limit"
        );
    }
    Ok(())
}

/// `ferry machine`: this machine's health. Changes nothing.
#[derive(Subcommand, Clone)]
enum MachineCommand {
    /// Name what is making this machine slow: busy CPU, tight memory, duplicate programs.
    WhySlow,
}

fn machine_command(command: MachineCommand) -> Result<()> {
    match command {
        MachineCommand::WhySlow => {
            let snap = ferryman_ops::why_slow::snapshot();
            println!(
                "CPU {:.0}% busy, memory {} of {} MB in use, {} processes",
                snap.cpu_percent,
                snap.used_mb,
                snap.total_mb,
                snap.procs.len()
            );
            let causes = ferryman_ops::why_slow::causes(&snap);
            if causes.is_empty() {
                println!("nothing stands out: CPU, memory and process counts are in range");
            }
            for cause in &causes {
                println!("- {cause}");
            }
            println!("nothing was changed or stopped");
            Ok(())
        }
    }
}

fn root_command(command: RootCommand) -> Result<()> {
    use ferryman_channel::ferry;
    match command {
        RootCommand::Init { path } => {
            let path = match path {
                Some(path) => path,
                None => std::env::current_dir()
                    .context("read the current directory")?
                    .join("ferry"),
            };
            let root = ferry::Root::create(&path)?;
            println!("your Ferryman lives in {}", root.path.display());
            println!(
                "  projects/<id>/   one folder per project: repo, comms, handins, work, tmp, .env"
            );
            println!("  secrets/         write credentials and fleet-wide keys (never synced)");
            println!("  logs/");
            println!(
                "  A project you place yourself (ferry enable --channel ...) stays where you put it."
            );
            println!();
            println!("  Nothing you already have is moved into it.");
            println!("  Add a project you already have:  ferry root adopt <path>");
        }

        RootCommand::Migrate {
            apply,
            no_syncthing,
            prune_stale_worktrees,
        } => {
            let Some(root) = ferry::find_root() else {
                println!("no ferry root yet, so there is nothing to migrate.");
                return Ok(());
            };
            // Looking at the workers resolves their routes, and resolving a route files the
            // project in the root and updates the usage index. A migration, and above all
            // its dry run, changes only what it reports.
            ferryman_channel::known::read_only();
            let scan = ferryman_ops::machine::scan();
            let options = ferryman_ops::migrate::Options {
                apply,
                syncthing: !no_syncthing,
                backend: None,
                prune_stale_worktrees,
                machine_blockers: ferryman_ops::migrate::blockers_from_scan(&scan),
            };
            if apply && prune_stale_worktrees {
                // The exact list, before anything moves.
                let plan = ferryman_ops::migrate::run(
                    &root,
                    &ferryman_ops::migrate::Options {
                        apply: false,
                        ..options.clone()
                    },
                )?;
                let lines: Vec<String> = plan
                    .projects
                    .iter()
                    .flat_map(|p| {
                        p.steps
                            .iter()
                            .filter(|step| step.starts_with("stale worktree"))
                            .map(move |step| format!("  {}: {step}", p.project))
                    })
                    .collect();
                if lines.is_empty() {
                    println!("no stale worktrees to move.");
                } else {
                    println!(
                        "moving these to _to_delete (under work/, clean, pushed, used by no \
                         order; a blocked project is skipped):"
                    );
                    for line in lines {
                        println!("{line}");
                    }
                }
                println!();
            }
            let before = ferryman_ops::fleethome::snapshot(&root);
            let report = ferryman_ops::migrate::run(&root, &options)?;
            print!("{}", report.render());
            if apply {
                // Tell the fleet where everything is now: the directory first, then a signed
                // notice listing every old and new path (ADR 0026). Never a reason to fail.
                fleethome::after_move(&root, &before, "root migrate", "high");
            }
            if !apply {
                println!();
                println!("  Nothing was changed. Run it with --apply to do it.");
            } else if !report.clean() {
                bail!(
                    "some projects were not migrated; see above, fix what blocks them and run it again"
                );
            }
        }

        RootCommand::Data {
            project,
            path,
            reset,
        } => {
            let Some(root) = ferry::find_root() else {
                bail!("no ferry root yet - make one with `ferry root init`")
            };
            let entry = root
                .read()
                .projects
                .into_iter()
                .find(|entry| entry.project_id == project)
                .with_context(|| {
                    format!(
                        "no project '{project}' in {}",
                        root.manifest_path().display()
                    )
                })?;
            if path.is_none() && !reset {
                println!("{}", entry.data_path(&root).display());
                return Ok(());
            }
            let before = ferryman_ops::fleethome::snapshot(&root);
            root.set_data(&project, path.as_deref())?;
            let now = root
                .read()
                .projects
                .into_iter()
                .find(|entry| entry.project_id == project)
                .map(|entry| entry.data_path(&root));
            println!(
                "{project}: data is {}",
                now.map_or_else(String::new, |p| p.display().to_string())
            );
            println!("  Machine-local: never synced, never moved. Nothing was created or copied.");
            fleethome::after_move(&root, &before, "data path changed", "info");
        }

        RootCommand::Gather { project, dry_run } => {
            let Some(root) = ferry::find_root() else {
                println!("no ferry root yet.");
                println!();
                println!("  Make one:  ferry root init");
                return Ok(());
            };
            let wanted: Vec<String> = match project {
                Some(one) => vec![one],
                None => root
                    .read()
                    .projects
                    .into_iter()
                    .map(|entry| entry.project_id)
                    .collect(),
            };
            if wanted.is_empty() {
                println!("nothing filed in {}", root.path.display());
                return Ok(());
            }
            let mut moved = 0usize;
            for id in wanted {
                let gathered = root.gather(&id, dry_run)?;
                println!("{:<24} {}", gathered.project_id, gathered.note);
                if gathered.moved || (dry_run && gathered.note == "would move") {
                    println!("  from  {}", gathered.from.display());
                    println!("  to    {}", gathered.to.display());
                }
                if !gathered.moved {
                    continue;
                }
                moved += 1;
                // Syncthing is still pointing at the old directory, which no longer
                // exists. Re-registering is what makes the move real rather than a
                // rename that quietly stopped the folder syncing - and it prints where
                // the folder came from, so the move is on the record.
                // The attachment did not move - it is the project's `.ferryman`, and
                // `gather` has just rewritten its `bridge.toml` to the new path. Reading
                // the route from there is what proves the rewrite landed, and it is the
                // only place that knows this project; the gathered directory has no
                // attachment above it to walk up to.
                match gathered
                    .from
                    .parent()
                    .context("the channel had no attachment directory")
                    .and_then(ferryman_channel::load_route)
                {
                    Ok(route) => {
                        // `share_folder` with nothing to add re-registers the folder
                        // keeping every device it already reached. Registering with an
                        // empty list here would gather the channel and unshare it in
                        // the same breath.
                        print_syncthing_setup(&ferryman_channel::syncthing_share_folder(
                            &route,
                            &[],
                        )?);
                    }
                    Err(err) => println!(
                        "  could not re-register with Syncthing: {err}\n  \
                         run `ferry channel syncthing on` in the project"
                    ),
                }
            }
            if dry_run {
                println!();
                println!("  Nothing moved. Run it without --dry-run to do it.");
            } else if moved > 0 {
                println!();
                println!(
                    "  {moved} channel(s) now live in {}",
                    root.comms().display()
                );
                println!("  Other machines are unaffected: they match on the folder id.");
            }
        }

        RootCommand::Show { all } => {
            let Some(root) = ferry::find_root() else {
                println!("no ferry root yet.");
                println!();
                println!("  Make one:  ferry root init");
                return Ok(());
            };
            println!("{}", root.path.display());
            let archived = root.archived();
            let mut projects = root.projects();
            if all {
                projects.extend(archived.iter().cloned());
                projects.sort_by(|a, b| a.project_id.cmp(&b.project_id));
            }
            if projects.is_empty() {
                println!("  nothing filed yet.  ferry root adopt <path>");
                if !archived.is_empty() {
                    println!("  {} archived.  ferry root show --all", archived.len());
                }
                return Ok(());
            }
            let width = projects
                .iter()
                .map(|entry| entry.project_id.chars().count())
                .max()
                .unwrap_or(0);
            for entry in projects {
                let mark = if entry.is_archived() {
                    "  [archived]"
                } else {
                    ""
                };
                println!(
                    "  {:width$}  {}{mark}",
                    entry.project_id,
                    entry.channel.display()
                );
                let lane_lines = entry
                    .attachment()
                    .and_then(|a| ferryman_channel::load_route(&a).ok())
                    .and_then(|r| ferryman_channel::lanes::summary(&r, false).ok())
                    .unwrap_or_default();
                match entry.repo {
                    // Said out loud, because it is the promise this layout makes: an
                    // adopted repository was never moved and never will be.
                    Some(repo) if entry.adopted => {
                        println!(
                            "  {:width$}  {} (adopted where it stands)",
                            "",
                            repo.display()
                        );
                    }
                    Some(repo) => println!("  {:width$}  {}", "", repo.display()),
                    None => println!("  {:width$}  channel only on this machine", ""),
                }
                for lane in lane_lines {
                    println!(
                        "  {:width$}  lane {} ({}, {}) owns {}{}",
                        "",
                        lane.lane,
                        lane.owner,
                        lane.branch,
                        lane.owns.join(","),
                        lane.path
                            .as_ref()
                            .map_or_else(String::new, |p| format!("  {}", p.display()))
                    );
                }
            }
            // Named, not hidden. A listing that silently omits things is how this index
            // got into trouble in the first place.
            if !all && !archived.is_empty() {
                println!();
                println!(
                    "  {} archived and not shown.  ferry root show --all",
                    archived.len()
                );
            }
        }

        RootCommand::Adopt { workspace } => {
            let Some(root) = ferry::find_root() else {
                bail!("no ferry root yet - make one with `ferry root init`")
            };
            let start = match workspace {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            let route = ferryman_channel::route_for(&start)?;
            // The workspace is the repository only when it actually looks like one. A
            // channel synced onto a machine that does not do the work has no repo here,
            // and inventing a path for it would be a lie the picker acts on.
            let repo = route
                .workspace
                .join(".git")
                .exists()
                .then(|| route.workspace.clone());
            if !root.adopt(&route.project_id, &route.communications, repo.as_deref())? {
                println!(
                    "not filed: {} is under this machine's temporary directory",
                    route.communications.display()
                );
                println!(
                    "  A scratch channel outlives nothing, and filing one would point \
                     {} at a path that is about to disappear.",
                    root.manifest_path().display()
                );
                return Ok(());
            }
            fleethome::publish_quiet(&root);
            println!("filed {} in {}", route.project_id, root.path.display());
            if let Some(line) = ferryman_ops::seat::seat_served(&root) {
                println!("  {line}");
            }
            println!("  channel  {}", route.communications.display());
            match &repo {
                Some(repo) => {
                    println!("  repo     {} (left where it is)", repo.display());
                    if let Ok(Some(link)) = root.link_repo(&route.project_id, repo) {
                        println!("  link     {}", link.display());
                    }
                }
                None => println!("  repo     none on this machine - channel only"),
            }
            // Filing does not un-archive, so say so rather than leave someone waiting for
            // a project that will not reappear.
            if root
                .archived()
                .iter()
                .any(|entry| entry.project_id == route.project_id)
            {
                println!(
                    "  note     {} is archived, so it stays out of `ferry root show`.\n\
                     \x20          bring it back with:  ferry root archive {} --restore",
                    route.project_id, route.project_id
                );
            }
        }

        RootCommand::Attach {
            folder,
            project,
            dry_run,
            all,
            skip,
        } => {
            let Some(root) = ferry::find_root() else {
                bail!("no ferry root yet - make one with `ferry root init`")
            };
            let folder = match folder {
                Some(path) => path,
                None => std::env::current_dir().context("read the current directory")?,
            };
            return fleetsetup::attach_command(
                &root,
                &folder,
                project.as_deref(),
                all,
                &skip,
                dry_run,
            );
        }

        RootCommand::Swarm { command } => {
            return fleetsetup::swarm_command(command);
        }

        RootCommand::Seat { name, remove } => {
            return fleetsetup::seat_command(&name, remove);
        }

        RootCommand::Archive { project, restore } => {
            let Some(root) = ferry::find_root() else {
                bail!("no ferry root yet - make one with `ferry root init`")
            };
            let filed = root
                .read()
                .projects
                .into_iter()
                .find(|entry| entry.project_id == project)
                .with_context(|| {
                    format!(
                        "no project '{project}' in {}",
                        root.manifest_path().display()
                    )
                })?;
            if !filed.channel.is_dir() {
                bail!(
                    "{project}'s channel is not on this machine ({}) - archive it from one that has it",
                    filed.channel.display()
                );
            }
            let Some(master) = ferry::master_of(&filed.channel)? else {
                bail!(
                    "{project} has no master, and only a project's master can archive it.\n\
                     \n\
                     Claim every project that has none:  ferry root master"
                );
            };
            // A machine master's key sits beside the repository; a person's is sealed in
            // the operator store. A channel-only project has no repository here, so the
            // ferry root stands in - it is local and never synced.
            let attachment = filed
                .repo
                .as_ref()
                .map(|repo| repo.join(".ferryman"))
                .filter(|attachment| attachment.is_dir())
                .unwrap_or_else(|| root.path.clone());
            let identity = signing_identity_in(&attachment, &master)?;
            let changed = root.archive(&project, !restore, &identity)?;
            let entry = root
                .read()
                .projects
                .into_iter()
                .find(|entry| entry.project_id == project);
            match (restore, changed) {
                (false, true) => {
                    println!("archived {project}");
                    if let Some(entry) = &entry {
                        println!(
                            "  channel  {}  (kept, and still synced)",
                            entry.channel.display()
                        );
                    }
                    println!("  Nothing moved and nothing was unshared. It is out of");
                    println!("  `ferry root show` and out of the anchor spread, on every machine");
                    println!("  that syncs the channel - the mark travels with it, signed by");
                    println!("  {master}, the master, so no other peer can fake it.");
                    println!("  Back with:  ferry root archive {project} --restore");
                }
                (false, false) => println!("{project} was already archived"),
                (true, true) => {
                    println!("restored {project}");
                    if let Some(entry) = &entry {
                        println!("  channel  {}", entry.channel.display());
                    }
                }
                (true, false) => println!("{project} was not archived"),
            }
        }

        RootCommand::Master { name, dry_run } => {
            use ferryman_channel::master::Claim;
            let Some(root) = ferry::find_root() else {
                bail!("no ferry root yet - make one with `ferry root init`")
            };
            let name = match name {
                Some(name) => name,
                None => {
                    let names =
                        ferryman_server::operators::OperatorStore::new(&root.path).names()?;
                    match names.as_slice() {
                        [one] => one.clone(),
                        [] => bail!(
                            "no person identity on this machine to make master.\n\
                             \n\
                             Make one:  ferry operator create --name <you>\n\
                             Or carry yours here:  ferry operator import"
                        ),
                        many => bail!(
                            "more than one person can sign here ({}) - say which with --name",
                            many.join(", ")
                        ),
                    }
                }
            };
            let projects: Vec<_> = root
                .read()
                .projects
                .into_iter()
                .filter(|entry| entry.channel.is_dir())
                .collect();
            let width = projects
                .iter()
                .map(|entry| entry.project_id.chars().count())
                .max()
                .unwrap_or(0);
            // One password, before the loop, for every channel.
            let identity = if dry_run {
                None
            } else {
                Some(signing_identity_in(&root.path, &name)?)
            };
            let (mut declared, mut already, mut left) = (0, 0, 0);
            for entry in &projects {
                let id = &entry.project_id;
                let said = match &identity {
                    None => match ferry::master_of(&entry.channel) {
                        Ok(Some(master)) if master.eq_ignore_ascii_case(&name) => {
                            already += 1;
                            format!("already {master}")
                        }
                        Ok(Some(master)) => {
                            left += 1;
                            format!("master is {master} - left alone")
                        }
                        Ok(None) => {
                            declared += 1;
                            format!("would declare {name}")
                        }
                        Err(error) => {
                            left += 1;
                            format!("left alone: {error:#}")
                        }
                    },
                    Some(identity) => {
                        // Where this project keeps machine-local state; a channel-only
                        // project uses the directory its channel sits in, as the roster's
                        // pins already do.
                        let attachment = entry
                            .repo
                            .as_ref()
                            .map(|repo| repo.join(".ferryman"))
                            .filter(|attachment| attachment.is_dir())
                            .or_else(|| entry.channel.parent().map(std::path::Path::to_path_buf))
                            .unwrap_or_else(|| root.path.clone());
                        match ferryman_channel::master::claim_if_masterless(
                            &entry.channel,
                            id,
                            &attachment,
                            identity,
                        ) {
                            Ok(Claim::Declared) => {
                                declared += 1;
                                format!("{name} is now master")
                            }
                            Ok(Claim::AlreadyTheirs) => {
                                already += 1;
                                format!("already {name}")
                            }
                            Ok(Claim::Other(master)) => {
                                left += 1;
                                format!("master is {master} - left alone")
                            }
                            Ok(Claim::KeyConflict) => {
                                left += 1;
                                format!("this channel knows {name} by a different key - left alone")
                            }
                            Err(error) => {
                                left += 1;
                                format!("failed: {error:#}")
                            }
                        }
                    }
                };
                println!("  {id:width$}  {said}");
            }
            println!();
            if dry_run {
                println!(
                    "{declared} would get {name} as master, {already} already have it, {left} left alone."
                );
                println!("Do it:  ferry root master");
            } else {
                println!(
                    "{declared} declared, {already} already {name}'s, {left} left alone. \
                     Syncthing carries it to every machine."
                );
            }
        }

        RootCommand::Forget {
            project,
            gone,
            dry_run,
        } => {
            let Some(root) = ferry::find_root() else {
                bail!("no ferry root yet - make one with `ferry root init`")
            };
            let targets: Vec<String> = match (&project, gone) {
                (Some(id), _) => vec![id.clone()],
                (None, true) => root
                    .unreachable()
                    .into_iter()
                    .map(|entry| entry.project_id)
                    .collect(),
                (None, false) => bail!(
                    "name a project, or pass --gone to clear every entry whose channel \
                     is not on this machine"
                ),
            };
            if targets.is_empty() {
                println!("nothing to forget: every entry's channel is on this machine");
                return Ok(());
            }
            // Say where it pointed as well as its name. An id alone does not let anyone
            // tell a dead scratch run from a project they are about to lose track of,
            // and this is the last moment the manifest can still answer that.
            let claimed: std::collections::HashMap<String, PathBuf> = root
                .read()
                .projects
                .into_iter()
                .map(|entry| (entry.project_id, entry.channel))
                .collect();
            for id in &targets {
                let where_it_pointed = claimed.get(id).map_or_else(
                    || "not in the manifest".to_string(),
                    |p| p.display().to_string(),
                );
                if dry_run {
                    println!("would forget  {id:<20}  {where_it_pointed}");
                } else if root.forget(id)? {
                    println!("forgot        {id:<20}  {where_it_pointed}");
                } else {
                    println!("not filed     {id:<20}  nothing to do");
                }
            }
            if dry_run {
                println!("\n  Nothing changed. Run it without --dry-run to do it.");
            } else {
                println!("\n  The manifest only. Channels and repositories are where they were.");
            }
        }
    }
    Ok(())
}

/// `ferry release` - prepare one, and see where it stands.
fn release_command(command: ReleaseCommand) -> Result<()> {
    let here = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };

    match command {
        ReleaseCommand::Prepare {
            workspace,
            agent,
            version,
            commit,
            ci_green,
            ci_summary,
            notes_file,
        } => {
            let route = here(workspace)?;
            let name = match agent {
                Some(name) => name,
                None => only_local_agent(&route)?,
            };
            let identity = signing_identity(&route, &name)?;

            let commit = match commit {
                Some(commit) => commit,
                None => head_commit(&route.workspace)?,
            };
            let notes = match notes_file {
                None => String::new(),
                Some(path) if path.as_os_str() == "-" => {
                    let mut buffer = String::new();
                    std::io::Read::read_to_string(&mut std::io::stdin(), &mut buffer)
                        .context("read the release notes from standard input")?;
                    buffer
                }
                Some(path) => std::fs::read_to_string(&path)
                    .with_context(|| format!("read the release notes from {}", path.display()))?,
            };

            let request = ferryman_channel::release::ReleaseRequest {
                version: version.clone(),
                commit: commit.clone(),
                prepared_by: name.clone(),
                prepared_at: chrono::Utc::now(),
                ci_green,
                ci_summary,
                notes,
                signed_by: None,
                signature: None,
            };
            let path = ferryman_channel::release::write_request(&route, &request, &identity)?;
            println!("{version} is waiting for a person.");
            println!("  commit  {commit}");
            println!("  at      {}", path.display());
            println!();
            println!("  Nothing on this machine can approve it. Open the dashboard and sign in:");
            println!("      ferry dashboard");
        }

        ReleaseCommand::Status { workspace, at } => {
            let route = here(workspace)?;
            let Some(request) = ferryman_channel::release::pending(&route) else {
                println!("no release is waiting.");
                return Ok(());
            };
            let now = chrono::Utc::now();
            println!("  {}  {}", request.version, request.commit);
            println!(
                "  prepared by {} {}",
                request.prepared_by,
                age_phrase(request.age_minutes(now))
            );
            println!(
                "  tests       {}",
                if request.ci_green {
                    format!("green - {}", request.ci_summary)
                } else {
                    "NOT GREEN".to_string()
                }
            );
            println!(
                "  request     {}",
                signature_line(&ferryman_channel::release::verify_request(
                    &request,
                    &route.agents
                ))
            );
            println!();

            // Ask the real question rather than a proxy for it: not "is there an
            // approval" but "would this be signed right now, at the commit that is
            // actually here". A status that answers the easier question is how a gate
            // gets discovered to be open.
            let at = match at {
                Some(at) => at,
                None => head_commit(&route.workspace).unwrap_or_else(|_| request.commit.clone()),
            };
            match ferryman_channel::release::may_sign(&route, &request, &at) {
                Ok(approval) => {
                    println!(
                        "  APPROVED by {} for {}",
                        approval.approved_by, approval.commit
                    );
                    println!("  This may be signed.");
                }
                Err(refusal) => {
                    println!("  NOT SIGNABLE");
                    println!("  {refusal}");
                }
            }
        }
    }
    Ok(())
}

/// The commit a workspace is sitting on, short form.
fn head_commit(workspace: &std::path::Path) -> Result<String> {
    let output = ferryman_channel::proc::command("git")
        .args([
            "-C",
            &workspace.display().to_string(),
            "rev-parse",
            "--short",
            "HEAD",
        ])
        .output()
        .context("ask git which commit this is")?;
    if !output.status.success() {
        anyhow::bail!(
            "git could not tell me the commit in {}: {}",
            workspace.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        )
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
}

fn marvin_command(command: MarvinCommand) -> Result<()> {
    let here = |workspace: Option<PathBuf>| -> Result<ferryman_channel::ProjectRoute> {
        let start = match workspace {
            Some(path) => path,
            None => std::env::current_dir().context("read the current directory")?,
        };
        ferryman_channel::route_for(&start)
    };

    match command {
        MarvinCommand::Brief {
            workspace,
            agent,
            objective,
            deadline,
            constraints,
            in_flight,
            decided,
            rejected,
            waiting_on_human,
            next,
        } => {
            let route = here(workspace)?;
            let name = match agent {
                Some(name) => name,
                None => only_local_agent(&route)?,
            };

            let sections = [
                &objective,
                &deadline,
                &constraints,
                &in_flight,
                &decided,
                &rejected,
                &waiting_on_human,
                &next,
            ];
            let nothing_to_write = sections.iter().all(|section| section.is_none());

            let existing = ferryman_channel::marvin::read_brief(&route, &name)?;

            if nothing_to_write {
                let Some(brief) = existing else {
                    println!("no brief for '{name}' yet.");
                    println!();
                    println!(
                        "  Start one:  ferry marvin brief --objective \"what this is all for\""
                    );
                    return Ok(());
                };
                print_brief(&brief, &route);
                return Ok(());
            }

            // Only the sections given are touched. An orchestrator recording one decision
            // mid-flight must not have to restate the other five, because the version that
            // costs six paragraphs is the version that stops being written.
            let mut brief = existing.unwrap_or_else(|| {
                ferryman_channel::marvin::Brief::new(&name, objective.as_deref().unwrap_or(""))
            });
            if let Some(value) = objective {
                brief.objective = value;
            }
            if let Some(value) = deadline {
                brief.deadline = Some(value).filter(|v| !v.trim().is_empty());
            }
            if let Some(value) = constraints {
                brief.constraints = value;
            }
            if let Some(value) = in_flight {
                brief.in_flight = value;
            }
            if let Some(value) = decided {
                brief.decided = value;
            }
            if let Some(value) = rejected {
                brief.rejected = value;
            }
            if let Some(value) = waiting_on_human {
                brief.waiting_on_human = value;
            }
            if let Some(value) = next {
                brief.next = value;
            }

            // `load_existing`, never `load_or_create`: minting a second key under a name the
            // roster already knows would make every signature it produces read as an impostor.
            let identity =
                ferryman_channel::AgentIdentity::load_existing(&name, &route.attachment)?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "no signing key for '{name}' on this machine, so a brief cannot be \
                             signed here. Write it on {name}'s own machine, or use --agent with \
                             a name this machine holds a key for."
                        )
                    })?;

            let path = ferryman_channel::marvin::write_brief(&route, &brief, &identity)?;
            println!("brief recorded at {}", path.display());
            println!("  A successor reads it with: ferry marvin resume");
        }

        MarvinCommand::Take {
            workspace,
            agent,
            note,
            force,
        } => {
            let route = here(workspace)?;
            let name = match agent {
                Some(name) => name,
                None => only_local_agent(&route)?,
            };
            let identity = signing_identity(&route, &name)?;
            let holding = ferryman_channel::marvin::take(&route, &identity, &note, force)?;
            println!("'{}' is holding Marvin.", holding.agent);
            println!("  Read what it knows:  ferry marvin resume");
            println!("  Keep it current:     ferry marvin brief --next \"...\"");
        }

        MarvinCommand::Release {
            workspace,
            agent,
            note,
        } => {
            let route = here(workspace)?;
            let name = match agent {
                Some(name) => name,
                None => only_local_agent(&route)?,
            };
            let identity = signing_identity(&route, &name)?;
            ferryman_channel::marvin::release(&route, &identity, &note)?;
            println!("'{name}' has let Marvin go. Its page of the memory stays where it is.");
        }

        MarvinCommand::List { workspace } => {
            let route = here(workspace)?;
            let briefs = ferryman_channel::marvin::list_briefs(&route)?;
            if briefs.is_empty() {
                println!("no orchestrator briefs in this channel yet.");
                return Ok(());
            }
            let now = chrono::Utc::now();
            for brief in briefs {
                println!(
                    "  {:<14} {:<18} {}",
                    brief.agent,
                    age_phrase(brief.age_minutes(now)),
                    brief.objective
                );
                println!(
                    "                 {}",
                    signature_line(&ferryman_channel::marvin::verify_brief(
                        &brief,
                        &route.agents
                    ))
                );
            }
        }

        MarvinCommand::Resume { workspace, agent } => {
            let route = here(workspace)?;
            let brief = match &agent {
                Some(name) => ferryman_channel::marvin::read_brief(&route, name)?,
                // No name given: the newest brief, because that is the one the fleet was
                // most recently being run from.
                None => ferryman_channel::marvin::list_briefs(&route)?
                    .into_iter()
                    .next(),
            };

            println!(
                "Marvin — the orchestrator's memory for '{}'",
                route.project_id
            );
            println!();

            // Who is holding it, and whether anybody has heard from them. A successor
            // that does not know this either duplicates a live orchestrator or waits for
            // one that is never coming back, and both are bad in different directions.
            let now = chrono::Utc::now();
            match ferryman_channel::marvin::current_holder(&route)? {
                Some(holding) if holding.has_gone_quiet(now) => {
                    println!(
                        "  '{}' held Marvin and was last heard from {}.",
                        holding.agent,
                        age_phrase(holding.quiet_minutes(now))
                    );
                    println!("  It is yours to take:  ferry marvin take");
                }
                Some(holding) => {
                    println!(
                        "  '{}' is holding Marvin and was heard from {}.",
                        holding.agent,
                        age_phrase(holding.quiet_minutes(now))
                    );
                    println!(
                        "  Another orchestrator is live - read on, but do not start issuing \
                         orders alongside it."
                    );
                }
                None => println!("  Nobody is holding Marvin.  Take it with:  ferry marvin take"),
            }
            println!();

            match &brief {
                Some(brief) => print_brief(brief, &route),
                None => {
                    println!("  No brief was left behind.");
                    println!(
                        "  Everything below is what the channel knows. What the last \
                         orchestrator knew is gone."
                    );
                }
            }

            // The roster, so a successor knows who it can address work to at all.
            println!();
            println!("  Who is in this fleet");
            if route.agents.is_empty() {
                println!("    nobody on the roster yet");
            }
            // Widths from the data, not from a guess. A fleet with one long agent name
            // otherwise turns the whole roster into ragged columns, and this text is
            // meant to be pasted into a successor as its opening context.
            let name_width = route
                .agents
                .iter()
                .map(|agent| agent.name.chars().count())
                .max()
                .unwrap_or(0);
            let role_width = route
                .agents
                .iter()
                .map(|agent| agent.role.chars().count())
                .max()
                .unwrap_or(0);
            for agent in &route.agents {
                let signing = if agent.public_key.is_some() {
                    "signs"
                } else {
                    "unsigned"
                };
                println!(
                    "    {:name_width$} {:role_width$} {}",
                    agent.name, agent.role, signing
                );
            }

            // Work in flight, from the channel rather than from the brief, so a stale brief
            // cannot hide a task. The two disagreeing is itself information.
            println!();
            println!("  Work the channel is carrying");
            let tasks = ferryman_channel::list_tasks(&route)?;
            let unfinished: Vec<_> = tasks
                .iter()
                .filter(|task| {
                    !matches!(
                        task.state(),
                        ferryman_channel::TaskState::Accepted | ferryman_channel::TaskState::Done
                    )
                })
                .collect();
            let id_width = unfinished
                .iter()
                .map(|task| task.order.id.chars().count())
                .max()
                .unwrap_or(0);
            let holder_width = unfinished
                .iter()
                .map(|task| task.holder().unwrap_or("-").chars().count())
                .max()
                .unwrap_or(0);
            let mut open = 0;
            for task in &tasks {
                if matches!(
                    task.state(),
                    ferryman_channel::TaskState::Accepted | ferryman_channel::TaskState::Done
                ) {
                    continue;
                }
                open += 1;
                println!(
                    "    {:id_width$} {:holder_width$} {:?}",
                    task.order.id,
                    task.holder().unwrap_or("-"),
                    task.state()
                );
            }
            if open == 0 {
                println!("    nothing open");
            }

            if let Some(brief) = &brief
                && !brief.waiting_on_human.trim().is_empty()
            {
                println!();
                println!("  Before anything else, these need the human");
                for line in brief.waiting_on_human.lines() {
                    println!("    {line}");
                }
            }

            println!();
            println!("  Keep this current as you work:  ferry marvin brief --next \"...\"");
        }
    }
    Ok(())
}

/// The projects this worker serves, for the lead keeper below.
static LEAD_ROUTES: std::sync::Mutex<Vec<(ferryman_channel::ProjectRoute, String)>> =
    std::sync::Mutex::new(Vec::new());
static LEAD_KEEPER: std::sync::Once = std::sync::Once::new();

/// Keep this worker's leads fresh while a pass is busy. The pass serves projects one after
/// another and can spend an hour running one project's orders; the lead of every project
/// it holds would read as silent all that time and be handed over. A thread refreshes the
/// holdings that are due every two minutes; asking and taking over stay in the pass.
fn keep_leads_while_busy(routes: Vec<(ferryman_channel::ProjectRoute, String)>) {
    *LEAD_ROUTES
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = routes;
    LEAD_KEEPER.call_once(|| {
        std::thread::spawn(|| {
            loop {
                // Paused or not: a pause stops new claims, never the lead.
                std::thread::sleep(std::time::Duration::from_secs(120));
                let routes = LEAD_ROUTES
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .clone();
                for (route, agent) in routes {
                    if let Ok(Some(identity)) =
                        ferryman_channel::AgentIdentity::load_existing(&agent, &route.attachment)
                    {
                        let _ =
                            ferryman_channel::lead::keep_own(&route, &identity, chrono::Utc::now());
                    }
                }
            }
        });
    });
}

fn custody(command: CustodyCommand) -> Result<()> {
    use ferryman_server::custody;
    let root = ferryman_channel::ferry::find_root().context("no ferry root here or above")?;
    match command {
        CustodyCommand::Ask { what } => {
            let me = ferryman_ops::fleethome::machine_identity(&root)?;
            let (id, new) = match what {
                CustodyAsk::Setup { project } => custody::ask_setup(&root, &me, &project)?,
                CustodyAsk::RelayHome { machine } => {
                    if !ferryman_channel::canonical_agent_name(me.name())
                        .eq_ignore_ascii_case(&machine)
                    {
                        bail!(
                            "run this on {machine}: only it can vouch for its own relay keys                              (this machine is {})",
                            me.name()
                        );
                    }
                    let encryption = ferryman_channel::secrets::EncryptionIdentity::load_or_create(
                        me.name(),
                        &root.fleet_local(),
                    )?;
                    custody::ask_relay_home(&root, &me, &encryption.public_key_hex())?
                }
            };
            println!(
                "{} card {id} in the fleet home: approve it on the phone or the dashboard",
                if new { "filed" } else { "already filed:" }
            );
        }
        CustodyCommand::Status => {
            println!(
                "custody: {}",
                if !custody::available() {
                    custody::UNAVAILABLE
                } else if custody::kept(&root) {
                    "on (this PC keeps the master's key for approved actions)"
                } else {
                    "off"
                }
            );
            let log = custody::log(&root);
            for line in log.iter().rev().take(10) {
                println!(
                    "  {}  {}  {}  by {}: {}",
                    line.at.format("%Y-%m-%d %H:%M"),
                    line.project,
                    line.question,
                    line.answered_by,
                    line.signed.join("; ")
                );
            }
            if log.is_empty() {
                println!("  nothing signed yet");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod live_pickup_tests;

#[cfg(test)]
mod tests {

    #[test]
    fn a_worker_whose_storage_is_there_starts_at_once() {
        let here = tempfile::tempdir().unwrap();
        let started = std::time::Instant::now();
        super::wait_for_storage(&[Some(here.path().to_path_buf()), None]);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
    }

    use super::{plausible_email, slug_of};
    use std::path::Path;

    #[test]
    fn a_placeholder_git_email_is_not_taken_as_the_contact_address() {
        assert!(plausible_email("a@b.io"));
        assert!(plausible_email("1+x@users.noreply.github.com"));
        for bad in [
            "test@example.com",
            "t@Example.ORG",
            "me@box.local",
            "x@y",
            "@z.io",
        ] {
            assert!(!plausible_email(bad), "{bad}");
        }
    }

    #[test]
    fn slug_derives_from_the_directory_name() {
        assert_eq!(slug_of(Path::new("/srv/repos/ferryman")), "ferryman");
        assert_eq!(slug_of(Path::new("/home/you/My Project")), "my-project");
        assert_eq!(
            slug_of(Path::new("/tmp/groundcrew_borrows")),
            "groundcrew-borrows"
        );
        assert_eq!(slug_of(Path::new("/tmp/foo--bar--")), "foo-bar");
        assert_eq!(slug_of(Path::new("/")), "");
    }

    /// How long the access lasts is chosen on every invitation: no `--access`, no code, and
    /// the value is a number of days or `forever`. A machine added under your own identity
    /// has no term of its own, so it neither needs nor takes one.
    #[test]
    fn an_invitation_has_to_say_how_long_the_access_lasts() {
        use clap::Parser;
        let create = |words: &[&str]| {
            let mut all = vec!["ferry", "team", "invite", "create"];
            all.extend_from_slice(words);
            super::Cli::try_parse_from(all)
        };
        let access = |words: &[&str]| match create(words).unwrap().command {
            super::Command::Team {
                command:
                    super::TeamCommand::Invite {
                        action: super::InviteAction::Create { access, .. },
                    },
            } => access,
            _ => panic!("not an invitation"),
        };
        assert!(create(&["--name", "carol"]).is_err(), "no default");
        assert_eq!(
            access(&["--name", "carol", "--access", "30"]),
            Some(super::AccessLength::Days(30))
        );
        for forever in ["forever", "FOREVER", "none"] {
            assert_eq!(
                access(&["--access", forever]),
                Some(super::AccessLength::Forever)
            );
        }
        for bad in ["0", "-3", "3651", "soon", ""] {
            assert!(create(&["--access", bad]).is_err(), "{bad:?}");
        }
        // The CODE's validity is a different flag with its own default.
        assert!(create(&["--access", "7", "--expires-days", "1"]).is_ok());
        let machine = ["--as-identity", "josh", "--machine", "beastly"];
        assert_eq!(access(&machine), None);
        let mut with_access = machine.to_vec();
        with_access.extend(["--access", "7"]);
        assert!(create(&with_access).is_err(), "a machine inherits; no term");
    }

    /// `--file` repeats and takes `path[=name]`; `--seal-to` needs a file; the `files`
    /// subcommands parse.
    #[test]
    fn the_order_file_flags_and_the_files_commands_parse() {
        use clap::Parser;
        let parsed = super::Cli::try_parse_from([
            "ferry",
            "channel",
            "order",
            "--id",
            "t-files",
            "--task",
            "set up the broker",
            "--file",
            "X:/bin/sovgit",
            "--file",
            "X:/bin/other=renamed",
            "--seal-to",
            "grouchly,wisp",
        ])
        .unwrap();
        let super::Command::Channel {
            command: super::Channel::Order { file, seal_to, .. },
        } = parsed.command
        else {
            panic!("not an order");
        };
        assert_eq!(file, ["X:/bin/sovgit", "X:/bin/other=renamed"]);
        assert_eq!(seal_to, ["grouchly", "wisp"]);

        let sealed_nothing = super::Cli::try_parse_from([
            "ferry",
            "channel",
            "order",
            "--id",
            "t-1",
            "--task",
            "x",
            "--seal-to",
            "grouchly",
        ]);
        assert!(sealed_nothing.is_err(), "sealing needs files to seal");

        for words in [
            &["ferry", "channel", "files", "list"][..],
            &["ferry", "channel", "files", "show", "t-files"],
            &["ferry", "channel", "files", "gc", "--dry-run"],
            &[
                "ferry",
                "channel",
                "files",
                "policy",
                "--retention-days",
                "14",
            ],
        ] {
            assert!(
                super::Cli::try_parse_from(words.iter().copied()).is_ok(),
                "{words:?}"
            );
        }
    }

    /// The new order flags parse the way the docs show them: `--touches` takes several
    /// globs, the interface is `name@version:side`, and nothing is required.
    #[test]
    fn the_order_flags_for_contracts_and_file_locks_parse() {
        use clap::Parser;
        let parsed = super::Cli::try_parse_from([
            "ferry",
            "channel",
            "order",
            "--id",
            "t-api",
            "--task",
            "implement it",
            "--interface",
            "user-api@1:provides",
            "--touches",
            "src/api/**",
            "tests/api/**",
            "--allow-overlap",
            "--result-schema",
            "shape.json",
        ])
        .unwrap();
        let super::Command::Channel {
            command:
                super::Channel::Order {
                    touches,
                    allow_overlap,
                    interface,
                    result_schema,
                    ..
                },
        } = parsed.command
        else {
            panic!("not an order");
        };
        assert_eq!(touches, ["src/api/**", "tests/api/**"]);
        assert!(allow_overlap);
        assert_eq!(interface.unwrap().describe(), "user-api@1:provides");
        assert_eq!(result_schema.unwrap(), Path::new("shape.json"));

        let bare =
            super::Cli::try_parse_from(["ferry", "channel", "order", "--id", "t-1", "--task", "x"])
                .unwrap();
        let super::Command::Channel {
            command:
                super::Channel::Order {
                    touches,
                    allow_overlap,
                    interface,
                    result_schema,
                    ..
                },
        } = bare.command
        else {
            panic!("not an order");
        };
        assert!(touches.is_empty() && !allow_overlap);
        assert!(interface.is_none() && result_schema.is_none());

        let refused = super::Cli::try_parse_from([
            "ferry",
            "channel",
            "order",
            "--id",
            "t-1",
            "--task",
            "x",
            "--interface",
            "nope",
        ]);
        assert!(refused.is_err(), "an interface needs a version and a side");
    }

    /// `--kind`, `--needs` and `--size` parse the way the docs show them, and a typo is
    /// refused rather than signed into an order.
    #[test]
    fn order_needs_flags_parse_and_refuse_typos() {
        use clap::Parser;
        use ferryman_channel::{
            capability::Modality,
            work::{Size, WorkKind},
        };
        let parsed = super::Cli::try_parse_from([
            "ferry",
            "channel",
            "order",
            "--id",
            "t-v",
            "--task",
            "describe the screenshot",
            "--kind",
            "research",
            "--needs",
            "vision,audio_in",
            "--size",
            "small",
            "--min-context-k",
            "32",
        ])
        .unwrap();
        let super::Command::Channel {
            command:
                super::Channel::Order {
                    kind,
                    needs,
                    size,
                    min_context_k,
                    ..
                },
        } = parsed.command
        else {
            panic!("not an order");
        };
        assert_eq!(kind, Some(WorkKind::Research));
        assert_eq!(needs, [Modality::Vision, Modality::AudioIn]);
        assert_eq!(size, Some(Size::Small));
        assert_eq!(min_context_k, Some(32));

        let spaced = super::Cli::try_parse_from([
            "ferry", "channel", "order", "--id", "t-w", "--task", "x", "--needs", "vision",
            "image", "--kind", "code",
        ])
        .unwrap();
        let super::Command::Channel {
            command: super::Channel::Order { needs, kind, .. },
        } = spaced.command
        else {
            panic!("not an order");
        };
        assert_eq!(needs, [Modality::Vision, Modality::Image]);
        assert_eq!(kind, Some(WorkKind::CodeChange));

        for bad in [
            ["--kind", "cooking"],
            ["--needs", "smell"],
            ["--size", "huge"],
        ] {
            let refused = super::Cli::try_parse_from([
                "ferry", "channel", "order", "--id", "t-1", "--task", "x", bad[0], bad[1],
            ]);
            assert!(refused.is_err(), "{bad:?} should be refused");
        }
    }

    #[test]
    fn contract_subcommands_take_a_reference() {
        use clap::Parser;
        for words in [
            vec!["ferry", "contract", "propose", "user-api.json"],
            vec!["ferry", "contract", "lock", "user-api@1"],
            vec!["ferry", "contract", "reject", "user-api@1"],
            vec!["ferry", "contract", "show", "user-api@1", "--json"],
            vec!["ferry", "contract", "list"],
        ] {
            assert!(
                super::Cli::try_parse_from(words.iter().copied()).is_ok(),
                "{words:?}"
            );
        }
        assert!(super::Cli::try_parse_from(["ferry", "contract", "lock"]).is_err());
    }

    /// A schema file with a misspelled key is refused, not quietly weakened.
    #[test]
    fn a_schema_file_is_read_strictly() {
        let dir = tempfile::tempdir().unwrap();
        let good = dir.path().join("good.json");
        std::fs::write(
            &good,
            r#"{"type":"object","required":["id"],"properties":{"id":{"type":"integer"}}}"#,
        )
        .unwrap();
        let shape = super::read_shape_file(&good).unwrap();
        assert!(shape.check(&serde_json::json!({ "id": 1 })).is_empty());
        assert_eq!(
            shape.check(&serde_json::json!({ "id": "x" })),
            ["result.id: expected integer, got string"]
        );

        let typo = dir.path().join("typo.json");
        std::fs::write(&typo, r#"{"type":"object","requird":["id"]}"#).unwrap();
        assert!(super::read_shape_file(&typo).is_err());
        let missing = dir.path().join("missing.json");
        assert!(super::read_shape_file(&missing).is_err());
        let not_json = dir.path().join("not.json");
        std::fs::write(&not_json, "{").unwrap();
        assert!(super::read_shape_file(&not_json).is_err());
    }

    /// A starter app file appears only for a project with a web server, carries the port it
    /// found, keeps a TODO url, and is never overwritten.
    #[test]
    fn starter_app_manifest_follows_the_web_server() {
        use super::{Value, detect_web_server, starter_app_manifest};
        let bare = tempfile::tempdir().unwrap();
        std::fs::write(
            bare.path().join("compose.yaml"),
            "services:\n  db:\n    image: postgres:16\n",
        )
        .unwrap();
        assert_eq!(starter_app_manifest(bare.path(), "bare")["state"], "none");
        assert!(!bare.path().join("ferryman-app.json").exists());

        let web = tempfile::tempdir().unwrap();
        std::fs::write(
            web.path().join("compose.yaml"),
            "services:\n  web:\n    ports:\n      - \"127.0.0.1:8081:80\"\n",
        )
        .unwrap();
        let first = starter_app_manifest(web.path(), "Shelf Stable");
        assert_eq!(first["state"], "written");
        assert_eq!(first["port"], 8081);
        let text = std::fs::read_to_string(web.path().join("ferryman-app.json")).unwrap();
        let app: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(app["apps"][0]["url"], "TODO");
        assert_eq!(app["apps"][0]["id"], "shelf-stable-web");
        assert_eq!(
            starter_app_manifest(web.path(), "Shelf Stable")["state"],
            "present"
        );

        let script = tempfile::tempdir().unwrap();
        std::fs::write(
            script.path().join("package.json"),
            r#"{"scripts":{"dev":"vite --port 5173"}}"#,
        )
        .unwrap();
        assert_eq!(
            detect_web_server(script.path()),
            Some((Some(5173), "package.json dev script".to_string()))
        );
    }

    /// A seed is created once, used silently after that, and never created unattended.
    #[test]
    fn enable_creates_a_seed_once_and_never_unattended() {
        let machine = tempfile::tempdir().unwrap();

        let (report, phrase) = super::ensure_operator_seed(machine.path(), true).unwrap();
        assert_eq!(report.state, "created");
        assert!(report.fingerprint.is_some());
        let phrase = phrase.expect("a created seed carries its phrase once");
        assert_eq!(phrase.split_whitespace().count(), 24);

        // Re-running uses the seed and never re-displays the phrase.
        let (report, phrase) = super::ensure_operator_seed(machine.path(), true).unwrap();
        assert_eq!(report.state, "present");
        assert!(phrase.is_none());

        // Unattended runs never create a seed.
        let fresh = tempfile::tempdir().unwrap();
        let (report, phrase) = super::ensure_operator_seed(fresh.path(), false).unwrap();
        assert_eq!(report.state, "absent");
        assert!(phrase.is_none());
        assert!(!ferryman_channel::seed::OperatorSeed::path_in(fresh.path()).exists());
    }

    /// `ferry engines` reads the current project too when the ferry root does not list it,
    /// and never lists a project twice. `--all`, `--workspace` and every other command read
    /// `target_routes` unchanged.
    #[test]
    fn engines_routes_add_the_current_project_once() {
        let route = |id: &str| ferryman_channel::ProjectRoute {
            project_id: id.to_string(),
            workspace: std::path::PathBuf::from(format!("/work/{id}")),
            attachment: std::path::PathBuf::from(format!("/work/{id}/.ferryman")),
            communications: std::path::PathBuf::from(format!("/comms/{id}")),
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        let root = vec![route("a"), route("b")];
        // Not in the root: appended after what the root lists.
        let ids = |routes: Vec<ferryman_channel::ProjectRoute>| -> Vec<String> {
            routes.into_iter().map(|r| r.project_id).collect()
        };
        assert_eq!(
            ids(super::with_current_project(root.clone(), Some(route("c")))),
            ["a", "b", "c"]
        );
        // Already in the root: nothing changes.
        assert_eq!(
            ids(super::with_current_project(root.clone(), Some(route("b")))),
            ["a", "b"]
        );
        // Outside any project: the root's list as it was.
        assert_eq!(ids(super::with_current_project(root, None)), ["a", "b"]);
    }

    /// The same project reached by another spelling of its path is not a second project:
    /// `..` and links everywhere, and on Windows `\` against `/` and upper against lower
    /// case, which would otherwise count its engines and checks twice.
    #[test]
    fn engines_routes_do_not_count_one_project_twice_under_two_spellings() {
        let dir = tempfile::tempdir().unwrap();
        let attachment = dir.path().join("proj").join(".ferryman");
        std::fs::create_dir_all(&attachment).unwrap();
        std::fs::create_dir_all(dir.path().join("other")).unwrap();
        let route = |attachment: std::path::PathBuf| ferryman_channel::ProjectRoute {
            project_id: "p".to_string(),
            workspace: attachment.clone(),
            attachment,
            communications: dir.path().join("comms"),
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        let roundabout = dir
            .path()
            .join("other")
            .join("..")
            .join("proj")
            .join(".ferryman");
        assert_ne!(roundabout, attachment, "written differently");
        let got =
            super::with_current_project(vec![route(attachment.clone())], Some(route(roundabout)));
        assert_eq!(got.len(), 1, "one project, reached two ways");
        // A project that is somewhere else is still added.
        let elsewhere = dir.path().join("other");
        let got = super::with_current_project(vec![route(attachment)], Some(route(elsewhere)));
        assert_eq!(got.len(), 2);
    }

    #[cfg(windows)]
    #[test]
    fn windows_paths_that_differ_in_case_or_slash_are_the_same_place() {
        use std::path::Path;
        assert!(super::same_place(
            Path::new(r"C:\Work\Proj\.ferryman"),
            Path::new("c:/work/proj/.ferryman")
        ));
        assert!(!super::same_place(
            Path::new(r"C:\Work\Proj\.ferryman"),
            Path::new(r"C:\Work\Other\.ferryman")
        ));
    }

    /// `identity show` reports which keys derive from the seed, and it skips the
    /// encryption keys that live beside them.
    #[test]
    fn machine_identities_separates_derived_from_rotated() {
        use ferryman_channel::seed::OperatorSeed;
        let machine = tempfile::tempdir().unwrap();
        let seed = OperatorSeed::create_in(machine.path()).unwrap();

        // A key derived from the seed, exactly as `load_or_create` would persist it.
        let derived = seed.signing_identity("fang").unwrap();
        let keys = machine.path().join("keys");
        std::fs::create_dir_all(&keys).unwrap();
        std::fs::write(keys.join("fang.key"), hex::encode(derived.seed_bytes())).unwrap();
        // A rotated key that predates the seed, and an encryption key that is not an
        // identity at all.
        std::fs::write(keys.join("rotated.key"), hex::encode([0x77u8; 32])).unwrap();
        std::fs::write(keys.join("fang.enc.key"), hex::encode([0x33u8; 32])).unwrap();

        let identities = super::machine_identities(machine.path(), &seed).unwrap();
        assert_eq!(
            identities,
            vec![("fang".to_string(), true), ("rotated".to_string(), false),]
        );
    }

    /// One worker for every project: the flag, with the config's home and the folder both
    /// nameable, and the enrolment flag that goes with it.
    #[test]
    fn the_fleet_worker_flags_parse() {
        use clap::Parser;
        let parsed = super::Cli::try_parse_from([
            "ferry",
            "agent",
            "run",
            "--all-projects",
            "--workspace",
            "X:/ferryman",
            "--comms",
            "X:/ferry/comms",
            "--dry-run",
        ])
        .unwrap();
        let super::Command::Agent {
            command:
                super::Agent::Run {
                    all_projects,
                    workspace,
                    comms,
                    dry_run,
                    ..
                },
        } = parsed.command
        else {
            panic!("not agent run")
        };
        assert!(all_projects && dry_run);
        assert!(workspace.is_some() && comms.is_some());

        let parsed = super::Cli::try_parse_from([
            "ferry", "team", "approve", "ichabod", "--all", "--as", "josh",
        ])
        .unwrap();
        let super::Command::Team {
            command:
                super::TeamCommand::Approve {
                    all,
                    as_master,
                    role,
                    ..
                },
        } = parsed.command
        else {
            panic!("not team approve")
        };
        assert!(all);
        assert_eq!(as_master.as_deref(), Some("josh"));
        assert!(role.is_none(), "the role is worker unless one is named");
    }

    /// `--as` only means something to the bulk form, and the bulk form is not a single
    /// project's: neither is accepted silently.
    #[test]
    fn enrolling_everywhere_refuses_what_only_makes_sense_for_one_project() {
        use clap::Parser;
        assert!(
            super::Cli::try_parse_from(["ferry", "team", "approve", "ichabod", "--as", "josh"])
                .is_err()
        );
        assert!(
            super::Cli::try_parse_from([
                "ferry",
                "team",
                "approve",
                "ichabod",
                "--all",
                "--workspace",
                "X:/one"
            ])
            .is_err()
        );
        // And the single-project form is as it was.
        assert!(
            super::Cli::try_parse_from(["ferry", "team", "approve", "ichabod", "--role", "worker"])
                .is_ok()
        );
    }
    #[test]
    fn secret_workspace_is_accepted_before_or_after_set() {
        use clap::Parser;
        for args in [
            [
                "ferry",
                "channel",
                "secret",
                "--workspace",
                "/w",
                "set",
                "--to",
                "a",
                "DEEPSEEK_API_KEY",
            ],
            [
                "ferry",
                "channel",
                "secret",
                "set",
                "--workspace",
                "/w",
                "--to",
                "a",
                "DEEPSEEK_API_KEY",
            ],
        ] {
            let parsed = super::Cli::try_parse_from(args).unwrap();
            let super::Command::Channel {
                command: super::Channel::Secret { workspace, command },
            } = parsed.command
            else {
                panic!("not a secret command");
            };
            assert_eq!(workspace.as_deref(), Some(Path::new("/w")), "{args:?}");
            let super::SecretCommand::Set { name, to, .. } = command else {
                panic!("not set");
            };
            assert_eq!(name, "DEEPSEEK_API_KEY");
            assert_eq!(to, "a");
        }
    }

    #[test]
    fn a_secret_name_is_a_label_not_a_key() {
        assert!(super::secret_name_ok("DEEPSEEK_API_KEY"));
        assert!(super::secret_name_ok("GH_TOKEN"));
        assert!(!super::secret_name_ok("nvapi-AbC123"));
        assert!(!super::secret_name_ok("sk-abc123"));
        assert!(!super::secret_name_ok("github_pat_11ABC"));
        assert!(!super::secret_name_ok("DEEPSEEK_API_KEY=sk-abc"));
        assert!(!super::secret_name_ok("deepseek_api_key"));
        assert!(!super::secret_name_ok(""));
    }

    #[test]
    fn recipients_are_checked_before_the_key_is_asked_for() {
        let dir = tempfile::tempdir().unwrap();
        let comms = dir.path().join("comms");
        std::fs::create_dir_all(comms.join("agents")).unwrap();
        let write = |name: &str, enc: Option<&str>| {
            let agent = ferryman_channel::AgentRoute {
                name: name.into(),
                role: "worker".into(),
                capabilities: Vec::new(),
                public_key: None,
                encryption_key: enc.map(str::to_string),
            };
            std::fs::write(
                comms.join("agents").join(format!("{name}.json")),
                serde_json::to_vec_pretty(&agent).unwrap(),
            )
            .unwrap();
        };
        write("harbor", Some("aa"));
        write("nokey", None);
        let route = ferryman_channel::ProjectRoute {
            project_id: "p".to_string(),
            workspace: dir.path().to_path_buf(),
            attachment: dir.path().join(".ferryman"),
            communications: comms.clone(),
            shared_remote: String::new(),
            git_remote: String::new(),
            git_visibility: String::new(),
            agents: Vec::new(),
        };
        assert!(super::check_secret_recipients(&route, &["harbor".into()]).is_ok());
        let none = super::check_secret_recipients(&route, &[])
            .unwrap_err()
            .to_string();
        assert!(none.contains("--to"), "{none}");
        for bad in ["ghost", "nokey"] {
            let err = super::check_secret_recipients(&route, &["harbor".into(), bad.into()])
                .unwrap_err()
                .to_string();
            assert!(
                err.contains(bad) && err.contains("harbor"),
                "names the bad one and who can: {err}"
            );
        }
    }

    /// `ferry work` takes the four hand-in verbs, and `accept` can be told not to push.
    #[test]
    fn the_work_verbs_parse() {
        use clap::Parser;
        let accept = super::Cli::try_parse_from([
            "ferry",
            "work",
            "accept",
            "t-api",
            "--workspace",
            "repo",
            "--no-push",
        ])
        .unwrap();
        let super::Command::Work {
            command:
                super::WorkCommand::Accept {
                    order,
                    workspace,
                    no_push,
                    ..
                },
        } = accept.command
        else {
            panic!("expected work accept");
        };
        assert_eq!(order, "t-api");
        assert_eq!(workspace, Some(std::path::PathBuf::from("repo")));
        assert!(no_push);

        let hand_in = super::Cli::try_parse_from([
            "ferry", "work", "hand-in", "--order", "t-api", "--base", "abc123",
        ])
        .unwrap();
        assert!(matches!(
            hand_in.command,
            super::Command::Work {
                command: super::WorkCommand::HandIn { base: Some(_), .. }
            }
        ));
        assert!(
            super::Cli::try_parse_from(["ferry", "work", "reject", "t-api"]).is_err(),
            "a rejection needs its reason"
        );
        assert!(super::Cli::try_parse_from(["ferry", "work", "list", "--json"]).is_ok());
    }
}

#[cfg(test)]
mod priority_flag_tests {
    use clap::Parser;

    fn parsed(extra: &[&str]) -> Result<Option<ferryman_channel::Priority>, clap::Error> {
        let mut args = vec!["ferry", "channel", "order", "--id", "t-1", "--task", "x"];
        args.extend_from_slice(extra);
        let cli = super::Cli::try_parse_from(args)?;
        let super::Command::Channel {
            command: super::Channel::Order { priority, .. },
        } = cli.command
        else {
            panic!("not an order");
        };
        Ok(priority)
    }

    #[test]
    fn priority_is_high_normal_or_low_and_optional() {
        use ferryman_channel::Priority::{High, Low, Normal};
        assert_eq!(parsed(&[]).unwrap(), None);
        assert_eq!(parsed(&["--priority", "high"]).unwrap(), Some(High));
        assert_eq!(parsed(&["--priority", "Normal"]).unwrap(), Some(Normal));
        assert_eq!(parsed(&["--priority", "low"]).unwrap(), Some(Low));
        assert!(parsed(&["--priority", "urgent"]).is_err());
    }
}
