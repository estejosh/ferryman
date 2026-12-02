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
            // No CPU-heavy lane exists yet, so there are no CPU jobs to hand over.
            let (stop, mut problems) = fullstop::engage(now, &reason, &[], &Os)?;
            problems.extend(gpu_step()?);
            say(json, "full stop in force", Some(&stop), &problems);
        }
        SchedCommand::Resume { json } => match fullstop::end(&Os)? {
            Some((stop, mut problems)) => {
                problems.extend(gpu_step()?);
                say(json, "full stop ended", Some(&stop), &problems);
            }
            None => say(json, "no full stop was in force", None, &[]),
        },
        SchedCommand::Status { json } => match fullstop::current(now) {
            Some(stop) => say(json, "full stop in force", Some(&stop), &[]),
            None => say(json, "no full stop", None, &[]),
        },
    }
    Ok(0)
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

fn say(json: bool, headline: &str, stop: Option<&Stop>, problems: &[String]) {
    let until = stop.map(|s| until_text(s.until));
    if json {
        let value = json!({
            "full_stop": stop.is_some(),
            "since": stop.map(|s| s.since),
            "until": stop.map(|s| s.until),
            "reason": stop.map(|s| s.reason.clone()),
            "suspended": stop.map(|s| s.suspended.clone()),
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
