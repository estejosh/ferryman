//! `ferry sched ...`: the full stop (ferryman_ops::fullstop, Josh's one button for a meeting).
//!
//! The tray's button runs `ferry sched stop` and `ferry sched resume`, and scripts use the
//! same two. Pressing it does the GPU part at once, so the card is free within seconds rather
//! than on the worker's next pass.

use anyhow::Result;
use chrono::{DateTime, Utc};
use clap::Subcommand;
use ferryman_ops::fullstop::{self, Os, Stop};
use ferryman_ops::gpu::{Gpu, GpuConfig};
use serde_json::json;

#[derive(Subcommand, Debug, Clone)]
pub enum SchedCommand {
    /// Full stop, for a meeting: no new GPU grants, GPU jobs stopped and their servers
    /// unloaded, this machine's CPU jobs suspended. Lasts three hours unless resumed.
    /// Remote work keeps running.
    Stop {
        /// Why it was pressed, kept with the stop.
        #[arg(long, default_value = "stopped from the command line")]
        reason: String,
        #[arg(long)]
        json: bool,
    },
    /// End the full stop now: suspended jobs continue and the waiting line starts again.
    Resume {
        #[arg(long)]
        json: bool,
    },
    /// Whether a full stop is in force, and when it ends.
    Status {
        #[arg(long)]
        json: bool,
    },
}

/// `ferry sched ...`. Exits 0 unless the state could not be read or written.
///
/// # Errors
/// The full stop's state, or the GPU lane's, could not be read or written.
pub fn command(command: SchedCommand) -> Result<i32> {
    let now = ferryman_ops::gpu::now();
    match command {
        SchedCommand::Stop { reason, json } => {
            // The jobs this machine started: the worker lists each engine process there, with
            // the start time it read from the OS, so a pid reused by someone else is never
            // suspended. They are suspended, not killed, and continued on resume.
            let jobs = fullstop::jobs();
            let pids: Vec<u32> = jobs.iter().map(|job| job.pid).collect();
            let (stop, mut problems) = fullstop::engage(now, &reason, &pids, &Os)?;
            problems.extend(gpu_step()?);
            let (recorded, record_problems) = record(
                "full-stop",
                &format!(
                    "full stop pressed: {reason}; no new work until {}; {} CPU job(s) suspended; \
                     the GPU lane is halted and its tenant servers unloaded",
                    until_text(stop.until),
                    stop.suspended.len(),
                ),
            );
            problems.extend(record_problems);
            say(
                json,
                "full stop in force",
                Some(&stop),
                true,
                &problems,
                recorded,
            );
        }
        SchedCommand::Resume { json } => match fullstop::end(&Os)? {
            Some((stop, mut problems)) => {
                problems.extend(gpu_step()?);
                let (recorded, record_problems) = record(
                    "full-stop-end",
                    &format!(
                        "full stop ended by resume; {} suspended CPU job(s) continued and the \
                         waiting line starts again",
                        stop.suspended.len(),
                    ),
                );
                problems.extend(record_problems);
                say(
                    json,
                    "full stop ended",
                    Some(&stop),
                    false,
                    &problems,
                    recorded,
                );
            }
            None => say(json, "no full stop was in force", None, false, &[], false),
        },
        SchedCommand::Status { json } => {
            let jobs = fullstop::jobs();
            match fullstop::current(now) {
                Some(stop) => say(
                    json,
                    &format!("full stop in force ({} jobs suspended)", jobs.len()),
                    Some(&stop),
                    true,
                    &[],
                    false,
                ),
                None => say(json, "no full stop", None, false, &[], false),
            }
        }
    }
    Ok(0)
}

/// Record the stop in the fleet channel as a signed entry. `false` when there is no fleet
/// channel here, which is not a failure: the stop itself is local.
fn record(kind: &str, summary: &str) -> (bool, Vec<String>) {
    match fullstop::record_for_machine(kind, summary) {
        Ok(Some(_)) => (true, Vec::new()),
        Ok(None) => (false, Vec::new()),
        Err(error) => (
            false,
            vec![format!(
                "the full stop was not recorded in the fleet channel: {error:#}"
            )],
        ),
    }
}

/// One turn of the GPU lane, so a stop or a resume takes effect now.
fn gpu_step() -> Result<Vec<String>> {
    let config = match ferryman_channel::ferry::find_root() {
        Some(root) => GpuConfig::load(&root.path)?,
        None => GpuConfig::default(),
    };
    let Some(dir) = ferryman_ops::gpu::state_dir() else {
        return Ok(Vec::new());
    };
    Gpu::new(dir, config).step()
}

fn say(
    json: bool,
    headline: &str,
    stop: Option<&Stop>,
    in_force: bool,
    problems: &[String],
    recorded: bool,
) {
    let until = stop.map(|s| until_text(s.until));
    if json {
        let value = json!({
            "full_stop": in_force,
            "since": stop.map(|s| s.since),
            "until": stop.map(|s| s.until),
            "reason": stop.map(|s| s.reason.clone()),
            "suspended": stop.map(|s| s.suspended.clone()),
            "recorded_in_channel": recorded,
            "problems": problems,
        });
        println!("{value}");
        return;
    }
    match (stop, until) {
        (Some(stop), Some(until)) => {
            println!("{headline}: until {until} ({})", stop.reason);
        }
        _ => println!("{headline}"),
    }
    for problem in problems {
        println!("  - {problem}");
    }
}

fn until_text(until: u64) -> String {
    DateTime::<Utc>::from_timestamp(i64::try_from(until).unwrap_or(i64::MAX), 0)
        .map_or_else(|| until.to_string(), |at| at.to_rfc3339())
}
