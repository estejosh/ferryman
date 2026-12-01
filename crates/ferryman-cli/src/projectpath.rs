//! `ferry path`: a project's PATH.md (docs/PATH.md). Shows its stage and next steps, checks
//! which exit criteria of the current stage hold, and raises a tap to the human when they
//! all hold and the project can move on.

use anyhow::{Context, Result};
use clap::Subcommand;
use ferryman_channel::project_path::{self, Met, PathPlan};
use ferryman_channel::{AgentIdentity, ProjectRoute, TaskState};

use crate::suggest::route_of;

/// The answers offered on a stage-advance tap.
const ADVANCE_OPTIONS: [&str; 2] = ["approve", "reject"];

#[derive(Subcommand, Debug, Clone)]
pub enum PathCommand {
    /// Print the project's stage, its stage list and next steps, from PATH.md.
    Show {
        /// The project. Defaults to the one you are standing in.
        project: Option<String>,
    },
    /// Say which exit criteria of the current stage hold.
    Check {
        /// The project. Defaults to the one you are standing in.
        project: Option<String>,
    },
    /// When every exit criterion of the current stage holds, raise a tap to the human to
    /// move to the next stage. Does nothing otherwise. Nothing moves until the human says
    /// yes; the project then changes the `Stage:` line in its PATH.md.
    ProposeAdvance {
        /// The project. Defaults to the one you are standing in.
        project: Option<String>,
    },
}

/// `ferry path ...`.
///
/// # Errors
/// No such project, no PATH.md in its repo, a PATH.md that does not parse, or no signing
/// key on this machine for a tap.
pub fn command(command: PathCommand) -> Result<()> {
    match command {
        PathCommand::Show { project } => {
            let route = route_of(project.as_deref())?;
            let plan = load(&route)?;
            print_show(&route, &plan);
        }
        PathCommand::Check { project } => {
            let route = route_of(project.as_deref())?;
            let plan = load(&route)?;
            let met = check(&route, &plan)?;
            print_check(&route, &plan, &met);
        }
        PathCommand::ProposeAdvance { project } => {
            let route = route_of(project.as_deref())?;
            let plan = load(&route)?;
            propose_advance(&route, &plan)?;
        }
    }
    Ok(())
}

fn load(route: &ProjectRoute) -> Result<PathPlan> {
    project_path::read(&route.workspace)?.with_context(|| {
        format!(
            "{} has no {} at its root",
            route.project_id,
            project_path::FILE
        )
    })
}

fn check(route: &ProjectRoute, plan: &PathPlan) -> Result<Vec<Met>> {
    let tasks = ferryman_channel::list_tasks(route)?;
    let accepted = |id: &str| {
        tasks
            .iter()
            .any(|t| t.order.id == id && matches!(t.state(), TaskState::Accepted | TaskState::Done))
    };
    Ok(project_path::check(plan, &route.workspace, &accepted))
}

fn print_show(route: &ProjectRoute, plan: &PathPlan) {
    println!("{}: stage {}", route.project_id, plan.stage);
    println!("stages: {}", plan.stages.join(" > "));
    if let Some(date) = &plan.last_reviewed {
        println!("last reviewed: {date}");
    }
    if let Some(next) = project_path::next_stage(plan) {
        println!("next stage: {next}");
    }
    if !plan.next_steps.is_empty() {
        println!("next steps:");
        for (i, step) in plan.next_steps.iter().take(3).enumerate() {
            println!("  {}. {step}", i + 1);
        }
    }
    if !plan.blockers.is_empty() {
        println!("blockers: {}", plan.blockers.join("; "));
    }
}

fn print_check(route: &ProjectRoute, plan: &PathPlan, met: &[Met]) {
    println!("{}: exit criteria for {}", route.project_id, plan.stage);
    if met.is_empty() {
        println!("  (none written: nothing says this stage is done)");
    }
    for m in met {
        println!(
            "  [{}] {}",
            if m.met { "met" } else { "open" },
            m.criterion.text
        );
    }
    if project_path::ready(met) {
        println!("all hold: `ferry path propose-advance` asks the human to move on");
    }
}

fn propose_advance(route: &ProjectRoute, plan: &PathPlan) -> Result<()> {
    let met = check(route, plan)?;
    if !project_path::ready(&met) {
        print_check(route, plan, &met);
        println!("not ready to advance; no tap raised");
        return Ok(());
    }
    let Some(next) = project_path::next_stage(plan) else {
        println!("{} is the last stage; nothing to advance to", plan.stage);
        return Ok(());
    };
    let me = ferryman_ops::identity::machine_name()?;
    let identity = AgentIdentity::load_existing(&me, &route.attachment)?
        .with_context(|| format!("no key for '{me}' on this machine; cannot raise a tap"))?;
    let id = format!(
        "path-advance-{}-{}-{}",
        ferryman_channel::source::slug(&route.project_id),
        ferryman_channel::source::slug(&plan.stage),
        ferryman_channel::source::slug(next)
    );
    let text = format!(
        "{}: all {} exit criteria for {} hold. Move to {}?\nRecommendation: approve",
        route.project_id,
        met.len(),
        plan.stage,
        next
    );
    let options: Vec<String> = ADVANCE_OPTIONS.iter().map(|s| s.to_string()).collect();
    let raised = ferryman_channel::questions::ask(
        route,
        &identity,
        &id,
        crate::mcp_agent::ASK_KIND,
        &text,
        &options,
        None,
    )?;
    println!(
        "{}",
        if raised {
            format!(
                "asked the human to move {} from {} to {next}",
                route.project_id, plan.stage
            )
        } else {
            format!(
                "already asked about {} to {next}; not asking twice",
                plan.stage
            )
        }
    );
    Ok(())
}
