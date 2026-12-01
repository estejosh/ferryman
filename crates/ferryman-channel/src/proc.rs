//! Child processes that never open a window.
//!
//! Josh's rule (30 Nov 2026): background tools must never open a visible window or take
//! focus. On Windows a console program started by a process with no console of its own
//! (a `pythonw` daemon, a service, a scheduled task, the tray) gets a brand new console
//! window, which pops up and steals focus from whatever Josh is typing in. The GPU arbiter
//! polling `ferry gpu status` did exactly that every 30 seconds.
//!
//! So every child Ferryman starts is built with [`command`], never `Command::new`. It adds
//! `CREATE_NO_WINDOW` unless Ferryman itself was started from a terminal: there, children
//! keep sharing the terminal, so prompts, colour and Ctrl+C work as before. Rust hands the
//! standard handles to the child explicitly, so captured and inherited output still arrive
//! either way. Code that builds a `tokio::process::Command` ORs [`no_window_flags`] into its
//! creation flags instead. On other platforms both are no-ops.

use std::ffi::OsStr;
use std::process::Command;

/// `CREATE_NO_WINDOW`: the child runs with a console that has no window.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// A `Command` for `program` that will not open a window. Use it wherever you would write
/// `Command::new`.
#[must_use]
pub fn command<S: AsRef<OsStr>>(program: S) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        let flags = no_window_flags();
        if flags != 0 {
            command.creation_flags(flags);
        }
    }
    command
}

/// The creation flags that keep a child's window hidden: `CREATE_NO_WINDOW` on Windows when
/// this process is not attached to a terminal, otherwise 0. OR it into any other creation
/// flags a spawn sets (a later `creation_flags` call replaces earlier ones).
#[must_use]
pub fn no_window_flags() -> u32 {
    if cfg!(windows) && !in_terminal() {
        CREATE_NO_WINDOW
    } else {
        0
    }
}

/// Whether any standard stream is a terminal: Ferryman was started by a person at a console.
fn in_terminal() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal()
        || std::io::stdout().is_terminal()
        || std::io::stderr().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_runs_and_output_is_captured() {
        let program = if cfg!(windows) { "cmd" } else { "sh" };
        let flag = if cfg!(windows) { "/C" } else { "-c" };
        let out = command(program)
            .args([flag, "echo hidden"])
            .output()
            .unwrap();
        assert!(out.status.success());
        assert!(String::from_utf8_lossy(&out.stdout).contains("hidden"));
    }

    #[test]
    fn flags_are_zero_off_windows_and_never_anything_but_no_window() {
        let flags = no_window_flags();
        if cfg!(windows) {
            assert!(flags == 0 || flags == CREATE_NO_WINDOW);
        } else {
            assert_eq!(flags, 0);
        }
    }
}
