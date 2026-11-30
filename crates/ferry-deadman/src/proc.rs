//! Child processes that never open a window.
//!
//! A console program started on Windows by a process with no console of its own (a
//! scheduled task, a service, a hook runner) gets a new console window that pops up and
//! takes focus. Every child this crate starts is built with [`command`] instead of
//! `Command::new`: it adds `CREATE_NO_WINDOW` unless we were started from a terminal, where
//! children keep sharing it. Rust hands the standard handles over explicitly, so output is
//! unaffected. A no-op elsewhere. (Same rule and helper as `ferryman_channel::proc`; this
//! crate stands alone, so it carries its own copy.)

use std::ffi::OsStr;
use std::process::Command;

/// A `Command` for `program` that will not open a window.
#[must_use]
pub fn command<S: AsRef<OsStr>>(program: S) -> Command {
    #[allow(unused_mut)]
    let mut command = Command::new(program);
    #[cfg(windows)]
    {
        use std::io::IsTerminal as _;
        use std::os::windows::process::CommandExt as _;
        let in_terminal = std::io::stdin().is_terminal()
            || std::io::stdout().is_terminal()
            || std::io::stderr().is_terminal();
        if !in_terminal {
            command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        }
    }
    command
}
