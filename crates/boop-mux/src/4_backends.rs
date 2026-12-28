//! Every backend behind one `Multiplexer`. The target's own spelling picks the
//! backend; a listing asks all of them. Creating by name stays with tmux, the
//! one backend that lets the caller choose the name.

use std::collections::BTreeMap;
use std::process::{ExitStatus, Output};

use anyhow::Result;

use crate::{
    Herdr, HerdrTarget, LiveSessions, Multiplexer, Pane, PaneHit, Session, StatusGeometry,
    TerminalSnapshot, Tmux,
};

pub struct Backends;

fn of(target: &str) -> &'static dyn Multiplexer {
    match HerdrTarget::parse(target) {
        Some(_) => &Herdr,
        None => &Tmux,
    }
}

/// A named socket is one tmux server, so no other backend belongs in its answer.
fn herdr_too(socket: Option<&str>) -> bool {
    socket.is_none()
}

impl Multiplexer for Backends {
    /// A server started inside the other backend hands its panes both sets of
    /// variables. The pane that really holds this process is the one whose root
    /// process is above it; servers daemonize, so the outer pane's is not.
    fn caller_pane(&self) -> Option<String> {
        let (tmux, herdr) = (Tmux.caller_pane(), Herdr.caller_pane());
        let (Some(tmux_pane), Some(herdr_pane)) = (&tmux, &herdr) else {
            return herdr.or(tmux);
        };
        let ours = |mux: &dyn Multiplexer, pane: &str| {
            let pid = mux.pane_pid(None, pane);
            pid.is_some_and(|pid| ancestors().contains(&pid))
        };
        match (ours(&Tmux, tmux_pane), ours(&Herdr, herdr_pane)) {
            (false, true) => herdr,
            _ => tmux,
        }
    }
    fn current_pane(&self, socket: Option<&str>) -> Option<String> {
        herdr_too(socket)
            .then(|| self.caller_pane())
            .flatten()
            .or_else(|| Tmux.current_pane(socket))
    }

    fn status_geometry(&self, socket: Option<&str>, target: &str) -> Option<StatusGeometry> {
        of(target).status_geometry(socket, target)
    }
    fn session_of_pane(&self, socket: Option<&str>, pane: &str) -> Option<String> {
        of(pane).session_of_pane(socket, pane)
    }
    fn pane_id(&self, socket: Option<&str>, target: &str) -> Option<String> {
        of(target).pane_id(socket, target)
    }
    fn pane_pid(&self, socket: Option<&str>, target: &str) -> Option<u32> {
        of(target).pane_pid(socket, target)
    }
    fn attach_session(&self, socket: Option<&str>, target: &str) -> Result<ExitStatus> {
        of(target).attach_session(socket, target)
    }
    fn has_session(&self, socket: Option<&str>, session: &str) -> Result<bool> {
        of(session).has_session(socket, session)
    }
    fn kill_session(&self, socket: Option<&str>, session: &str) -> Result<()> {
        of(session).kill_session(socket, session)
    }
    fn target_alive(&self, socket: Option<&str>, target: &str) -> bool {
        of(target).target_alive(socket, target)
    }
    fn capture_pane(
        &self,
        socket: Option<&str>,
        target: &str,
        lines: Option<u32>,
    ) -> Result<String> {
        of(target).capture_pane(socket, target, lines)
    }
    fn pane_snapshot(
        &self,
        socket: Option<&str>,
        target: &str,
        above: u32,
    ) -> Option<TerminalSnapshot> {
        of(target).pane_snapshot(socket, target, above)
    }
    fn pane_at(&self, socket: Option<&str>, session: &str, col: u16, row: u16) -> Option<PaneHit> {
        of(session).pane_at(socket, session, col, row)
    }
    fn new_detached_session(
        &self,
        socket: Option<&str>,
        name: &str,
        cwd: &str,
        command: &str,
    ) -> Result<()> {
        of(name).new_detached_session(socket, name, cwd, command)
    }
    fn new_bare_session(&self, socket: Option<&str>, name: &str) -> Result<()> {
        of(name).new_bare_session(socket, name)
    }
    fn new_window(
        &self,
        socket: Option<&str>,
        session: &str,
        name: &str,
        cwd: &str,
        command: &str,
    ) -> Result<String> {
        of(session).new_window(socket, session, name, cwd, command)
    }
    fn swap_windows(&self, socket: Option<&str>, source: &str, destination: &str) -> Result<()> {
        of(source).swap_windows(socket, source, destination)
    }
    fn kill_window(&self, socket: Option<&str>, target: &str) -> Result<()> {
        of(target).kill_window(socket, target)
    }
    fn send_key_named(&self, socket: Option<&str>, pane: &str, key: &str) -> Result<()> {
        of(pane).send_key_named(socket, pane, key)
    }
    fn send_text(&self, socket: Option<&str>, pane: &str, text: &str) -> Result<()> {
        of(pane).send_text(socket, pane, text)
    }
    fn send_keys_literal(&self, socket: Option<&str>, pane: &str, text: &str) -> Result<()> {
        of(pane).send_keys_literal(socket, pane, text)
    }

    /// tmux format strings; herdr has no counterpart to expand them.
    fn list_panes_formatted(
        &self,
        socket: Option<&str>,
        target: Option<&str>,
        format: &str,
    ) -> Result<Output> {
        Tmux.list_panes_formatted(socket, target, format)
    }

    // `None` tells the caller tmux could not be asked, so its lanes must not be
    // called dead. herdr answering does not change that.
    fn pane_pids(&self, socket: Option<&str>) -> Option<BTreeMap<String, u32>> {
        let mut pids = Tmux.pane_pids(socket)?;
        if herdr_too(socket) {
            pids.extend(Herdr.pane_pids(None).unwrap_or_default());
        }
        Some(pids)
    }
    fn live_sessions(&self, socket: Option<&str>) -> Option<LiveSessions> {
        let mut live = Tmux.live_sessions(socket)?;
        if herdr_too(socket) {
            live.names
                .extend(Herdr.live_sessions(None).unwrap_or_default().names);
        }
        Some(live)
    }

    // These two are read to find one pane, so either backend alone is an answer.
    fn list_panes(&self, socket: Option<&str>) -> Option<Vec<Pane>> {
        joined(
            Tmux.list_panes(socket),
            herdr_too(socket).then(|| Herdr.list_panes(None)).flatten(),
        )
    }
    fn live_sessions_detailed(&self, socket: Option<&str>) -> Option<Vec<Session>> {
        joined(
            Tmux.live_sessions_detailed(socket),
            herdr_too(socket)
                .then(|| Herdr.live_sessions_detailed(None))
                .flatten(),
        )
    }
}

fn joined<T>(tmux: Option<Vec<T>>, herdr: Option<Vec<T>>) -> Option<Vec<T>> {
    let herdr = herdr.filter(|rows| !rows.is_empty());
    match (tmux, herdr) {
        (None, None) => None,
        (tmux, herdr) => Some(tmux.into_iter().chain(herdr).flatten().collect()),
    }
}

/// This process and everything above it, from one `ps`.
fn ancestors() -> Vec<u32> {
    let Ok(output) = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid="])
        .output()
    else {
        return Vec::new();
    };
    let parents: BTreeMap<u32, u32> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, parent) = line.trim().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, parent.trim().parse().ok()?))
        })
        .collect();
    let mut chain = vec![std::process::id()];
    while let Some(parent) = parents.get(&chain[chain.len() - 1]).filter(|pid| **pid > 1) {
        chain.push(*parent);
    }
    chain
}
