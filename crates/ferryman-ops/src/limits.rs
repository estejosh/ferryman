//! Shared limits, orchestrated: part of every budget kept for urgent work, and the rest
//! paced across its window, so routine work cannot drain an engine before the week is out.
//!
//! Josh, 12 Dec: "this is why we are supposed to have an orchestrator, it should be
//! orchestrating". Before this a worker spent every engine as fast as orders came, and
//! when a subscription ran dry mid-week his own requests waited behind it.
//!
//! # What counts as a budget
//!
//! Every window an engine has: its `daily_usd`, `weekly_usd` and `weekly_requests` (the
//! engine ledger counts them), and any subscription window read from a usage file
//! (`usage_file = "<path>"`, with `engine.<name>.allowance = "claude-weekly"`). The usage
//! file is JSON: `{"allowances": [{"id", "used_pct", "resets_at"}]}`; an id ending in
//! `-5h`, `-daily` or `-weekly` says how long its window is.
//!
//! # The rules (for work that is not High priority)
//!
//! * **Reserve.** Under `reserve` of a window left (`engine.<name>.reserve`, else the
//!   top-level `reserve`, default 0.2; 0 turns it off), the engine is kept for urgent work:
//!   routine work moves to an engine with headroom, or waits.
//! * **Pace.** Used share over `(1 - reserve) * elapsed share + 0.10`: the engine goes
//!   behind every engine that is not, as a low-credit one does.
//! * **Release.** In the last [`RELEASE_HOURS`] before a window resets neither applies, so
//!   nothing is left unused at the reset.
//!
//! High-priority work (a person's chat requests) ignores all of it.

use std::{collections::HashMap, path::PathBuf};

use anyhow::{Context, Result, bail};
use chrono::{DateTime, Duration, Utc};

use crate::engines::{EngineSpec, Ledger, iso_week, next_day, next_week};

/// The fleet default share of each budget kept for urgent work.
pub const DEFAULT_RESERVE: f64 = 0.2;
/// How far ahead of its pace line an engine may run before routine work goes elsewhere.
pub const PACE_SLACK: f64 = 0.10;
/// Hours before a window resets in which reserve and pacing are released.
pub const RELEASE_HOURS: i64 = 6;

/// The limits part of an `agent.toml`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Limits {
    /// `reserve`: `None` is [`DEFAULT_RESERVE`].
    pub reserve: Option<f64>,
    /// `usage_file`: subscription windows, as the allowance reader writes them.
    pub usage_file: Option<PathBuf>,
    /// `board_file`: the owner's ranking of projects (`{"projects": [{"project", "rank"}],
    /// "saved_at"}`, rank 1 first), which orders routine work between projects. See
    /// [`board_ranks`].
    pub board_file: Option<PathBuf>,
    /// `engine.<name>.reserve`.
    pub reserves: HashMap<String, f64>,
    /// `engine.<name>.allowance`: one id, or a JSON array of ids, in the usage file.
    pub allowances: HashMap<String, Vec<String>>,
}

fn share(text: &str, key: &str) -> Result<f64> {
    let value: f64 = text
        .trim()
        .parse()
        .with_context(|| format!("{key} must be a number between 0 and 1"))?;
    if !(0.0..1.0).contains(&value) {
        bail!("{key} must be at least 0 and under 1, not {value}");
    }
    Ok(value)
}

impl Limits {
    /// Read the limits from an `agent.toml`'s fields, for the engines it lists.
    pub fn parse(fields: &HashMap<String, String>, engines: &[EngineSpec]) -> Result<Self> {
        let get = |key: &str| fields.get(key).map(|v| v.trim()).filter(|v| !v.is_empty());
        let mut limits = Self {
            reserve: get("reserve").map(|v| share(v, "reserve")).transpose()?,
            usage_file: get("usage_file").map(PathBuf::from),
            board_file: get("board_file").map(PathBuf::from),
            ..Self::default()
        };
        for spec in engines {
            let key = format!("engine.{}.reserve", spec.name);
            if let Some(value) = get(&key) {
                limits
                    .reserves
                    .insert(spec.name.clone(), share(value, &key)?);
            }
            if let Some(value) = get(&format!("engine.{}.allowance", spec.name)) {
                let ids = if value.starts_with('[') {
                    serde_json::from_str(value).with_context(|| {
                        format!(
                            "engine.{}.allowance must be an id or a JSON array of ids",
                            spec.name
                        )
                    })?
                } else {
                    vec![value.to_string()]
                };
                limits.allowances.insert(spec.name.clone(), ids);
            }
        }
        Ok(limits)
    }

    fn reserve_for(&self, engine: &str) -> f64 {
        self.reserves
            .get(engine)
            .copied()
            .or(self.reserve)
            .unwrap_or(DEFAULT_RESERVE)
    }
}

/// One budget window of an engine, as it stands now.
#[derive(Debug, Clone, PartialEq)]
pub struct Window {
    pub what: String,
    /// Share of the window's budget used, 0 to 1.
    pub used: f64,
    /// When it started, when known (pacing needs it).
    pub start: Option<DateTime<Utc>>,
    pub resets: DateTime<Utc>,
}

/// What the limits say about one engine for routine work.
#[derive(Debug, Clone, PartialEq)]
pub enum Hold {
    /// Under its reserve: urgent work only.
    Reserved(String),
    /// Ahead of its pace line: behind every engine that is not.
    Paced(String),
}

/// Subscription windows from the usage file: id -> (used share, resets at).
fn read_usage(limits: &Limits) -> HashMap<String, (f64, DateTime<Utc>)> {
    let Some(text) = limits
        .usage_file
        .as_ref()
        .and_then(|path| std::fs::read_to_string(path).ok())
    else {
        return HashMap::new();
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}'))
    else {
        return HashMap::new();
    };
    value["allowances"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let id = a["id"].as_str()?.to_string();
            let used = a["used_pct"].as_f64()? / 100.0;
            let resets = a["resets_at"].as_str()?.parse::<DateTime<Utc>>().ok()?;
            Some((id, (used.clamp(0.0, 1.0), resets)))
        })
        .collect()
}

fn window_length(id: &str) -> Option<Duration> {
    if id.ends_with("-5h") {
        Some(Duration::hours(5))
    } else if id.ends_with("-daily") {
        Some(Duration::days(1))
    } else if id.ends_with("-weekly") {
        Some(Duration::days(7))
    } else {
        None
    }
}

/// Every budget window `spec` has at `now`.
fn windows(
    spec: &EngineSpec,
    limits: &Limits,
    ledger: &Ledger,
    usage: &HashMap<String, (f64, DateTime<Utc>)>,
    now: DateTime<Utc>,
) -> Vec<Window> {
    let state = ledger.state(&spec.name);
    let day_start = next_day(now) - Duration::days(1);
    let week_start = next_week(now) - Duration::days(7);
    let mut out = Vec::new();
    if let Some(cap) = spec.daily_usd.filter(|cap| *cap > 0.0) {
        out.push(Window {
            what: format!("${cap:.2} a day"),
            used: state.spent_today(now) / cap,
            start: Some(day_start),
            resets: next_day(now),
        });
    }
    if let Some(cap) = spec.weekly_usd.filter(|cap| *cap > 0.0) {
        out.push(Window {
            what: format!("${cap:.2} a week"),
            used: state.spent_week(now) / cap,
            start: Some(week_start),
            resets: next_week(now),
        });
    }
    if let Some(cap) = spec.weekly_requests.filter(|cap| *cap > 0) {
        let requests = if state.week == iso_week(now) {
            state.requests
        } else {
            0
        };
        out.push(Window {
            what: format!("{cap} requests a week"),
            used: requests as f64 / cap as f64,
            start: Some(week_start),
            resets: next_week(now),
        });
    }
    for id in limits.allowances.get(&spec.name).into_iter().flatten() {
        if let Some((used, resets)) = usage.get(id).filter(|(_, resets)| *resets > now) {
            out.push(Window {
                what: id.clone(),
                used: *used,
                start: window_length(id).map(|length| *resets - length),
                resets: *resets,
            });
        }
    }
    out
}

/// The pace line of a window at `now`: the share it may have used by now.
#[must_use]
pub fn pace_line(window: &Window, reserve: f64, now: DateTime<Utc>) -> Option<f64> {
    let start = window.start?;
    let length = (window.resets - start).num_seconds().max(1) as f64;
    let elapsed = ((now - start).num_seconds() as f64 / length).clamp(0.0, 1.0);
    Some((1.0 - reserve) * elapsed + PACE_SLACK)
}

/// What the limits say about `spec` for routine work at `now`, or `None` when it is free
/// to use. The reserve wins over the pace.
#[must_use]
pub fn hold_in(
    spec: &EngineSpec,
    limits: &Limits,
    ledger: &Ledger,
    usage: &HashMap<String, (f64, DateTime<Utc>)>,
    now: DateTime<Utc>,
) -> Option<Hold> {
    let reserve = limits.reserve_for(&spec.name);
    let mut paced = None;
    for window in windows(spec, limits, ledger, usage, now) {
        if window.resets - now <= Duration::hours(RELEASE_HOURS) {
            continue;
        }
        if reserve > 0.0 && 1.0 - window.used < reserve {
            return Some(Hold::Reserved(format!(
                "{}: {:.0}% used, the last {:.0}% is kept for urgent work",
                window.what,
                window.used * 100.0,
                reserve * 100.0
            )));
        }
        if let Some(line) = pace_line(&window, reserve, now)
            && window.used > line
            && paced.is_none()
        {
            paced = Some(Hold::Paced(format!(
                "{}: {:.0}% used, ahead of its pace line of {:.0}%",
                window.what,
                window.used * 100.0,
                line.min(1.0) * 100.0
            )));
        }
    }
    paced
}

/// Engine names, each with why.
pub type Named = Vec<(String, String)>;

/// Engines routine work must skip (kept for urgent work) and engines it should use last
/// (ahead of pace), with why. Both empty for urgent work.
#[must_use]
pub fn held(
    specs: &[EngineSpec],
    limits: &Limits,
    ledger: &Ledger,
    now: DateTime<Utc>,
    urgent: bool,
) -> (Named, Named) {
    let (mut reserved, mut paced) = (Vec::new(), Vec::new());
    if urgent {
        return (reserved, paced);
    }
    let usage = read_usage(limits);
    for spec in specs {
        match hold_in(spec, limits, ledger, &usage, now) {
            Some(Hold::Reserved(why)) => reserved.push((spec.name.clone(), why)),
            Some(Hold::Paced(why)) => paced.push((spec.name.clone(), why)),
            None => {}
        }
    }
    (reserved, paced)
}

/// One plain line per budget window of each engine: used, pace line, kept for urgent.
#[must_use]
pub fn describe(
    specs: &[EngineSpec],
    limits: &Limits,
    ledger: &Ledger,
    now: DateTime<Utc>,
) -> Vec<String> {
    let usage = read_usage(limits);
    let mut lines = Vec::new();
    for spec in specs {
        let reserve = limits.reserve_for(&spec.name);
        for window in windows(spec, limits, ledger, &usage, now) {
            let pace = pace_line(&window, reserve, now)
                .map(|line| format!("pace line {:.0}%", line.min(1.0) * 100.0))
                .unwrap_or_else(|| "no pace line (window start unknown)".to_string());
            let released = window.resets - now <= Duration::hours(RELEASE_HOURS);
            let state = match hold_in(spec, limits, ledger, &usage, now) {
                _ if released => "released: resets within 6 hours, everything may be used",
                Some(Hold::Reserved(_)) => "urgent work only now",
                Some(Hold::Paced(_)) => "ahead of pace: routine work goes elsewhere first",
                None => "ok",
            };
            lines.push(format!(
                "{:<14} {:<22} used {:>3.0}%, {pace}, {:.0}% kept for urgent, resets {} - {state}",
                spec.name,
                window.what,
                window.used * 100.0,
                reserve * 100.0,
                window.resets.format("%a %H:%M UTC"),
            ));
        }
    }
    lines
}

/// A board saved longer ago than this is not followed: the order is the old one again.
pub const BOARD_STALE_DAYS: i64 = 30;

/// Each project's rank on the owner's board (1 matters most), from `board_file`.
///
/// Josh, 14 Dec (q330): the order he drags his board into steers which routine work gets
/// engines and limits first. Empty, so the order is what it was without a board, when no
/// file is set, it cannot be read, or it was saved more than [`BOARD_STALE_DAYS`] ago; the
/// reason is logged, and work never waits for a board.
#[must_use]
pub fn board_ranks(limits: &Limits, now: DateTime<Utc>) -> HashMap<String, usize> {
    let Some(path) = &limits.board_file else {
        return HashMap::new();
    };
    let parsed = std::fs::read_to_string(path).ok().and_then(|text| {
        serde_json::from_str::<serde_json::Value>(text.trim_start_matches('\u{feff}')).ok()
    });
    let Some(value) = parsed else {
        tracing::debug!(
            "board order not read from {}: work keeps its usual order",
            path.display()
        );
        return HashMap::new();
    };
    let saved = value["saved_at"]
        .as_str()
        .and_then(|at| at.parse::<DateTime<Utc>>().ok());
    if saved.is_some_and(|at| now - at > Duration::days(BOARD_STALE_DAYS)) {
        tracing::info!(
            "board order in {} is over {BOARD_STALE_DAYS} days old: not followed",
            path.display()
        );
        return HashMap::new();
    }
    value["projects"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let rank = usize::try_from(p["rank"].as_u64()?).ok()?;
            Some((p["project"].as_str()?.to_string(), rank))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str) -> EngineSpec {
        let mut spec = EngineSpec::implicit(name, &[], None);
        spec.name = name.to_string();
        spec
    }

    fn usage(id: &str, used: f64, resets: DateTime<Utc>) -> HashMap<String, (f64, DateTime<Utc>)> {
        HashMap::from([(id.to_string(), (used, resets))])
    }

    fn weekly(name: &str) -> Limits {
        Limits {
            allowances: HashMap::from([(name.to_string(), vec!["claude-weekly".to_string()])]),
            ..Limits::default()
        }
    }

    #[test]
    fn a_window_under_its_reserve_is_kept_for_urgent_work() {
        let now: DateTime<Utc> = "2026-12-12T12:00:00Z".parse().unwrap();
        let resets = now + Duration::days(2);
        let held = hold_in(
            &spec("claude"),
            &weekly("claude"),
            &Ledger::default(),
            &usage("claude-weekly", 0.85, resets),
            now,
        );
        assert!(matches!(held, Some(Hold::Reserved(_))), "{held:?}");
        // Reserve 0 turns it off: 85% with five of seven days gone is only ahead of pace (81%).
        let mut off = weekly("claude");
        off.reserve = Some(0.0);
        let held = hold_in(
            &spec("claude"),
            &off,
            &Ledger::default(),
            &usage("claude-weekly", 0.85, resets),
            now,
        );
        assert!(matches!(held, Some(Hold::Paced(_))), "{held:?}");
    }

    #[test]
    fn routine_work_is_paced_across_the_week() {
        let now: DateTime<Utc> = "2026-12-12T12:00:00Z".parse().unwrap();
        // Two days into a seven-day window: pace line 0.8 * 2/7 + 0.1 = 0.33.
        let resets = now + Duration::days(5);
        let limits = weekly("claude");
        let ahead = hold_in(
            &spec("claude"),
            &limits,
            &Ledger::default(),
            &usage("claude-weekly", 0.5, resets),
            now,
        );
        assert!(matches!(ahead, Some(Hold::Paced(_))), "{ahead:?}");
        let behind = hold_in(
            &spec("claude"),
            &limits,
            &Ledger::default(),
            &usage("claude-weekly", 0.3, resets),
            now,
        );
        assert!(behind.is_none(), "{behind:?}");
    }

    #[test]
    fn the_last_hours_before_a_reset_release_everything() {
        let now: DateTime<Utc> = "2026-12-12T12:00:00Z".parse().unwrap();
        let resets = now + Duration::hours(5);
        let held = hold_in(
            &spec("claude"),
            &weekly("claude"),
            &Ledger::default(),
            &usage("claude-weekly", 0.95, resets),
            now,
        );
        assert!(held.is_none(), "{held:?}");
    }

    #[test]
    fn urgent_work_is_never_held() {
        let now = Utc::now();
        let mut ledger = Ledger::default();
        ledger
            .engines
            .insert("deepseek".into(), crate::engines::EngineState::default());
        let mut s = spec("deepseek");
        s.weekly_requests = Some(10);
        let state = ledger.engines.get_mut("deepseek").unwrap();
        state.week = iso_week(now);
        state.requests = 9;
        let limits = Limits::default();
        let (reserved, _) = held(std::slice::from_ref(&s), &limits, &ledger, now, false);
        // 90% of a weekly request cap used, unless the week resets within six hours.
        if next_week(now) - now > Duration::hours(RELEASE_HOURS) {
            assert_eq!(reserved.len(), 1, "{reserved:?}");
        }
        let (reserved, paced) = held(&[s], &limits, &ledger, now, true);
        assert!(reserved.is_empty() && paced.is_empty());
    }

    #[test]
    fn the_board_ranks_projects_unless_it_is_missing_or_stale() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("board.json");
        let limits = Limits {
            board_file: Some(file.clone()),
            ..Limits::default()
        };
        let now: DateTime<Utc> = "2026-12-14T19:00:00Z".parse().unwrap();
        assert!(
            board_ranks(&limits, now).is_empty(),
            "no file: the usual order"
        );
        std::fs::write(&file, r#"{"saved_at":"2026-12-14T12:00:00Z","projects":[{"project":"otica","rank":1},{"project":"hone","rank":2}]}"#).unwrap();
        let ranks = board_ranks(&limits, now);
        assert_eq!((ranks["otica"], ranks["hone"]), (1, 2));
        assert!(
            board_ranks(&limits, now + Duration::days(31)).is_empty(),
            "stale"
        );
        std::fs::write(&file, "not json").unwrap();
        assert!(board_ranks(&limits, now).is_empty(), "unreadable");
    }

    #[test]
    fn limits_are_read_from_agent_toml_fields() {
        let fields = HashMap::from([
            ("reserve".to_string(), "0.25".to_string()),
            (
                "usage_file".to_string(),
                "X:/logs/allowance.json".to_string(),
            ),
            (
                "engine.claude.allowance".to_string(),
                "[\"claude-weekly\",\"claude-5h\"]".to_string(),
            ),
            ("engine.claude.reserve".to_string(), "0".to_string()),
        ]);
        let limits = Limits::parse(&fields, &[spec("claude")]).unwrap();
        assert_eq!(limits.reserve_for("claude"), 0.0);
        assert_eq!(limits.reserve_for("other"), 0.25);
        assert_eq!(limits.allowances["claude"].len(), 2);
        let bad = HashMap::from([("reserve".to_string(), "1.5".to_string())]);
        assert!(Limits::parse(&bad, &[]).is_err());
    }
}
