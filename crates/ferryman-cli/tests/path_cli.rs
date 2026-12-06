//! `ferry path` and the PATH.md line of `ferry_catchup`, through the real binary.

use ferryman_channel::ferry::Root;
use serde_json::{Value, json};
use std::fs;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Command, Stdio};

const PATH_MD: &str = "# PATH: alpha\n\nStage: prototype\n\n## Stages\n- idea\n- prototype\n- beta\n\n\
## Exit criteria\n### prototype\n- [ ] file: README.md\n- [x] owner says: it works\n\n\
## Next steps\n1. first\n2. second\n";

fn cmd(root: &Root, state: &Path, base: &Path, repo: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_ferry"));
    c.current_dir(repo)
        .env("FERRYMAN_ROOT", &root.path)
        .env("FERRYMAN_STATE_DIR", state)
        .env("LOCALAPPDATA", state)
        .env("HOME", base)
        .env("USERPROFILE", base)
        .env("FERRYMAN_AGENT", "smoke-app")
        .env("FERRYMAN_MCP_NO_UPDATE_CHECK", "1");
    c
}

fn run(c: &mut Command) -> String {
    let out = c.output().unwrap();
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(out.status.success(), "{text}");
    text
}

#[test]
fn path_commands_and_catchup_line_work() {
    let dir = tempfile::tempdir().unwrap();
    let base = dir.path();
    let root = Root::create_with_layout(&base.join("ferry"), 1).unwrap();
    let channel = root.comms().join("alpha-ferryman");
    fs::create_dir_all(channel.join("agents")).unwrap();
    let repo = root.repos().join("alpha");
    let bridge = repo.join(".ferryman").join("bridge.toml");
    fs::create_dir_all(bridge.parent().unwrap()).unwrap();
    fs::write(
        &bridge,
        format!(
            "project = \"alpha\"\nworkspace = \"{}\"\nattachment = \"{}\"\ncommunications = \"{}\"\n",
            repo.display(),
            repo.join(".ferryman").display(),
            channel.display()
        ),
    )
    .unwrap();
    assert!(root.adopt("alpha", &channel, Some(&repo)).unwrap());
    let state = base.join("state");
    fs::create_dir_all(&state).unwrap();
    fs::write(repo.join("PATH.md"), PATH_MD).unwrap();

    // MCP: join, then catchup carries the PATH line.
    let mut child = cmd(&root, &state, base, &repo)
        .args(["mcp", "serve", "--as", "smoke-app", "--project", "alpha"])
        .arg("--workspace")
        .arg(&repo)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdin = child.stdin.take().unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut call = |id: u32, name: &str| -> Value {
        let req = json!({"jsonrpc":"2.0","id":id,"method":"tools/call",
            "params":{"name":name,"arguments":{}}});
        writeln!(stdin, "{req}").unwrap();
        stdin.flush().unwrap();
        let mut line = String::new();
        stdout.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    };
    call(1, "ferry_join");
    let caught = call(2, "ferry_catchup");
    let path = &caught["result"]["structuredContent"]["path"];
    assert_eq!(path["stage"], "prototype", "{caught}");
    assert_eq!(path["next_steps"], json!(["first", "second"]), "{caught}");
    drop(stdin);
    child.wait().unwrap();

    // CLI: show, check (open), propose-advance refuses, then criteria hold and it asks once.
    let show = run(cmd(&root, &state, base, &repo).args(["path", "show", "alpha"]));
    assert!(
        show.contains("stage prototype") && show.contains("next stage: beta"),
        "{show}"
    );
    let check = run(cmd(&root, &state, base, &repo).args(["path", "check", "alpha"]));
    assert!(check.contains("[open] file: README.md"), "{check}");
    let no = run(cmd(&root, &state, base, &repo).args(["path", "propose-advance", "alpha"]));
    assert!(no.contains("no tap raised"), "{no}");

    fs::write(repo.join("README.md"), "hi").unwrap();
    let yes = run(cmd(&root, &state, base, &repo).args(["path", "propose-advance", "alpha"]));
    assert!(
        yes.contains("asked the human to move alpha from prototype to beta"),
        "{yes}"
    );
    let again = run(cmd(&root, &state, base, &repo).args(["path", "propose-advance", "alpha"]));
    assert!(again.contains("not asking twice"), "{again}");
}
