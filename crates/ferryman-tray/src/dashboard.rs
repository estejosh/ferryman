//! The dashboard, kept alive by the tray.
//!
//! The dashboard is where the master signs orders and approvals, and it was a process
//! someone had to remember to start: when it was not running, the page simply did not
//! load and there was no way back without a terminal. The tray is already running at
//! logon, so it serves the dashboard itself, on the address people have bookmarked.
//!
//! If something else already holds the port (a `ferry dashboard` started by hand), the
//! tray leaves it alone and tries again later, so it takes over if that one goes away.
//!
//! Finding the home project follows the desktop-app branch's `boot.rs`: ask the machine
//! (`find_root`), not the folder the tray was launched from, which at logon is nowhere.

use std::{net::SocketAddr, sync::Arc, time::Duration};

use ferryman_channel::{ProjectRoute, ferry};
use ferryman_server::{
    dashboard::{self, DashboardState},
    operators::OperatorStore,
};

/// The address the dashboard has always had on beastly, so bookmarks keep working.
pub const PORT: u16 = 7878;

/// Minutes of inactivity before an operator is signed out: the CLI's default.
const SESSION_MINUTES: u64 = 15;

/// `FERRYMAN_TRAY_PORT` moves it, for testing beside a running dashboard.
fn port() -> u16 {
    std::env::var("FERRYMAN_TRAY_PORT")
        .ok()
        .and_then(|port| port.parse().ok())
        .unwrap_or(PORT)
}

pub fn url() -> String {
    format!("http://127.0.0.1:{}/", port())
}

/// Every project this machine has filed, home first.
///
/// Home is `ferryman` when it is filed: operator identities are kept beside the home
/// project's checkout, so a different home would not know the master's sign-in.
pub fn projects() -> Vec<ProjectRoute> {
    let Some(root) = ferry::find_root() else {
        return Vec::new();
    };
    let mut entries = root.projects();
    entries.sort_by(|a, b| {
        (
            a.project_id != "ferryman",
            a.attachment().is_none(),
            &a.project_id,
        )
            .cmp(&(
                b.project_id != "ferryman",
                b.attachment().is_none(),
                &b.project_id,
            ))
    });
    entries
        .iter()
        .filter_map(|entry| entry.route(&root).ok().map(|(route, _)| route))
        .collect()
}

/// This machine's own tailnet name, e.g. `beastly.tailbdd0ba.ts.net`, from `tailscale
/// status --json`. `tailscale serve` forwards the phone's requests to the loopback port
/// with that `Host`, and the dashboard refuses any host it was not told about (10 Dec:
/// the phone's "See how my projects are doing" showed only an error once the tray, not a
/// hand-started `ferry dashboard --allow-host`, held the port). The machine's own name is
/// not one an attacker can register, so it is safe to allow; no tailscale, nothing added.
fn own_tailnet_name() -> Option<String> {
    let out = ferryman_channel::proc::command("tailscale")
        .args(["status", "--json"])
        .output()
        .ok()?;
    let status: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    let name = status["Self"]["DNSName"].as_str()?.trim_end_matches('.');
    (!name.is_empty()).then(|| name.to_string())
}

/// Serve the dashboard for as long as the tray runs, on a background thread.
pub fn keep_alive() {
    std::thread::spawn(|| {
        dashboard::allow_hosts(own_tailnet_name().into_iter().collect());
        let runtime = match tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        {
            Ok(runtime) => runtime,
            Err(error) => {
                eprintln!("ferryman-tray: no runtime for the dashboard: {error}");
                return;
            }
        };
        loop {
            // Re-read every round: a project filed after logon becomes home next time.
            if let Some(route) = projects().into_iter().next() {
                let route = Arc::new(route);
                let operators = OperatorStore::new(&route.attachment);
                let state = DashboardState::new(
                    route,
                    operators,
                    false,
                    Duration::from_secs(SESSION_MINUTES * 60),
                );
                let addr = SocketAddr::from(([127, 0, 0, 1], port()));
                // Returns when the port is taken or the server stops; either way, wait and
                // try again rather than give up for the rest of the session.
                if let Err(error) = runtime.block_on(dashboard::serve(state, addr)) {
                    eprintln!("ferryman-tray: dashboard not served here: {error:#}");
                }
            }
            std::thread::sleep(Duration::from_secs(30));
        }
    });
}

/// How many things wait on the master across every project: questions for the human and
/// finished work waiting for the master's approval.
pub fn waiting() -> usize {
    projects()
        .iter()
        .map(|route| {
            ferryman_channel::questions::pending(route).len()
                + ferryman_channel::gate::waiting(route).len()
        })
        .sum()
}

/// Open the dashboard in the person's own browser. Only ever on a click.
pub fn open() {
    let url = url();
    let _ = if cfg!(windows) {
        ferryman_channel::proc::command("cmd")
            .args(["/C", "start", "", &url])
            .spawn()
    } else if cfg!(target_os = "macos") {
        ferryman_channel::proc::command("open").arg(&url).spawn()
    } else {
        ferryman_channel::proc::command("xdg-open")
            .arg(&url)
            .spawn()
    };
}
