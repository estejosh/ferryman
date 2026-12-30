//! The things Ferryman *does*, separated from the program that types them.
//!
//! Enabling a project and running the worker and reviewer loops used to live inside the
//! `ferry` binary. That meant anything other than the CLI - a tray application, a
//! service wrapper, an embedding - could only reach them by spawning a process and
//! parsing output written for a person to read. This crate exists so there is exactly
//! one implementation and every caller uses it.
//!
//! # Callers decide what the user sees
//!
//! Nothing in here prints. Progress is reported through [`Progress`], which the CLI
//! implements by writing to stdout and a background service implements by logging or
//! ignoring. A library that prints has decided that its caller is a terminal, and that
//! decision is what made this code impossible to reuse in the first place.

#![forbid(unsafe_code)]

pub mod adversary;
pub mod agent;
pub mod askmachine;
pub mod attach;
pub mod buildgate;
pub mod confine;
pub mod console;
pub mod desk;
pub mod digest;
pub mod directives;
pub mod doctor;
pub mod enable;
pub mod engines;
pub mod eval;
pub mod find;
pub mod fleet;
pub mod fleethome;
pub mod governor;
pub mod gpu;
pub mod gpu_jobs;
pub mod grade;
pub mod health;
pub mod heavy;
pub mod identity;
pub mod improve;
pub mod layout;
pub mod limits;
pub mod machine;
pub mod migrate;
pub mod omniroute;
pub mod orders;
pub mod priority;
pub mod propagate;
mod pulse;
pub mod repos;
pub mod rescue;
pub mod rootconfig;
pub mod route;
pub mod runlog;
pub mod sched;
pub mod seat;
pub mod setup;
pub mod soak;
pub mod status;
pub mod suggest;
pub mod syncthing;
pub mod telemetry;
pub mod watchdog;
pub mod why_slow;

/// Where a long-running operation reports what it is doing.
///
/// Deliberately tiny. The temptation is a structured event enum with a variant per
/// occurrence, which then has to change every time a message does; a line of text and a
/// severity covers what a caller actually needs to decide whether to show it.
pub trait Progress {
    /// Something happened worth telling the operator about.
    fn info(&self, message: &str);
    /// Something failed but the loop is continuing.
    fn warn(&self, message: &str);
}

/// Reports nothing. For callers that only want the return value.
pub struct Silent;

impl Progress for Silent {
    fn info(&self, _message: &str) {}
    fn warn(&self, _message: &str) {}
}

/// Writes to stdout and stderr, the way a command-line program should.
pub struct Stdout;

impl Progress for Stdout {
    fn info(&self, message: &str) {
        println!("{message}");
    }
    fn warn(&self, message: &str) {
        eprintln!("{message}");
    }
}
