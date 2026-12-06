//! PATH.md: a project's stage, the exit criteria for each stage, and its next steps.
//!
//! The spec is `docs/PATH.md`. The file sits in the project's repo root and is read as
//! data: it is parsed here, and the only thing it can make happen is a command named in a
//! `command:` criterion, run in the repo by whoever runs `ferry path check`.

use std::path::Path;
use std::process::Stdio;

use anyhow::{Context, Result, bail};

/// The file name at the root of a project's repo.
pub const FILE: &str = "PATH.md";

/// The stages a PATH.md uses when its `## Stages` section is missing.
pub const DEFAULT_STAGES: [&str; 5] = ["idea", "prototype", "beta", "release", "maintain"];

/// How one exit criterion is decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Check {
    /// `command: <shell command>`: met when it exits 0 in the repo.
    Command(String),
    /// `file: <path>`: met when the path exists in the repo.
    File(String),
    /// `order: <id>`: met when that order is accepted or done.
    Order(String),
    /// Anything else (for example `owner says: ...`): met only when ticked `[x]`.
    Manual,
}

/// One checkbox line under a stage in `## Exit criteria`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Criterion {
    pub text: String,
    pub ticked: bool,
    pub check: Check,
}

/// A parsed PATH.md.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PathPlan {
    pub stages: Vec<String>,
    /// The current stage, spelled as it is in `stages`.
    pub stage: String,
    pub last_reviewed: Option<String>,
    /// Stage name and its criteria, in file order.
    pub exit: Vec<(String, Vec<Criterion>)>,
    pub next_steps: Vec<String>,
    pub blockers: Vec<String>,
}

/// One criterion and whether it holds right now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Met {
    pub criterion: Criterion,
    pub met: bool,
}

/// Parse PATH.md text. Strict about structure so a typo shows up as an error, not as a
/// silently missing criterion.
///
/// # Errors
/// No `Stage:` line, a stage that is not in the stage list, an exit-criteria group for an
/// unknown stage, a checkbox outside a `###` group, or an empty `command:`/`file:`/`order:`.
pub fn parse(text: &str) -> Result<PathPlan> {
    let mut plan = PathPlan::default();
    let mut section = String::new();
    let mut group: Option<usize> = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.starts_with("# ") {
            continue;
        }
        if let Some(heading) = line.strip_prefix("## ") {
            section = heading.trim().to_ascii_lowercase();
            group = None;
            continue;
        }
        if let Some(heading) = line.strip_prefix("### ") {
            if section != "exit criteria" {
                bail!(
                    "'### {}' is only valid under '## Exit criteria'",
                    heading.trim()
                );
            }
            plan.exit.push((heading.trim().to_string(), Vec::new()));
            group = Some(plan.exit.len() - 1);
            continue;
        }
        if line.is_empty() {
            continue;
        }
        if section.is_empty() {
            if let Some(value) = field(line, "stage") {
                plan.stage = value.to_string();
            } else if let Some(value) = field(line, "last reviewed") {
                plan.last_reviewed = Some(value.to_string());
            }
            continue;
        }
        match section.as_str() {
            "stages" => {
                if let Some(item) = item(line) {
                    plan.stages.push(item);
                }
            }
            "exit criteria" => {
                if let Some((ticked, text)) = checkbox(line) {
                    let Some(index) = group else {
                        bail!("exit criterion '{text}' is not under a '### <stage>' heading");
                    };
                    let criterion = Criterion {
                        check: parse_check(&text)?,
                        text,
                        ticked,
                    };
                    plan.exit[index].1.push(criterion);
                }
            }
            "next steps" => {
                if let Some(item) = item(line) {
                    plan.next_steps.push(item);
                }
            }
            "blockers" => {
                if let Some(item) = item(line) {
                    plan.blockers.push(item);
                }
            }
            _ => {}
        }
    }
    if plan.stages.is_empty() {
        plan.stages = DEFAULT_STAGES.iter().map(|s| s.to_string()).collect();
    }
    if plan.stage.is_empty() {
        bail!("PATH.md has no 'Stage:' line");
    }
    let Some(stage) = canonical(&plan.stages, &plan.stage) else {
        bail!(
            "stage '{}' is not one of: {}",
            plan.stage,
            plan.stages.join(", ")
        );
    };
    plan.stage = stage;
    for (name, _) in &mut plan.exit {
        let Some(canon) = canonical(&plan.stages, name) else {
            bail!("exit criteria under '### {name}', which is not a stage");
        };
        *name = canon;
    }
    Ok(plan)
}

/// Read `PATH.md` from a project's repo root. `Ok(None)` when the file is not there.
///
/// # Errors
/// The file exists but cannot be read or does not parse.
pub fn read(workspace: &Path) -> Result<Option<PathPlan>> {
    let path = workspace.join(FILE);
    if !path.is_file() {
        return Ok(None);
    }
    let text =
        std::fs::read_to_string(&path).with_context(|| format!("read {}", path.display()))?;
    parse(&text).map(Some)
}

/// The criteria for the plan's current stage.
#[must_use]
pub fn current_criteria(plan: &PathPlan) -> &[Criterion] {
    plan.exit
        .iter()
        .find(|(name, _)| *name == plan.stage)
        .map_or(&[], |(_, criteria)| criteria.as_slice())
}

/// The stage after the current one, if there is one.
#[must_use]
pub fn next_stage(plan: &PathPlan) -> Option<&str> {
    let index = plan.stages.iter().position(|s| *s == plan.stage)?;
    plan.stages.get(index + 1).map(String::as_str)
}

/// Decide each criterion of the current stage. `order_done` answers whether an order id is
/// accepted or done. Command criteria run in `workspace`.
#[must_use]
pub fn check(plan: &PathPlan, workspace: &Path, order_done: &dyn Fn(&str) -> bool) -> Vec<Met> {
    current_criteria(plan)
        .iter()
        .map(|criterion| Met {
            met: match &criterion.check {
                Check::Command(command) => passes(command, workspace),
                Check::File(path) => workspace.join(path).exists(),
                Check::Order(id) => order_done(id),
                Check::Manual => criterion.ticked,
            },
            criterion: criterion.clone(),
        })
        .collect()
}

/// True when every criterion of the current stage holds. A stage with no criteria never
/// holds: there is nothing that says it is done.
#[must_use]
pub fn ready(met: &[Met]) -> bool {
    !met.is_empty() && met.iter().all(|m| m.met)
}

fn field<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    let (name, value) = line.split_once(':')?;
    name.trim()
        .eq_ignore_ascii_case(key)
        .then(|| value.trim())
        .filter(|v| !v.is_empty())
}

fn item(line: &str) -> Option<String> {
    let body = line
        .strip_prefix("- ")
        .or_else(|| line.strip_prefix("* "))
        .or_else(|| {
            let digits = line.bytes().take_while(u8::is_ascii_digit).count();
            (digits > 0)
                .then(|| {
                    line[digits..]
                        .strip_prefix(". ")
                        .or_else(|| line[digits..].strip_prefix(") "))
                })
                .flatten()
        })?;
    let body = body.trim();
    (!body.is_empty()).then(|| body.to_string())
}

fn checkbox(line: &str) -> Option<(bool, String)> {
    let rest = line.strip_prefix("- ")?.trim_start();
    let ticked = if rest.starts_with("[ ]") {
        false
    } else if rest.starts_with("[x]") || rest.starts_with("[X]") {
        true
    } else {
        return None;
    };
    let text = rest[3..].trim();
    (!text.is_empty()).then(|| (ticked, text.to_string()))
}

fn parse_check(text: &str) -> Result<Check> {
    let Some((key, value)) = text.split_once(':') else {
        return Ok(Check::Manual);
    };
    let value = value.trim();
    let kind = key.trim().to_ascii_lowercase();
    let check = match kind.as_str() {
        "command" => Check::Command(value.to_string()),
        "file" => Check::File(value.to_string()),
        "order" => Check::Order(value.to_string()),
        _ => return Ok(Check::Manual),
    };
    if value.is_empty() {
        bail!("criterion '{text}' names no {kind}");
    }
    Ok(check)
}

fn canonical(stages: &[String], name: &str) -> Option<String> {
    stages
        .iter()
        .find(|s| s.eq_ignore_ascii_case(name.trim()))
        .cloned()
}

/// Run a `command:` criterion through the platform shell in the repo. Output is discarded;
/// only the exit status counts.
fn passes(command: &str, workspace: &Path) -> bool {
    let mut shell = if cfg!(windows) {
        let mut c = crate::proc::command("cmd");
        c.args(["/C", command]);
        c
    } else {
        let mut c = crate::proc::command("sh");
        c.args(["-c", command]);
        c
    };
    shell
        .current_dir(workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    shell.status().map(|s| s.success()).unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
# PATH: demo

Stage: prototype
Last reviewed: 2026-12-01

## Stages
- idea
- prototype
- beta
- release
- maintain

## Exit criteria
### idea
- [x] wrote the one-line pitch

### prototype
- [ ] command: exit 0
- [ ] file: README.md
- [ ] order: ord-42
- [x] owner says: the demo is good enough

### beta
- [ ] owner says: testers invited

## Next steps
1. wire the demo to the sample data
2. write the README
3. ask the master for feedback
4. not shown

## Blockers
- none yet
";

    #[test]
    fn parses_stage_criteria_next_steps_and_blockers() {
        let plan = parse(SAMPLE).unwrap();
        assert_eq!(plan.stages, DEFAULT_STAGES);
        assert_eq!(plan.stage, "prototype");
        assert_eq!(plan.last_reviewed.as_deref(), Some("2026-12-01"));
        let proto = current_criteria(&plan);
        assert_eq!(proto.len(), 4);
        assert_eq!(proto[0].check, Check::Command("exit 0".into()));
        assert_eq!(proto[1].check, Check::File("README.md".into()));
        assert_eq!(proto[2].check, Check::Order("ord-42".into()));
        assert_eq!(proto[3].check, Check::Manual);
        assert!(proto[3].ticked && !proto[0].ticked);
        assert_eq!(plan.next_steps.len(), 4);
        assert_eq!(plan.blockers, vec!["none yet"]);
        assert_eq!(next_stage(&plan), Some("beta"));
    }

    #[test]
    fn stage_names_are_matched_without_case_and_use_the_listed_spelling() {
        let plan = parse("Stage: PROTOTYPE\n## Stages\n- Idea\n- Prototype\n").unwrap();
        assert_eq!(plan.stage, "Prototype");
        assert_eq!(next_stage(&plan), None);
    }

    #[test]
    fn strict_errors_name_the_problem() {
        let unknown = parse("Stage: launch\n## Stages\n- idea\n- prototype\n").unwrap_err();
        assert!(format!("{unknown:#}").contains("'launch' is not one of"));
        let no_stage = parse("## Stages\n- idea\n").unwrap_err();
        assert!(format!("{no_stage:#}").contains("no 'Stage:' line"));
        let loose = parse("Stage: idea\n## Exit criteria\n- [ ] orphan\n").unwrap_err();
        assert!(format!("{loose:#}").contains("not under a '### <stage>'"));
        let bad_group = parse("Stage: idea\n## Exit criteria\n### launch\n").unwrap_err();
        assert!(format!("{bad_group:#}").contains("is not a stage"));
        let empty = parse("Stage: idea\n## Exit criteria\n### idea\n- [ ] file:\n").unwrap_err();
        assert!(format!("{empty:#}").contains("names no file"));
    }

    #[test]
    fn checks_decide_each_criterion_in_a_temp_repo() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("README.md"), "hi").unwrap();
        let text = "\
Stage: prototype
## Stages
- idea
- prototype
## Exit criteria
### prototype
- [ ] command: exit 0
- [ ] command: exit 1
- [ ] file: README.md
- [ ] file: missing.md
- [ ] order: ord-1
- [ ] order: ord-2
- [x] owner says: ok
- [ ] owner says: not yet
";
        let plan = parse(text).unwrap();
        let done = |id: &str| id == "ord-1";
        let met: Vec<bool> = check(&plan, dir.path(), &done)
            .iter()
            .map(|m| m.met)
            .collect();
        assert_eq!(met, [true, false, true, false, true, false, true, false]);
        assert!(!ready(&check(&plan, dir.path(), &done)));
    }

    #[test]
    fn ready_needs_every_criterion_and_at_least_one() {
        let dir = tempfile::tempdir().unwrap();
        let plan = parse("Stage: idea\n## Stages\n- idea\n- beta\n## Exit criteria\n### idea\n- [x] yes\n- [x] also\n").unwrap();
        assert!(ready(&check(&plan, dir.path(), &|_| false)));
        let empty = parse("Stage: idea\n## Stages\n- idea\n- beta\n").unwrap();
        assert!(!ready(&check(&empty, dir.path(), &|_| false)));
    }

    #[test]
    fn read_is_none_without_a_file_and_parses_one_when_present() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(read(dir.path()).unwrap(), None);
        std::fs::write(dir.path().join(FILE), SAMPLE).unwrap();
        assert_eq!(read(dir.path()).unwrap().unwrap().stage, "prototype");
    }

    #[test]
    fn the_example_and_the_template_parse() {
        let example = parse(include_str!("../../../examples/path-project/PATH.md")).unwrap();
        assert_eq!(example.stage, "prototype");
        assert_eq!(example.next_steps.len(), 3);
        let template = parse(include_str!("../../../docs/templates/PATH.md")).unwrap();
        assert_eq!(template.stage, "idea");
        assert_eq!(template.exit.len(), 5);
    }
}
