//! `lane-mux: herdr` against a private herdr server: the lane opens there, every
//! job verb finds it, and `--mux tmux` still wins. Skipped without herdr.

use std::path::{Path, PathBuf};
use std::process::Command;

use boop_store::testing::BoopCommandExt;

struct Home(PathBuf);

impl Home {
    fn run(&self, program: &str, args: &[&str]) -> (bool, String) {
        let path = std::env::var("PATH").unwrap();
        let mut command = Command::new(program);
        command
            .args(args)
            .current_dir(self.0.join("repo"))
            .boop_test_root(&self.0)
            .env("BOOP_DB", self.0.join(".agent/boop.db"))
            .env("BOOP_CONFIG", self.0.join("config.json"))
            .env("XDG_STATE_HOME", self.0.join(".config"))
            .env("TMUX_TMPDIR", &self.0)
            .env("RUST_LOG", "off")
            .env("SHELL", "/bin/sh")
            .env("PATH", format!("{}:{path}", self.0.join("bin").display()));
        for name in ["HERDR_ENV", "HERDR_PANE_ID", "HERDR_SOCKET_PATH", "HERDR_SESSION"] {
            command.env_remove(name);
        }
        let output = command.output().unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8_lossy(&text).into_owned())
    }

    fn boop(&self, args: &[&str]) -> String {
        let (ok, text) = self.run("boop", args);
        assert!(ok, "boop {args:?}: {text}");
        text
    }

    fn create(&self, branch: &str, extra: &[&str]) -> String {
        let (brief, bin) = (self.0.join("brief.md"), self.0.join("bin/fake"));
        let (brief, bin) = (brief.to_str().unwrap(), bin.to_str().unwrap());
        let base = [
            "job", "create", "--branch", branch, "--brief", brief, "--harness", "claude", "--bin",
            bin, "--base-sha", "HEAD", "--no-start",
        ];
        self.boop(&[&base[..], extra].concat())
    }

    /// The first column of the lane's `job list` row.
    fn state(&self, lane: &str) -> Option<String> {
        let listed = self.boop(&["job", "list", "--no-header"]);
        let row = listed.lines().find(|row| row.contains(lane))?;
        row.split_whitespace().next().map(str::to_owned)
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        // Each lane's own session ends with it; tmux exits after its last one.
        for lane in ["feature-one", "feature-two"] {
            self.run("boop", &["job", "delete", lane]);
        }
        self.run("herdr", &["server", "stop"]);
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Written by a child, so no fork in this process can hold it open for writing.
fn script(path: &Path, body: &str) {
    let write = r#"printf '%s\n' "$1" > "$0" && chmod 755 "$0""#;
    let mut command = Command::new("/bin/sh");
    let status = command.args(["-c", write]).arg(path).arg(body).status();
    assert!(status.unwrap().success());
}

#[test]
fn a_configured_lane_opens_in_herdr_and_every_verb_finds_it() {
    if Command::new("herdr").arg("--version").output().is_err() {
        eprintln!("herdr is not installed; skipped");
        return;
    }
    // Under /tmp because a unix socket path is short.
    let home = Home(PathBuf::from(format!("/tmp/blh-{}", std::process::id())));
    for dir in ["bin", "repo", ".config", ".agent/mail"] {
        std::fs::create_dir_all(home.0.join(dir)).unwrap();
    }
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_boop"), home.0.join("bin/boop")).unwrap();
    // Answers the startup handshake, then sits.
    script(
        &home.0.join("bin/fake"),
        r#"#!/bin/sh
while read -r line; do
  echo '{"type":"assistant","message":{"role":"assistant","content":[{"type":"text","text":"boop"}]}}'
  echo '{"type":"result","subtype":"success","is_error":false,"result":"boop"}'
done"#,
    );
    std::fs::write(home.0.join("config.json"), r#"{"lane-mux":"herdr"}"#).unwrap();
    std::fs::write(home.0.join("brief.md"), "stand by\n").unwrap();
    home.run("git", &["init", "-q"]);
    let commit = "-c user.name=t -c user.email=t@example.invalid commit -q --allow-empty -m init";
    home.run("git", &commit.split(' ').collect::<Vec<_>>());

    let made = home.create("feature/one", &[]);
    assert!(made.contains("(tmux herdr:=feature-one"), "{made}");
    let made = home.create("feature/two", &["--mux", "tmux"]);
    assert!(made.contains("(tmux feature-two"), "{made}");
    for lane in ["feature-one", "feature-two"] {
        let state = home.state(lane).unwrap();
        assert!(["live", "idle"].contains(&state.as_str()), "{lane} is {state}");
        assert!(home.boop(&["job", "pane", lane]).contains("[boop]"));
    }
    home.boop(&["job", "kill", "feature-one"]);
    assert_eq!(home.state("feature-one").as_deref(), Some("dead"));
    let again = home.create("feature/one", &[]);
    assert!(again.contains("reclaim: feature-one was dead"), "{again}");
    home.boop(&["job", "delete", "feature-one"]);
    assert_eq!(home.state("feature-one"), None);
    let (_, panes) = home.run("herdr", &["pane", "list"]);
    assert!(!panes.contains("feature-one"), "{panes}");

    let brief = home.0.join("brief.md");
    let refused = home.run(
        "boop",
        &[
            "job", "create", "--branch", "feature/no", "--brief", brief.to_str().unwrap(), "--mux",
            "zellij",
        ],
    );
    assert!(!refused.0 && refused.1.contains("no multiplexer `zellij`"), "{refused:?}");
}
