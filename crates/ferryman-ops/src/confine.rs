//! The client wall as a control, not a request: what a process started for an order can reach.
//!
//! The ferry root's `law` folder and every walled channel are hidden from the child, and from
//! everything it starts, unless the child works in them. On Linux that is a `bwrap` mount
//! namespace. A container sees only what is mounted, so its mounts are checked instead.
//! Anywhere the folders cannot be hidden, the process is not started.
//!
//! ponytail: hides folders, not every route to them. A walled checkout outside `law`, git
//! hooks the worker itself later runs, and local daemons the child can talk to are not
//! covered; a separate OS account per walled client is the upgrade.

use anyhow::{Result, bail};
use std::path::{Path, PathBuf};

fn real(path: &Path) -> PathBuf {
    path.canonicalize().unwrap_or_else(|_| path.to_path_buf())
}

/// The folders to hide from a process whose own folders are `homes`, and those inside them
/// that are its own and stay.
fn walls(homes: &[&Path]) -> (Vec<PathBuf>, Vec<PathBuf>) {
    // Tests run from a checkout inside a real ferry root and must not pick it up.
    #[cfg(test)]
    ferryman_channel::ferry::isolate_root_search_for_this_thread();
    let mut roots: Vec<PathBuf> = homes
        .iter()
        .filter_map(|home| ferryman_channel::ferry::find_root_from(home))
        .chain(ferryman_channel::ferry::find_root())
        .map(|root| real(&root.path))
        .collect();
    roots.sort();
    roots.dedup();
    let homes: Vec<PathBuf> = homes.iter().map(|home| real(home)).collect();
    let (mut hidden, mut own) = (Vec::new(), Vec::new());
    for root in roots {
        let law = root.join("law");
        if law.is_dir() {
            let law = real(&law);
            for home in &homes {
                if let Some(client) = home.strip_prefix(&law).ok().and_then(|p| p.iter().next()) {
                    own.push(law.join(client));
                }
            }
            hidden.push(law);
        }
        for channel in std::fs::read_dir(root.join("comms"))
            .into_iter()
            .flatten()
            .flatten()
        {
            let channel = real(&channel.path());
            if ferryman_channel::wall::walled_channel(&channel)
                && !homes.iter().any(|home| home.starts_with(&channel))
            {
                hidden.push(channel);
            }
        }
    }
    own.sort();
    own.dedup();
    (hidden, own)
}

/// The command that runs `program` with other clients' folders out of its reach.
///
/// # Errors
/// There are folders to hide and this machine cannot hide them.
pub fn confine(program: &str, args: &[String], homes: &[&Path]) -> Result<(String, Vec<String>)> {
    let (hidden, own) = walls(homes);
    if hidden.is_empty() {
        return Ok((program.to_string(), args.to_vec()));
    }
    let can_hide = cfg!(target_os = "linux")
        && ferryman_channel::proc::command("bwrap")
            .args(["--unshare-user", "--dev-bind", "/", "/", "true"])
            .output()
            .is_ok_and(|probe| probe.status.success());
    if !can_hide {
        bail!(
            "client wall: '{program}' was not started, because this machine cannot keep it out \
             of client folders. Run it on Linux with a working bwrap, or in a container \
             (sandbox = \"docker:IMAGE\" or \"podman:IMAGE\" in agent.toml)"
        );
    }
    let mut full: Vec<String> = ["--unshare-user", "--dev-bind", "/", "/"]
        .map(String::from)
        .to_vec();
    let text = |path: &Path| path.to_string_lossy().into_owned();
    for folder in &hidden {
        full.extend(["--tmpfs".to_string(), text(folder)]);
    }
    for folder in &own {
        full.extend(["--bind".to_string(), text(folder), text(folder)]);
    }
    full.extend(["--".to_string(), program.to_string()]);
    full.extend_from_slice(args);
    Ok(("bwrap".to_string(), full))
}

/// Refuse a container whose mounts would show it a client folder that is not its own.
///
/// # Errors
/// A mount is inside a hidden folder, or holds one.
pub fn check_mounts(workspace: &Path, mounts: &[String], homes: &[&Path]) -> Result<()> {
    let (hidden, own) = walls(homes);
    // `host:container[:options]`, where the host may start with a drive letter.
    let source = |mount: &str| {
        let skip = if mount.get(1..2) == Some(":") { 2 } else { 0 };
        let end = mount[skip..].find(':').map_or(mount.len(), |at| at + skip);
        PathBuf::from(&mount[..end])
    };
    for path in std::iter::once(workspace.to_path_buf()).chain(mounts.iter().map(|m| source(m))) {
        let path = real(&path);
        if !own.iter().any(|folder| path.starts_with(folder))
            && hidden
                .iter()
                .any(|folder| path.starts_with(folder) || folder.starts_with(&path))
        {
            bail!(
                "client wall: the container was not started, because mounting {} would show \
                 it a client folder",
                path.display()
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentConfig;
    use std::fs;

    const SECRET: &str = "dummy-client-secret";

    /// A made-up ferry root: two clients, one open project.
    fn ferry_root() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("ferry");
        for folder in ["comms", "work", "repos/open", "law/acme", "law/other"] {
            fs::create_dir_all(root.join(folder)).unwrap();
        }
        for client in ["acme", "other"] {
            fs::write(root.join("law").join(client).join("file.txt"), SECRET).unwrap();
        }
        (dir, root)
    }

    /// An engine whose one "tool call" is to read `path`, run through the real spawn site.
    async fn read_as_agent(from: &Path, path: &Path) -> Result<(bool, String)> {
        let args = serde_json::json!(["-c", "cat \"$1\"", "sh", path.to_string_lossy()]);
        let config =
            AgentConfig::parse(&format!("agent = \"w\"\ncommand = \"sh\"\nargs = {args}\n"))
                .unwrap();
        crate::agent::run_for_test(&config, from).await
    }

    #[tokio::test]
    async fn a_non_walled_workers_tool_call_to_a_client_path_is_refused() {
        let (_dir, root) = ferry_root();
        match read_as_agent(&root.join("repos/open"), &root.join("law/acme/file.txt")).await {
            // Cannot be hidden here: never started.
            Err(error) => assert!(error.to_string().contains("client wall"), "{error:#}"),
            // Hidden: the read finds nothing.
            Ok((ok, stdout)) => {
                assert!(!ok);
                assert!(!stdout.contains(SECRET));
            }
        }
    }

    #[tokio::test]
    async fn a_walled_worker_reads_its_own_client_and_no_other() {
        let (_dir, root) = ferry_root();
        let home = root.join("law/acme");
        // Only where the wall can be built; elsewhere the refusal above is the control.
        let Ok((ok, stdout)) = read_as_agent(&home, &home.join("file.txt")).await else {
            return;
        };
        assert!(ok && stdout.contains(SECRET));
        let (ok, stdout) = read_as_agent(&home, &root.join("law/other/file.txt"))
            .await
            .unwrap();
        assert!(!ok && !stdout.contains(SECRET));
    }

    #[test]
    fn a_container_mount_that_shows_a_client_folder_is_refused() {
        let (_dir, root) = ferry_root();
        let open = root.join("repos/open");
        let mount = |path: &Path| vec![format!("{}:/x:ro", path.display())];
        for shows in [root.clone(), root.join("law/acme")] {
            assert!(check_mounts(&open, &mount(&shows), &[&open]).is_err());
        }
        assert!(check_mounts(&open, &mount(&open), &[&open]).is_ok());
        let home = root.join("law/acme");
        assert!(check_mounts(&home, &[], &[&home]).is_ok());
    }
}
