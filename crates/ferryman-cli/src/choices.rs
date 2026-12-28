//! `ferry choices`: hand a person things to judge with buttons, and read what they pressed.
//! See [`ferryman_channel::choices`] and docs/CHOICES.md.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use ferryman_channel::choices::{self, Item, Set};
use serde_json::json;

#[derive(clap::Subcommand, Clone)]
pub(crate) enum ChoicesCommand {
    /// Put a set on the dashboard's Choices page. Sound, pictures and videos play there.
    ///
    ///   ferry choices add --project natv --id narrator-voices --title "Narrator voices" \
    ///       --question "Would you use this voice?" --button Keep --button Maybe --button No \
    ///       --reason "Too young" --reason Robotic X:\NATV\tts\auditions
    ///
    /// Each file (or each media file in a folder) is one item, titled from its name. For
    /// your own titles, details or several files per item, give `--set set.json` instead.
    /// The same id again adds to the set and keeps the answers already given.
    Add {
        /// Short id, letters, digits, . - _
        #[arg(long)]
        id: String,
        #[arg(long)]
        project: Option<String>,
        /// Who is asking, shown to the person. Defaults to this machine's agent.
        #[arg(long)]
        agent: Option<String>,
        /// A whole set as JSON; its files are looked for beside it.
        #[arg(long, conflicts_with_all = ["title", "question", "button", "reason", "pick_one", "paths"])]
        set: Option<PathBuf>,
        #[arg(long, required_unless_present = "set")]
        title: Option<String>,
        /// What the person decides for each item, in plain words.
        #[arg(long, default_value = "")]
        question: String,
        /// A button. Repeat it. Left out: Yes, Maybe, No.
        #[arg(long)]
        button: Vec<String>,
        /// An optional quick reason the person can tap. Repeat it.
        #[arg(long)]
        reason: Vec<String>,
        /// The person picks one item out of the set (or none), instead of judging each.
        #[arg(long)]
        pick_one: bool,
        #[arg(required_unless_present = "set")]
        paths: Vec<PathBuf>,
    },
    /// What was pressed, as JSON: `done`, `left`, and one answer per item.
    Answers {
        id: String,
        #[arg(long)]
        project: Option<String>,
    },
    /// The project's sets and how far along each is.
    List {
        #[arg(long)]
        project: Option<String>,
    },
}

pub(crate) fn command(command: ChoicesCommand) -> Result<()> {
    match command {
        ChoicesCommand::Add {
            id,
            project,
            agent,
            set,
            title,
            question,
            button,
            reason,
            pick_one,
            paths,
        } => {
            let route = crate::lanes::route_of(project.as_deref())?;
            let (mut set, from) = match set {
                Some(path) => {
                    let text =
                        std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
                    let set: Set = serde_json::from_slice(&text).context("not a set of choices")?;
                    let from = path.parent().map(Path::to_path_buf).unwrap_or_default();
                    (set, from)
                }
                None => {
                    let (items, from) = items_from(&paths)?;
                    let set = Set {
                        title: title.unwrap_or_default(),
                        question,
                        buttons: button,
                        reasons: reason,
                        pick_one,
                        items,
                        ..Set::default()
                    };
                    (set, from)
                }
            };
            let who = ferryman_ops::identity::resolve(agent, &route.attachment)?;
            set.asked_by = who;
            set.asked_at = Some(chrono::Utc::now());
            choices::put(&route, &id, &set, &from)?;
            println!(
                "{} item(s) are on the dashboard under Choices (#choices/{}/{id}). Read the answers with: ferry choices answers {id} --project {}",
                set.items.len(),
                route.project_id,
                route.project_id
            );
        }
        ChoicesCommand::Answers { id, project } => {
            let route = crate::lanes::route_of(project.as_deref())?;
            let (set, answers) = choices::read(&route, &id)
                .with_context(|| format!("no set '{id}' in {}", route.project_id))?;
            let mut rows: Vec<_> = set
                .items
                .iter()
                .map(|item| {
                    let pressed = answers.answers.get(&item.id).cloned().unwrap_or_default();
                    json!({ "id": item.id, "title": item.title, "files": item.files,
                            "answer": pressed.answer, "reasons": pressed.reasons, "note": pressed.note })
                })
                .collect();
            if let Some(none) = answers.answers.get(choices::NONE) {
                rows.push(json!({ "id": choices::NONE, "title": "None of these",
                                  "answer": none.answer, "note": none.note }));
            }
            let total = if set.pick_one { 1 } else { set.items.len() };
            println!(
                "{}",
                serde_json::to_string_pretty(&json!({
                    "title": set.title,
                    "done": set.done(&answers),
                    "left": total.saturating_sub(set.answered(&answers)),
                    "answers": rows,
                }))?
            );
        }
        ChoicesCommand::List { project } => {
            let route = crate::lanes::route_of(project.as_deref())?;
            for (id, set, answers) in choices::list(&route) {
                println!(
                    "{id}: {} ({} of {}{})",
                    set.title,
                    set.answered(&answers),
                    if set.pick_one { 1 } else { set.items.len() },
                    if set.done(&answers) { ", done" } else { "" }
                );
            }
        }
    }
    Ok(())
}

/// One item per media file, in name order with numbers counted (`v2` before `v10`), and the
/// one folder they are all in.
fn items_from(paths: &[PathBuf]) -> Result<(Vec<Item>, PathBuf)> {
    let mut files = Vec::new();
    for path in paths {
        if path.is_dir() {
            for entry in std::fs::read_dir(path)? {
                let path = entry?.path();
                let shown = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| choices::media_type(n).is_some());
                if path.is_file() && shown {
                    files.push(path);
                }
            }
        } else {
            files.push(path.clone());
        }
    }
    let Some(from) = files
        .first()
        .and_then(|f| f.parent())
        .map(Path::to_path_buf)
    else {
        bail!("no sound, picture or video files there");
    };
    if files.iter().any(|f| f.parent() != Some(from.as_path())) {
        bail!("the files must all be in one folder; use --set for anything else");
    }
    files.sort_by_cached_key(|f| natural(&f.to_string_lossy()));
    let items = files
        .iter()
        .map(|file| {
            let name = file
                .file_name()
                .and_then(|n| n.to_str())
                .context("a file name that is not plain text")?;
            let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
            Ok(Item {
                id: stem.to_string(),
                title: stem.replace(['-', '_'], " "),
                files: vec![name.to_string()],
                ..Item::default()
            })
        })
        .collect::<Result<_>>()?;
    Ok((items, from))
}

/// A sort key that pads every run of digits, so 2 comes before 10.
fn natural(name: &str) -> String {
    let (mut out, mut digits) = (String::new(), String::new());
    for c in name.to_lowercase().chars().chain(['\0']) {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        if !digits.is_empty() {
            out.push_str(&format!("{digits:0>12}"));
            digits.clear();
        }
        out.push(c);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folder_becomes_items_in_counting_order_and_skips_what_cannot_play() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["voice_10.wav", "voice_2.wav", "notes.txt"] {
            std::fs::write(dir.path().join(name), "x").unwrap();
        }
        let (items, from) = items_from(&[dir.path().to_path_buf()]).unwrap();
        assert_eq!(from, dir.path());
        let titles: Vec<_> = items.iter().map(|i| i.title.as_str()).collect();
        assert_eq!(titles, ["voice 2", "voice 10"]);
    }
}
