//! Choices: a set of things a person judges with buttons instead of typing.
//!
//! ```text
//! <channel>/files/choices/<id>/
//!   set.json        what is being judged and with which buttons (written by the asker)
//!   voice-001.mp3   the clips, pictures or videos, as plain files
//!   answers.json    what was pressed, saved press by press (written by the dashboard)
//! ```
//!
//! It lives under `files/`, which every machine's channel already carries and the channel's
//! git backstop leaves out. A choice is taste, never authority: answers are not signed and
//! nothing may treat one as an approval. An approval is a [`crate::questions`] question.

use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::{ProjectRoute, is_safe_component};

const MAX_ITEMS: usize = 2000;
const MAX_BUTTONS: usize = 12;
const MAX_LABEL: usize = 60;
const MAX_NOTE: usize = 2000;

/// The buttons a set has when it names none.
pub const DEFAULT_BUTTONS: [&str; 3] = ["Yes", "Maybe", "No"];
/// The answer recorded for the chosen item of a pick-one set.
pub const PICKED: &str = "Picked";
/// The item id that stands for "none of these" in a pick-one set.
pub const NONE: &str = "none";

/// One thing to judge.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Item {
    pub id: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// File names beside `set.json`: sound, pictures or video.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<String>,
    /// Words over each file, in the same order, when an item has more than one ("This
    /// voice", "Sounds close to: Elara").
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub captions: Vec<String>,
    /// Buttons for this item only, in place of the set's.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub buttons: Vec<String>,
}

/// `set.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Set {
    pub title: String,
    #[serde(default)]
    pub question: String,
    /// Exactly one of these answers an item. Empty means [`DEFAULT_BUTTONS`].
    #[serde(default)]
    pub buttons: Vec<String>,
    /// Optional quick reasons; any number may be on ("Too young", "Robotic").
    #[serde(default)]
    pub reasons: Vec<String>,
    /// The person picks one item out of the set instead of answering each.
    #[serde(default)]
    pub pick_one: bool,
    pub items: Vec<Item>,
    #[serde(default)]
    pub asked_by: String,
    #[serde(default)]
    pub asked_at: Option<DateTime<Utc>>,
}

/// What was pressed for one item.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Pressed {
    /// The button's words. Empty while there is only a note or a reason.
    #[serde(default)]
    pub answer: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub note: String,
    #[serde(default)]
    pub by: String,
    #[serde(default)]
    pub at: Option<DateTime<Utc>>,
}

/// `answers.json`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct Answers {
    #[serde(default)]
    pub answers: BTreeMap<String, Pressed>,
    /// When the person said they are finished, with or without every item answered.
    #[serde(default)]
    pub finished_at: Option<DateTime<Utc>>,
}

impl Set {
    /// The buttons `item` is answered with.
    #[must_use]
    pub fn buttons_of(&self, item: &Item) -> Vec<String> {
        if self.pick_one {
            vec![PICKED.to_string()]
        } else if !item.buttons.is_empty() {
            item.buttons.clone()
        } else if !self.buttons.is_empty() {
            self.buttons.clone()
        } else {
            DEFAULT_BUTTONS.map(String::from).to_vec()
        }
    }

    /// How many items have a button pressed.
    #[must_use]
    pub fn answered(&self, answers: &Answers) -> usize {
        let pressed = |id: &str| {
            answers
                .answers
                .get(id)
                .is_some_and(|p| !p.answer.is_empty())
        };
        self.items.iter().filter(|i| pressed(&i.id)).count()
            + usize::from(self.pick_one && pressed(NONE))
    }

    /// Whether nothing more is wanted from the person: they said so, every item is
    /// answered, or the one pick is made.
    #[must_use]
    pub fn done(&self, answers: &Answers) -> bool {
        let answered = self.answered(answers);
        answers.finished_at.is_some()
            || if self.pick_one {
                answered > 0
            } else {
                answered >= self.items.len()
            }
    }

    fn check(&self) -> Result<()> {
        if self.title.trim().is_empty() {
            bail!("a set of choices needs a title");
        }
        if self.items.is_empty() || self.items.len() > MAX_ITEMS {
            bail!("a set holds 1 to {MAX_ITEMS} items");
        }
        labels("button", &self.buttons)?;
        labels("reason", &self.reasons)?;
        let mut seen = HashSet::new();
        for item in &self.items {
            if !is_safe_component(&item.id) || item.id == NONE || !seen.insert(&item.id) {
                bail!(
                    "item id '{}' must be unique, not '{NONE}', and only letters, digits, . - _",
                    item.id
                );
            }
            if item.title.trim().is_empty() {
                bail!("item '{}' needs a title a person can read", item.id);
            }
            labels("button", &item.buttons)?;
            if item.captions.len() > item.files.len() {
                bail!("item '{}' has more captions than files", item.id);
            }
            for file in &item.files {
                if media_type(file).is_none() {
                    bail!(
                        "'{file}' cannot be shown: use letters, digits, . - _ in the name, and one of {}",
                        MEDIA.map(|(ext, _)| ext).join(", ")
                    );
                }
            }
        }
        Ok(())
    }
}

fn labels(what: &str, labels: &[String]) -> Result<()> {
    let mut seen = HashSet::new();
    if labels.len() > MAX_BUTTONS {
        bail!("at most {MAX_BUTTONS} {what}s");
    }
    for label in labels {
        if label.trim().is_empty() || label.chars().count() > MAX_LABEL || !seen.insert(label) {
            bail!("each {what} needs its own words, at most {MAX_LABEL} characters");
        }
    }
    Ok(())
}

const MEDIA: [(&str, &str); 14] = [
    ("mp3", "audio/mpeg"),
    ("m4a", "audio/mp4"),
    ("ogg", "audio/ogg"),
    ("opus", "audio/ogg"),
    ("wav", "audio/wav"),
    ("flac", "audio/flac"),
    ("png", "image/png"),
    ("jpg", "image/jpeg"),
    ("jpeg", "image/jpeg"),
    ("webp", "image/webp"),
    ("gif", "image/gif"),
    ("svg", "image/svg+xml"),
    ("mp4", "video/mp4"),
    ("webm", "video/webm"),
];

/// The content type of a file a set may show, or `None` when it may not.
#[must_use]
pub fn media_type(name: &str) -> Option<&'static str> {
    if !is_safe_component(name) || name.starts_with('.') {
        return None;
    }
    let ext = name.rsplit_once('.')?.1.to_ascii_lowercase();
    MEDIA.iter().find(|(e, _)| *e == ext).map(|(_, kind)| *kind)
}

fn dir(route: &ProjectRoute) -> PathBuf {
    route.communications.join("files").join("choices")
}

fn set_dir(route: &ProjectRoute, id: &str) -> Result<PathBuf> {
    if !is_safe_component(id) {
        bail!("a set id is only letters, digits, . - _");
    }
    Ok(dir(route).join(id))
}

/// Write a set into the project's channel, copying each file from `from`.
///
/// The same id again replaces the set and keeps the answers already given, so items can be
/// added to a set someone is half-way through. If any item is still unanswered, the set is
/// open again.
///
/// # Errors
/// When the set is not well formed or a file is missing.
pub fn put(route: &ProjectRoute, id: &str, set: &Set, from: &Path) -> Result<()> {
    set.check()?;
    let to = set_dir(route, id)?;
    for name in set.items.iter().flat_map(|i| &i.files) {
        let path = from.join(name);
        let size = fs::metadata(&path)
            .with_context(|| format!("no file {}", path.display()))?
            .len();
        // The iroh lane carries no file above this; a bigger one would never arrive.
        if size > 64 * 1024 * 1024 {
            bail!("{name} is over 64 MB; send a shorter or compressed copy");
        }
    }
    fs::create_dir_all(&to)?;
    for name in set.items.iter().flat_map(|i| &i.files) {
        let (source, target) = (from.join(name), to.join(name));
        if source != target {
            fs::copy(&source, &target).with_context(|| format!("copy {name}"))?;
        }
    }
    // Last, so a set is never listed before its files are there.
    crate::atomic_json(&to.join("set.json"), set)?;
    let mut answers = read_answers(route, id);
    if answers.finished_at.take().is_some() && !set.done(&answers) {
        crate::atomic_json(&to.join("answers.json"), &answers)?;
    }
    Ok(())
}

/// One set and what has been pressed in it.
#[must_use]
pub fn read(route: &ProjectRoute, id: &str) -> Option<(Set, Answers)> {
    let path = set_dir(route, id).ok()?.join("set.json");
    let set: Set = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    set.check().ok()?;
    Some((set, read_answers(route, id)))
}

fn read_answers(route: &ProjectRoute, id: &str) -> Answers {
    fs::read(dir(route).join(id).join("answers.json"))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

/// Every readable set in the project, oldest first.
#[must_use]
pub fn list(route: &ProjectRoute) -> Vec<(String, Set, Answers)> {
    let mut out: Vec<_> = fs::read_dir(dir(route))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let id = entry.file_name().into_string().ok()?;
            let (set, answers) = read(route, &id)?;
            Some((id, set, answers))
        })
        .collect();
    out.sort_by(|a, b| (a.1.asked_at, &a.0).cmp(&(b.1.asked_at, &b.0)));
    out
}

/// The path and content type of a file the set shows; `None` for anything it does not list.
#[must_use]
pub fn file(route: &ProjectRoute, id: &str, name: &str) -> Option<(PathBuf, &'static str)> {
    let (set, _) = read(route, id)?;
    set.items
        .iter()
        .any(|i| i.files.iter().any(|f| f == name))
        .then_some(())?;
    Some((set_dir(route, id).ok()?.join(name), media_type(name)?))
}

/// Record what was pressed for one item. An empty press (no button, reason or note) clears
/// it. In a pick-one set a pick takes the place of the last one.
///
/// # Errors
/// When there is no such set, item or button.
pub fn press(route: &ProjectRoute, id: &str, item: &str, mut pressed: Pressed) -> Result<Answers> {
    let _one = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (set, mut answers) = read(route, id).context("that set of choices is not here any more")?;
    let buttons = match set.items.iter().find(|i| i.id == item) {
        Some(found) => set.buttons_of(found),
        None if set.pick_one && item == NONE => vec![PICKED.to_string()],
        None => bail!("that item is not in this set"),
    };
    if !pressed.answer.is_empty() && !buttons.contains(&pressed.answer) {
        bail!("answer one of: {}", buttons.join(", "));
    }
    if pressed.reasons.iter().any(|r| !set.reasons.contains(r)) {
        bail!("that reason is not one of this set's");
    }
    pressed.note = pressed.note.trim().chars().take(MAX_NOTE).collect();
    if set.pick_one && !pressed.answer.is_empty() {
        for other in answers.answers.values_mut() {
            other.answer.clear();
        }
        answers.answers.retain(|_, p| !is_empty(p));
    }
    if is_empty(&pressed) {
        answers.answers.remove(item);
    } else {
        answers.answers.insert(item.to_string(), pressed);
    }
    save(route, id, &set, &answers)?;
    Ok(answers)
}

/// The person is finished with the set (or, with `false`, wants it back open).
///
/// # Errors
/// When there is no such set.
pub fn finish(route: &ProjectRoute, id: &str, finished: bool) -> Result<Answers> {
    let _one = LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (set, mut answers) = read(route, id).context("that set of choices is not here any more")?;
    answers.finished_at = finished.then(Utc::now);
    save(route, id, &set, &answers)?;
    Ok(answers)
}

// ponytail: one dashboard process writes answers.json, so an in-process lock is enough.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn is_empty(p: &Pressed) -> bool {
    p.answer.is_empty() && p.reasons.is_empty() && p.note.is_empty()
}

fn save(route: &ProjectRoute, id: &str, set: &Set, answers: &Answers) -> Result<()> {
    crate::atomic_json(&set_dir(route, id)?.join("answers.json"), answers)?;
    if set.done(answers) {
        crate::wake::signal("choices", &route.project_id, id);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(dir: &Path) -> ProjectRoute {
        crate::questions::route_at(dir, "demo", Vec::new())
    }

    fn voices(dir: &Path, n: usize) -> Set {
        let items = (1..=n)
            .map(|i| {
                let name = format!("v{i}.mp3");
                fs::write(dir.join(&name), [i as u8]).unwrap();
                Item {
                    id: format!("v{i}"),
                    title: format!("Voice {i}"),
                    files: vec![name],
                    ..Item::default()
                }
            })
            .collect();
        Set {
            title: "Voices".into(),
            reasons: vec!["Robotic".into()],
            items,
            ..Set::default()
        }
    }

    fn say(answer: &str) -> Pressed {
        Pressed {
            answer: answer.into(),
            ..Pressed::default()
        }
    }

    #[test]
    fn presses_are_kept_checked_and_can_be_changed_or_cleared() {
        let (channel, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let r = route(channel.path());
        let set = voices(src.path(), 2);
        put(&r, "s", &set, src.path()).unwrap();
        assert!(press(&r, "s", "v1", say("Perhaps")).is_err());
        assert!(press(&r, "s", "v9", say("Yes")).is_err());
        press(&r, "s", "v1", say("Yes")).unwrap();
        press(&r, "s", "v1", say("No")).unwrap();
        let (set, answers) = read(&r, "s").unwrap();
        assert_eq!(answers.answers["v1"].answer, "No");
        assert!(!set.done(&answers));
        // A note alone is kept but does not answer the item.
        let note = Pressed {
            note: " too young ".into(),
            reasons: vec!["Robotic".into()],
            ..Pressed::default()
        };
        let answers = press(&r, "s", "v2", note).unwrap();
        assert_eq!(answers.answers["v2"].note, "too young");
        assert_eq!(set.answered(&answers), 1);
        assert!(set.done(&press(&r, "s", "v2", say("Maybe")).unwrap()));
        assert!(!set.done(&press(&r, "s", "v2", Pressed::default()).unwrap()));
    }

    #[test]
    fn picking_one_replaces_the_last_pick_and_none_is_an_answer() {
        let (channel, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let r = route(channel.path());
        let set = Set {
            pick_one: true,
            ..voices(src.path(), 3)
        };
        put(&r, "s", &set, src.path()).unwrap();
        press(&r, "s", "v1", say(PICKED)).unwrap();
        let answers = press(&r, "s", "v3", say(PICKED)).unwrap();
        assert_eq!(answers.answers.keys().collect::<Vec<_>>(), ["v3"]);
        let answers = press(&r, "s", NONE, say(PICKED)).unwrap();
        assert_eq!(answers.answers.keys().collect::<Vec<_>>(), [NONE]);
        assert!(set.done(&answers));
    }

    #[test]
    fn adding_items_keeps_the_answers_and_reopens_the_set() {
        let (channel, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let r = route(channel.path());
        put(&r, "s", &voices(src.path(), 1), src.path()).unwrap();
        press(&r, "s", "v1", say("Yes")).unwrap();
        finish(&r, "s", true).unwrap();
        put(&r, "s", &voices(src.path(), 2), src.path()).unwrap();
        let (set, answers) = read(&r, "s").unwrap();
        assert_eq!(answers.answers["v1"].answer, "Yes");
        assert!(!set.done(&answers));
    }

    #[test]
    fn only_listed_media_is_served_and_nothing_climbs_out() {
        let (channel, src) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let r = route(channel.path());
        put(&r, "s", &voices(src.path(), 1), src.path()).unwrap();
        assert_eq!(file(&r, "s", "v1.mp3").unwrap().1, "audio/mpeg");
        for name in ["set.json", "answers.json", "../s/v1.mp3", "v2.mp3"] {
            assert!(file(&r, "s", name).is_none(), "{name}");
        }
        assert!(read(&r, "../choices/s").is_none());
        let mut bad = voices(src.path(), 1);
        bad.items[0].files = vec!["../../key.mp3".into()];
        assert!(put(&r, "t", &bad, src.path()).is_err());
        bad.items[0].files = vec!["page.html".into()];
        assert!(put(&r, "t", &bad, src.path()).is_err());
    }
}
