//! `ferry wish` and `ferry wishes`. Charon's wish route calls `ferry wish`.

use anyhow::{Result, bail};
use clap::Subcommand;
use ferryman_channel::{ProjectRoute, wish};
use std::path::PathBuf;

/// Run what a person said through wish capture. Returns what to say back in the thread.
///
/// Best effort by design: a failure here must never lose the message itself, so an error
/// is logged and the caller carries on.
pub(crate) fn capture(
    route: &ProjectRoute,
    signer_name: &str,
    who: &str,
    via: &str,
    text: &str,
    thread: &str,
    verified_operator: bool,
) -> Option<String> {
    let signer = crate::sign_as(route, signer_name).ok().flatten();
    let inbound = wish::Inbound {
        via,
        who,
        text,
        thread,
        verified_operator,
    };
    wish::reply_for(route, signer.as_ref(), &inbound)
}

#[derive(Subcommand, Clone)]
pub(crate) enum WishesCommand {
    /// Wishes nobody has decided yet.
    List {
        #[arg(long)]
        workspace: Option<PathBuf>,
    },
    /// Turn a wish into a real order you have already issued.
    Promote {
        id: String,
        #[arg(long)]
        order: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        from: Option<String>,
    },
    /// Decline a wish. The person who made it is told why.
    Decline {
        id: String,
        #[arg(long)]
        reason: String,
        #[arg(long)]
        workspace: Option<PathBuf>,
        #[arg(long)]
        from: Option<String>,
    },
}

fn route_of(workspace: Option<PathBuf>) -> Result<ProjectRoute> {
    let start = match workspace {
        Some(path) => path,
        None => std::env::current_dir()?,
    };
    ferryman_channel::route_for(&start)
}

/// `ferry wish "<text>" [--project <p>]`: the same capture, from the command line.
pub(crate) fn wish_command(
    text: &str,
    project: Option<&str>,
    workspace: Option<PathBuf>,
    from: Option<String>,
    via: &str,
) -> Result<()> {
    let route = route_of(workspace)?;
    let who = ferryman_ops::identity::resolve(from, &route.attachment)?;
    let cfg = wish::Config::load(&route);
    let line = format!("{} {} {text}", cfg.command, project.unwrap_or(""));
    match capture(&route, &who, &who, via, &line, via, false) {
        Some(reply) => println!("{reply}"),
        None => bail!("that was not filed"),
    }
    Ok(())
}

pub(crate) fn wishes_command(command: WishesCommand) -> Result<()> {
    match command {
        WishesCommand::List { workspace } => {
            let route = route_of(workspace)?;
            for w in wish::pending(&route) {
                println!(
                    "{}\t{}\t{}\t{}",
                    w.id,
                    w.who,
                    w.via,
                    w.quote.replace('\n', " ")
                );
            }
        }
        WishesCommand::Promote {
            id,
            order,
            workspace,
            from,
        } => {
            decide(workspace, from, &id, wish::Decision::Promoted(order))?;
        }
        WishesCommand::Decline {
            id,
            reason,
            workspace,
            from,
        } => {
            decide(workspace, from, &id, wish::Decision::Declined(reason))?;
        }
    }
    Ok(())
}

fn decide(
    workspace: Option<PathBuf>,
    from: Option<String>,
    id: &str,
    decision: wish::Decision,
) -> Result<()> {
    let route = route_of(workspace)?;
    let who = ferryman_ops::identity::resolve(from, &route.attachment)?;
    let Some(identity) = crate::sign_as(&route, &who)? else {
        bail!("{who} has no signing key here; a decision is signed");
    };
    wish::resolve(&route, id, &decision, &identity)?;
    println!("{id}: decided");
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    #[test]
    fn the_wish_commands_parse() {
        let wish = crate::Cli::try_parse_from(["ferry", "wish", "dark mode", "--project", "p"]);
        assert!(matches!(wish.unwrap().command, crate::Command::Wish { .. }));
        assert!(
            crate::Cli::try_parse_from(["ferry", "wish"]).is_err(),
            "needs words"
        );
        for args in [
            vec!["ferry", "wishes", "list"],
            vec!["ferry", "wishes", "promote", "wish-1", "--order", "o-1"],
            vec!["ferry", "wishes", "decline", "wish-1", "--reason", "no"],
        ] {
            assert!(crate::Cli::try_parse_from(args).is_ok());
        }
        assert!(
            crate::Cli::try_parse_from(["ferry", "wishes", "decline", "wish-1"]).is_err(),
            "a decline needs its reason"
        );
    }
}
