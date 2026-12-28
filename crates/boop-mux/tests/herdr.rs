//! The herdr backend against a real, private herdr server. Skipped where herdr
//! is not installed.

use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use boop_mux::{herdr_panes, Backends, Herdr, Multiplexer};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        let _ = Command::new("herdr").args(["server", "stop"]).output();
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(found) = probe() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn a_herdr_pane_is_driven_through_the_shared_seam() {
    if Command::new("herdr").arg("--version").output().is_err() {
        eprintln!("herdr is not installed; skipped");
        return;
    }
    // Unix socket paths are short, so not the default macOS temp dir.
    let home = tempfile::Builder::new()
        .prefix("bh")
        .tempdir_in("/tmp")
        .unwrap();
    for name in [
        "HERDR_SOCKET_PATH",
        "HERDR_SESSION",
        "HERDR_ENV",
        "HERDR_PANE_ID",
    ] {
        std::env::remove_var(name);
    }
    std::env::set_var("XDG_CONFIG_HOME", home.path());
    std::env::set_var("XDG_STATE_HOME", home.path());
    std::env::set_var("SHELL", "/bin/sh");
    let _server = Server(
        Command::new("herdr")
            .arg("server")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    let first = until("the first pane", || {
        Command::new("herdr")
            .args(["workspace", "create", "--cwd", "/", "--label", "lab"])
            .output()
            .ok()?;
        herdr_panes().into_iter().next()
    });
    assert_eq!(first.workspace_label, "lab");
    let mux = Backends;
    let workspace = first
        .target
        .to_string()
        .rsplit_once(':')
        .unwrap()
        .0
        .to_owned();

    // A real command, not text typed into a shell.
    let command =
        "printf 'ready\\n'; for i in 1 2 3; do read -r line; echo \"got <$line>\"; done; \
                   seq 1 60; printf 'x%.0s' $(seq 1 90); echo; read -r line";
    let pane = mux
        .new_window(None, &workspace, "job", "/", command)
        .unwrap();
    let shows = |text: &str| {
        until(text, || {
            mux.capture_pane(None, &pane, None)
                .ok()
                .filter(|screen| screen.contains(text))
        })
    };
    shows("ready");
    assert!(mux.target_alive(None, &pane));
    assert!(mux.has_session(None, &workspace).unwrap());
    assert_eq!(mux.pane_id(None, &pane).as_deref(), Some(pane.as_str()));

    let listed = mux.list_panes(None).unwrap();
    let row = listed.iter().find(|row| row.id == pane).unwrap();
    assert!(
        row.tty.starts_with("tty") || row.tty.starts_with("pts/"),
        "{row:?}"
    );
    assert_eq!(
        (row.pid, row.current_path.as_str()),
        (mux.pane_pid(None, &pane), "/")
    );

    let label = || herdr_panes().into_iter().find(|one| one.target.to_string() == pane).unwrap().label;
    for name in ["named by hand", ""] {
        Herdr.rename(&pane, name).unwrap();
        assert_eq!(label(), name);
    }
    let argv = Herdr.attach_argv(&pane).unwrap();
    assert_eq!((argv[0].as_str(), argv[1].as_str()), ("herdr", "terminal"), "{argv:?}");

    mux.send_text(None, &pane, "pasted").unwrap();
    mux.send_key_named(None, &pane, "Enter").unwrap();
    shows("got <pasted>");
    mux.send_keys_literal(None, &pane, "Enter C-u").unwrap();
    mux.send_key_named(None, &pane, "Enter").unwrap();
    shows("got <Enter C-u>");
    mux.send_text(None, &pane, "erased").unwrap();
    mux.send_key_named(None, &pane, "C-u").unwrap();
    mux.send_key_named(None, &pane, "Enter").unwrap();
    shows("got <>");

    shows("xxx");
    let snapshot = mux.pane_snapshot(None, &pane, 5).unwrap();
    let columns = usize::from(snapshot.size.columns);
    let seen = snapshot.window().unwrap();
    assert_eq!(seen.top, 5, "five history rows sit above the window");
    let texts: Vec<_> = snapshot.rows.iter().map(|row| row.text.as_str()).collect();
    let long = texts.iter().position(|text| text.starts_with('x')).unwrap();
    assert_eq!(texts[long].len(), columns);
    let wrapped: Vec<_> = snapshot
        .rows
        .iter()
        .filter(|row| row.wraps_previous)
        .collect();
    assert_eq!(wrapped.len(), 89 / columns, "{wrapped:?}");
    // Consecutive numbers, one per row: nothing dropped or shifted.
    let numbers: Vec<u32> = texts[..long]
        .iter()
        .map(|text| text.parse().unwrap())
        .collect();
    assert_eq!(numbers.last(), Some(&60));
    assert!(
        numbers.windows(2).all(|pair| pair[1] == pair[0] + 1),
        "{numbers:?}"
    );

    // The command's exit closes its pane; the workspace's own pane is closed by hand.
    mux.send_key_named(None, &pane, "Enter").unwrap();
    until("the pane to close", || {
        (!mux.target_alive(None, &pane)).then_some(())
    });
    assert!(mux.capture_pane(None, &pane, None).is_err());
    let first = first.target.to_string();
    assert!(mux
        .live_sessions_detailed(None)
        .unwrap()
        .iter()
        .any(|one| one.name == first));
    mux.kill_session(None, &first).unwrap();
    until("the first pane to close", || {
        (!mux.target_alive(None, &first)).then_some(())
    });

    // A pane created under a chosen name answers to it, whatever a person calls it.
    let lane = "herdr:=feature-x";
    assert!(!mux.has_session(None, lane).unwrap());
    mux.new_detached_session(None, lane, "/", "echo lane up; read -r line").unwrap();
    until("lane up", || mux.capture_pane(None, lane, None).ok().filter(|screen| screen.contains("lane up")));
    let id = mux.pane_id(None, lane).unwrap();
    Herdr.rename(&id, "renamed by a person").unwrap();
    assert_eq!(mux.pane_id(None, lane).as_deref(), Some(id.as_str()));
    assert_eq!(mux.pane_pid(None, lane), mux.pane_pid(None, &id));
    let pids = Herdr.pane_pids(None).unwrap();
    assert!(pids.contains_key(lane) && pids.get(lane) == pids.get(&id), "{pids:?}");
    assert!(Herdr.live_sessions(None).unwrap().has(lane));
    let taken = mux.new_detached_session(None, lane, "/", "true").unwrap_err().to_string();
    assert_eq!(taken, "duplicate session: herdr:=feature-x");
    // A second one shares the workspace; killing the first leaves it alone.
    mux.new_detached_session(None, "herdr:=feature-y", "/", "read -r line").unwrap();
    let homes: Vec<_> = herdr_panes().into_iter().map(|pane| (pane.name, pane.workspace_label)).collect();
    assert_eq!(homes, [("feature-x".into(), "boop lanes".into()), ("feature-y".into(), "boop lanes".into())] as [(String, String); 2]);
    mux.kill_session(None, lane).unwrap();
    until("the lane to close", || (!mux.target_alive(None, lane)).then_some(()));
    assert!(mux.target_alive(None, "herdr:=feature-y"));

    // No server: the panes are gone, not unknown, and the next create starts one.
    Command::new("herdr").args(["server", "stop"]).output().unwrap();
    until("the server to stop", || mux.has_session(None, "herdr:=feature-y").ok().filter(|live| !live));
    mux.new_detached_session(None, "herdr:=feature-z", "/", "read -r line").unwrap();
    assert!(mux.target_alive(None, "herdr:=feature-z"));
}
