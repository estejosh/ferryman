//! `ferry machine why-slow`: name what is making this machine slow.
//!
//! Reads CPU, memory and the process table once, then says which causes stand out: a busy
//! CPU and the programs using it, memory close to full and the programs holding it, and
//! programs running many copies at once (the long-running ones counted separately). It
//! changes nothing and kills nothing; it only names the causes.

use std::collections::BTreeMap;
use std::time::Duration;

/// CPU across all cores at or above this percentage counts as busy.
pub const BUSY_CPU: f32 = 80.0;
/// Memory in use at or above this percentage of the total counts as tight.
pub const TIGHT_MEMORY_PERCENT: u64 = 85;
/// A program with this many copies running at once is a duplicate worth naming.
pub const DUPLICATE_COPIES: usize = 3;
/// A process that has run this long, in seconds, is long-running.
const LONG_RUN_SECS: u64 = 3600;
const MB: u64 = 1024 * 1024;

/// One process, reduced to what the diagnosis needs.
#[derive(Debug, Clone, PartialEq)]
pub struct Proc {
    pub name: String,
    pub cpu: f32,
    pub mem_mb: u64,
    pub run_secs: u64,
}

/// A reading of the machine at one moment.
#[derive(Debug, Clone, Default)]
pub struct Snapshot {
    pub cpu_percent: f32,
    pub total_mb: u64,
    pub used_mb: u64,
    pub procs: Vec<Proc>,
}

/// The causes that stand out, most important first. Empty when nothing does.
#[must_use]
pub fn causes(snap: &Snapshot) -> Vec<String> {
    let mut out = Vec::new();
    if snap.cpu_percent >= BUSY_CPU {
        let mut busiest: Vec<&Proc> = snap.procs.iter().collect();
        busiest.sort_by(|a, b| b.cpu.total_cmp(&a.cpu));
        out.push(format!(
            "CPU is {:.0}% busy; the most CPU is in {}",
            snap.cpu_percent,
            describe_top(&busiest, |p| format!("{} {:.0}%", p.name, p.cpu))
        ));
    }
    if snap.total_mb > 0 && snap.used_mb * 100 >= snap.total_mb * TIGHT_MEMORY_PERCENT {
        let mut biggest: Vec<&Proc> = snap.procs.iter().collect();
        biggest.sort_by_key(|p| std::cmp::Reverse(p.mem_mb));
        out.push(format!(
            "memory is {} of {} MB in use; the most is in {}",
            snap.used_mb,
            snap.total_mb,
            describe_top(&biggest, |p| format!("{} {} MB", p.name, p.mem_mb))
        ));
    }
    // Duplicates: the same program many times over. Counted by name, with the copies that
    // have been running for an hour or more named separately, since those are the leaks.
    let mut by_name: BTreeMap<&str, Vec<&Proc>> = BTreeMap::new();
    for proc in &snap.procs {
        by_name.entry(proc.name.as_str()).or_default().push(proc);
    }
    let mut duplicates: Vec<(&str, Vec<&Proc>)> = by_name
        .into_iter()
        .filter(|(_, procs)| procs.len() >= DUPLICATE_COPIES)
        .collect();
    duplicates.sort_by_key(|(_, procs)| std::cmp::Reverse(procs.len()));
    for (name, procs) in duplicates {
        let long = procs.iter().filter(|p| p.run_secs >= LONG_RUN_SECS).count();
        let mem: u64 = procs.iter().map(|p| p.mem_mb).sum();
        out.push(format!(
            "{} copies of {name} running ({mem} MB, {long} of them for over an hour)",
            procs.len()
        ));
    }
    out
}

fn describe_top(sorted: &[&Proc], show: impl Fn(&Proc) -> String) -> String {
    let names: Vec<String> = sorted.iter().take(3).map(|p| show(p)).collect();
    if names.is_empty() {
        "no process data".to_string()
    } else {
        names.join(", ")
    }
}

/// Read the machine now. Takes about half a second, the time CPU use needs to be measured.
#[must_use]
pub fn snapshot() -> Snapshot {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System};
    let kind = ProcessRefreshKind::nothing().with_cpu().with_memory();
    let mut system = System::new();
    system.refresh_memory();
    system.refresh_cpu_usage();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    std::thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));
    system.refresh_cpu_usage();
    system.refresh_processes_specifics(ProcessesToUpdate::All, true, kind);
    Snapshot {
        cpu_percent: system.global_cpu_usage(),
        total_mb: system.total_memory() / MB,
        used_mb: system.used_memory() / MB,
        procs: system
            .processes()
            .values()
            .map(|proc| Proc {
                name: proc.name().to_string_lossy().into_owned(),
                cpu: proc.cpu_usage(),
                mem_mb: proc.memory() / MB,
                run_secs: proc.run_time(),
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn proc(name: &str, cpu: f32, mem_mb: u64, run_secs: u64) -> Proc {
        Proc {
            name: name.to_string(),
            cpu,
            mem_mb,
            run_secs,
        }
    }

    #[test]
    fn names_busy_cpu_tight_memory_and_duplicate_helpers() {
        let mut procs = vec![proc("ferryman.exe", 95.0, 40, 10)];
        // Five MCP helpers, three of them left running for days.
        for run in [90_000, 90_000, 90_000, 60, 60] {
            procs.push(proc("claude.exe", 0.5, 800, run));
        }
        let snap = Snapshot {
            cpu_percent: 97.0,
            total_mb: 128 * 1024,
            used_mb: 110 * 1024,
            procs,
        };
        let lines = causes(&snap);
        assert!(lines[0].starts_with("CPU is 97% busy; the most CPU is in ferryman.exe 95%"));
        assert!(lines[1].contains("memory is 112640 of 131072 MB in use"));
        assert!(
            lines[2]
                .contains("5 copies of claude.exe running (4000 MB, 3 of them for over an hour)")
        );
    }

    #[test]
    fn a_healthy_machine_names_no_cause() {
        let snap = Snapshot {
            cpu_percent: 12.0,
            total_mb: 1000,
            used_mb: 300,
            procs: vec![proc("explorer.exe", 1.0, 100, 9999)],
        };
        assert!(causes(&snap).is_empty());
    }
}
