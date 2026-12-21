//! Whether a running engine is getting anywhere, or only saying that it is still there.
//!
//! The stall guard used to count every byte as life. Claude's `stream-json` prints a
//! `tool_progress` event about every 30 seconds while a tool runs, so a command that hung
//! kept the clock moving and held its order until the overall limit, up to two hours
//! (measured 20 Dec 2026). Two clocks tell the cases apart:
//!
//! - **bytes**: anything at all was printed. Silent past `stall_secs`, the engine itself is
//!   frozen, and it is killed, as it always was.
//! - **progress**: something was printed that is not "still running". Quiet past
//!   `stall_secs`, it is warned about, because a long build or render looks the same. Quiet
//!   past `tool_stall_secs`, it is killed.

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use serde_json::Value;

/// Quiet for less than this is just working.
const SILENT_AFTER: Duration = Duration::from_secs(60);

/// What the guard should do about a run right now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Life {
    Fine,
    /// Only "still running" for `stall_secs`: say so, leave it alone.
    Slow,
    /// Only "still running" for `tool_stall_secs`: kill it.
    Stuck,
    /// Nothing printed at all for `stall_secs`: kill it.
    Frozen,
}

struct Tool {
    id: String,
    name: String,
    since: Instant,
}

struct State {
    last_byte: Instant,
    last_progress: Instant,
    /// Tools started and not finished, oldest first.
    tools: Vec<Tool>,
}

/// The clocks of one run, shared by the readers of its two pipes.
pub(crate) struct Pulse(Mutex<State>);

impl Pulse {
    pub(crate) fn new(now: Instant) -> Self {
        Self(Mutex::new(State {
            last_byte: now,
            last_progress: now,
            tools: Vec::new(),
        }))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Take in a chunk of one pipe. `pending` is that pipe's unfinished last line.
    pub(crate) fn feed(&self, pending: &mut Vec<u8>, chunk: &[u8], now: Instant) {
        let mut state = self.state();
        state.last_byte = now;
        pending.extend_from_slice(chunk);
        while let Some(end) = pending.iter().position(|byte| *byte == b'\n') {
            let line: Vec<u8> = pending.drain(..=end).collect();
            state.line(String::from_utf8_lossy(&line).trim(), now);
        }
        // Dots or a progress bar with no line end are progress. The start of an event is not
        // known to be anything until its line is complete.
        if !pending.is_empty() && !matches!(pending[0], b'{' | b'[') {
            state.last_progress = now;
            pending.clear();
        }
    }

    pub(crate) fn life(&self, now: Instant, stall: Duration, tool_stall: Duration) -> Life {
        if stall.is_zero() {
            return Life::Fine;
        }
        let state = self.state();
        let quiet = now.saturating_duration_since(state.last_progress);
        if now.saturating_duration_since(state.last_byte) >= stall {
            Life::Frozen
        } else if !tool_stall.is_zero() && quiet >= tool_stall.max(stall) {
            Life::Stuck
        } else if quiet >= stall {
            Life::Slow
        } else {
            Life::Fine
        }
    }

    /// What the run is doing, for its heartbeat: `working`, `tool-running Bash 340s` or
    /// `silent 75s`. The tool's name only, never its command: the heartbeat syncs to every
    /// machine, and a command line can hold a secret.
    pub(crate) fn activity(&self, now: Instant) -> String {
        let state = self.state();
        if let Some(tool) = state.tools.first() {
            let secs = now.saturating_duration_since(tool.since).as_secs();
            return format!("tool-running {} {secs}s", tool.name);
        }
        let quiet = now.saturating_duration_since(state.last_progress);
        if quiet >= SILENT_AFTER {
            format!("silent {}s", quiet.as_secs())
        } else {
            "working".to_string()
        }
    }
}

impl State {
    fn line(&mut self, line: &str, now: Instant) {
        if line.is_empty() {
            return;
        }
        // `[claude] <type> ...` is the one-line form the PowerShell wrappers print.
        let alive_only = if let Some(rest) = line.strip_prefix("[claude] ") {
            self.wrapped(rest, now)
        } else if line.starts_with('{') {
            serde_json::from_str::<Value>(line).is_ok_and(|event| self.event(&event, now))
        } else {
            false
        };
        if !alive_only {
            self.last_progress = now;
        }
    }

    /// One `stream-json` event. True when all it says is that a tool is still running.
    fn event(&mut self, event: &Value, now: Instant) -> bool {
        let text = |value: &Value, key: &str| {
            value
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        let blocks = || {
            event
                .pointer("/message/content")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
        };
        match event.get("type").and_then(Value::as_str) {
            Some("tool_progress") => {
                if self.tools.is_empty() {
                    let ran = event
                        .get("elapsed_time_seconds")
                        .and_then(Value::as_u64)
                        .unwrap_or(0);
                    let since = now.checked_sub(Duration::from_secs(ran)).unwrap_or(now);
                    self.start(
                        text(event, "parent_tool_use_id"),
                        &text(event, "tool_name"),
                        since,
                    );
                }
                return true;
            }
            Some("assistant") => {
                for block in blocks() {
                    if text(block, "type") == "tool_use" {
                        self.start(text(block, "id"), &text(block, "name"), now);
                    }
                }
            }
            Some("user") => {
                for block in blocks() {
                    let id = text(block, "tool_use_id");
                    self.tools.retain(|tool| tool.id != id);
                }
            }
            Some("result") => self.tools.clear(),
            _ => {}
        }
        false
    }

    /// The wrapper's short line: `assistant text,tool Bash`, `user`, `tool_progress`. It has
    /// no ids, so a result ends the oldest tool.
    fn wrapped(&mut self, rest: &str, now: Instant) -> bool {
        let (kind, detail) = rest.split_once(' ').unwrap_or((rest, ""));
        match kind {
            "tool_progress" => return true,
            "assistant" => {
                for name in detail.split(',').filter_map(|p| p.strip_prefix("tool ")) {
                    self.start(String::new(), name, now);
                }
            }
            "user" if !self.tools.is_empty() => {
                self.tools.remove(0);
            }
            _ => {}
        }
        false
    }

    fn start(&mut self, id: String, name: &str, since: Instant) {
        let name: String = name
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-'))
            .take(60)
            .collect();
        let name = if name.is_empty() { "tool".into() } else { name };
        self.tools.push(Tool { id, name, since });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STALL: Duration = Duration::from_secs(600);
    const TOOL: Duration = Duration::from_secs(3600);
    // As Claude Code 2.1.353 printed them, 20 Dec 2026.
    const USE: &str = r#"{"type":"assistant","message":{"content":[{"type":"tool_use","id":"toolu_1","name":"Bash","input":{"command":"sleep 40"}}]}}"#;
    const BEAT: &str = r#"{"type":"tool_progress","tool_use_id":"toolu_1-heartbeat-0","tool_name":"Bash","parent_tool_use_id":"toolu_1","elapsed_time_seconds":30,"heartbeat":true}"#;
    const DONE: &str = r#"{"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_1","content":"ok"}]}}"#;

    /// Start a tool, then hear only "still running" every 30 s for `secs`.
    fn hung(start: &str, beat: &str, secs: u64) -> (Pulse, Vec<u8>, Instant) {
        let t0 = Instant::now();
        let (pulse, mut pending) = (Pulse::new(t0), Vec::new());
        pulse.feed(&mut pending, format!("{start}\n").as_bytes(), t0);
        for at in (30..=secs).step_by(30) {
            // Split mid-line, as a pipe may.
            let line = format!("{beat}\n");
            let (a, b) = line.as_bytes().split_at(9);
            let now = t0 + Duration::from_secs(at);
            pulse.feed(&mut pending, a, now);
            pulse.feed(&mut pending, b, now);
        }
        (pulse, pending, t0 + Duration::from_secs(secs))
    }

    #[test]
    fn a_tool_that_only_says_it_is_still_running_is_warned_about_then_stuck() {
        for (start, beat) in [
            (USE, BEAT),
            (
                "[claude] assistant text,tool Bash",
                "[claude] tool_progress",
            ),
        ] {
            let at = |secs| {
                let (pulse, _, now) = hung(start, beat, secs);
                (pulse.life(now, STALL, TOOL), pulse.activity(now))
            };
            assert_eq!(at(570), (Life::Fine, "tool-running Bash 570s".into()));
            assert_eq!(at(600).0, Life::Slow);
            assert_eq!(at(3570).0, Life::Slow);
            assert_eq!(at(3600), (Life::Stuck, "tool-running Bash 3600s".into()));
        }
    }

    #[test]
    fn real_output_resets_the_clock_and_silence_is_still_frozen() {
        let (pulse, mut pending, now) = hung(USE, BEAT, 1200);
        pulse.feed(&mut pending, format!("{DONE}\n").as_bytes(), now);
        assert_eq!(pulse.life(now, STALL, TOOL), Life::Fine);
        assert_eq!(pulse.activity(now), "working");
        let later = now + STALL;
        assert_eq!(pulse.activity(later), "silent 600s");
        assert_eq!(pulse.life(later, STALL, TOOL), Life::Frozen);
        // 0 turns the guard off, and 0 for the tool limit never kills a tool.
        assert_eq!(pulse.life(later, Duration::ZERO, TOOL), Life::Fine);
        let (pulse, _, now) = hung(USE, BEAT, 7200);
        assert_eq!(pulse.life(now, STALL, Duration::ZERO), Life::Slow);
    }

    #[test]
    fn plain_text_from_any_other_engine_is_progress() {
        let t0 = Instant::now();
        let (pulse, mut pending) = (Pulse::new(t0), Vec::new());
        for at in 1..=100 {
            let now = t0 + Duration::from_secs(at * 60);
            pulse.feed(&mut pending, if at % 2 == 0 { b"." } else { b"ok\n" }, now);
            assert_eq!(pulse.life(now, STALL, TOOL), Life::Fine);
        }
    }
}
