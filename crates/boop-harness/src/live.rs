//! Which sessions of one harness are running right now, read from that
//! harness's own registry: a file it writes per process, its state database,
//! or its server. No tmux scraping, no transcript mtime.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Result;

use crate::harness::HarnessId;
use crate::Registry;

/// What a live session is doing at the moment it was observed.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum LiveStatus {
    Busy,
    Idle,
    Unknown,
}

/// Whether a harness-native session is the interactive root or one of its
/// internal collaboration/approval children. `Unknown` preserves launch
/// support for registries that do not expose this distinction.
#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum LiveSessionScope {
    Root,
    Child,
    Unknown,
}

/// Where a message is written to reach a running session.
#[derive(Clone, Eq, PartialEq, Debug)]
pub enum DoorAddress {
    /// A newline-delimited JSON socket the harness process listens on.
    UnixSocket {
        path: PathBuf,
        token: Option<String>,
    },
    /// A remote-control daemon addressed by socket plus the thread inside it.
    AppServer { socket: PathBuf, thread: String },
    /// An HTTP server whose sessions the TUI shares.
    Http { base: url::Url, session: String },
    /// The harness publishes no door for a running TUI.
    None,
}

/// One running session of one harness, as its own registry reports it.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct LiveSession {
    pub harness: HarnessId,
    pub session_id: String,
    pub pid: Option<u32>,
    pub cwd: Option<PathBuf>,
    /// The pane id alone, `%3418`, never the window or session prefix.
    pub tmux_pane: Option<String>,
    pub status: LiveStatus,
    pub door: DoorAddress,
    pub observed_ms: u64,
    /// When the session began, from the harness's own record; `None` where
    /// the registry keeps no start time.
    pub started_ms: Option<u64>,
    pub scope: LiveSessionScope,
    /// Interactive root owning this child when the harness exposes or permits
    /// recovery of the relation. Root and unrelated sessions carry `None`.
    pub parent_session: Option<String>,
}

/// The live-session registry of one harness.
pub trait LiveSessions: Send + Sync {
    /// Harness-native registry only. An empty vector means nothing of this
    /// harness is running, never that the lookup failed.
    fn live_sessions(&self) -> Result<Vec<LiveSession>>;

    /// Resolve an explicitly registered route through the harness's own
    /// control plane. A harness-specific endpoint belongs to its adapter.
    fn live_session_for_route(
        &self,
        route: &boop_store::bus::Route,
    ) -> Result<Option<LiveSession>> {
        // Pane numbers repeat across tmux servers and can be reused after an
        // exit. A bound conversation is authoritative, including when stale.
        if let Some(id) = route.session_id.as_deref() {
            return Ok(self
                .live_sessions()?
                .into_iter()
                .find(|session| session.session_id == id));
        }
        if let Some(target) = route.tmux.as_deref() {
            let pane = pane_of_target(target).unwrap_or_else(|| target.to_owned());
            if let Some(live) = self.live_session_in_pane(&pane)? {
                return Ok(Some(live));
            }
        }
        Ok(None)
    }

    /// The session occupying a pane. A tmux `pane` is matched as written and
    /// with a leading `%` added, so both `3418` and `%3418` resolve. A herdr
    /// pane is matched by the conversation herdr's integration reported.
    fn live_session_in_pane(&self, pane: &str) -> Result<Option<LiveSession>> {
        let wanted = pane.trim().trim_start_matches('%');
        if wanted.is_empty() {
            return Ok(None);
        }
        if boop_store::tmux::HerdrTarget::parse(wanted).is_some() {
            let Some(id) = herdr_conversation(wanted) else {
                return Ok(None);
            };
            return Ok(self
                .live_sessions()?
                .into_iter()
                .find(|session| session.session_id == id));
        }
        Ok(self.live_sessions()?.into_iter().find(|session| {
            session
                .tmux_pane
                .as_deref()
                .is_some_and(|held| held.trim_start_matches('%') == wanted)
        }))
    }

    /// The session occupying `pane` on an explicitly selected tmux socket.
    /// `None` retains the calling process's `TMUX` context. Harnesses without
    /// a mux-backed registry use the pane-only implementation.
    fn live_session_in_pane_on_socket(
        &self,
        pane: &str,
        _socket: Option<&str>,
    ) -> Result<Option<LiveSession>> {
        self.live_session_in_pane(pane)
    }
}

/// Milliseconds since the epoch, the stamp every observation carries.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as u64)
        .unwrap_or(0)
}

/// Whether a pid names a process this user can still signal. Registry files
/// outlive their process, so every reader filters on this.
pub fn pid_alive(pid: u32) -> bool {
    // Signal 0 runs the permission and existence checks and delivers nothing.
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 }
}

/// The conversation herdr says is running in one of its panes.
fn herdr_conversation(pane: &str) -> Option<String> {
    boop_store::tmux::herdr_panes()
        .into_iter()
        .find(|seen| seen.target.to_string() == pane)
        .map(|seen| seen.agent_session)
        .filter(|id| !id.is_empty())
}

/// The pane id inside a tmux target such as `projects-2:@3418.%3418`. A herdr
/// pane target is already the id.
pub fn pane_of_target(target: &str) -> Option<String> {
    if boop_store::tmux::HerdrTarget::parse(target).is_some() {
        return Some(target.to_owned());
    }
    let pane = target.rsplit('.').next()?.trim();
    pane.starts_with('%').then(|| pane.to_string())
}

/// A root session whose process runs on a real terminal no tmux pane owns.
#[derive(Clone, Eq, PartialEq, Debug)]
pub struct OffTmuxSession {
    pub session: LiveSession,
    /// Bare device name, `ttys023`.
    pub tty: String,
}

/// Root sessions the harness registries report on a terminal outside
/// `pane_ttys`. `tty_of` answers only those pids' terminals (`??` is none).
pub fn off_tmux_sessions<'a>(
    live: impl Iterator<Item = &'a dyn LiveSessions>,
    pane_ttys: &std::collections::HashSet<String>,
    tty_of: impl FnOnce(&[u32]) -> std::collections::HashMap<u32, String>,
) -> Vec<OffTmuxSession> {
    let candidates: Vec<(LiveSession, u32)> = live
        .flat_map(|registry| registry.live_sessions().unwrap_or_default())
        .filter(|session| session.tmux_pane.is_none() && session.scope != LiveSessionScope::Child)
        .filter_map(|session| session.pid.map(|pid| (session, pid)))
        .collect();
    let pids: Vec<u32> = candidates.iter().map(|(_, pid)| *pid).collect();
    let ttys = if pids.is_empty() {
        Default::default()
    } else {
        tty_of(&pids)
    };
    candidates
        .into_iter()
        .filter_map(|(session, pid)| {
            let tty = ttys.get(&pid)?;
            (tty != "??" && !pane_ttys.contains(tty)).then(|| OffTmuxSession {
                session,
                tty: tty.clone(),
            })
        })
        .collect()
}

/// Terminal of each pid, one `ps` call for the whole set.
pub fn ps_ttys(pids: &[u32]) -> std::collections::HashMap<u32, String> {
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Ok(out) = std::process::Command::new("ps")
        .args(["-o", "pid=,tty=", "-p", &list])
        .output()
    else {
        return Default::default();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|line| {
            let mut fields = line.split_whitespace();
            Some((fields.next()?.parse().ok()?, fields.next()?.to_string()))
        })
        .collect()
}

/// The harness session standing in a tmux pane, answered by each harness's own
/// live registry rather than by a transcript mtime or a tmux scrape. `pane` is
/// the resolved pane id; `mail_dir` is the resolved mailbox for the route
/// fallback.
pub fn session_in_pane(
    registry: &Registry,
    pane: &str,
    mail_dir: &Path,
) -> anyhow::Result<Option<String>> {
    session_in_pane_on_socket(registry, pane, None, mail_dir)
}

/// Socket-aware form of [`session_in_pane`]. Callers that already carry a
/// `SpawnSpec.socket` pass it here; callers inside a tmux client pass `None`
/// and preserve that client's inherited `TMUX` context.
pub fn session_in_pane_on_socket(
    registry: &Registry,
    pane: &str,
    socket: Option<&str>,
    mail_dir: &Path,
) -> anyhow::Result<Option<String>> {
    let registered = live_registered_session_in_pane(pane, socket, mail_dir)
        .map(|registered| registered.map(|session| resolve_registered_session(registry, &session)));
    if let Some(session) = session_from_sources(
        registered,
        registry.all().iter().map(|harness| harness.live()),
        pane,
        socket,
    ) {
        return Ok(Some(session));
    }
    // Codex, opencode and kimi keep no pane in their live registries, so herdr's
    // own record is the last source for a pane boop did not open.
    route_session_in_pane(pane, socket, mail_dir)
        .map(|session| session.or_else(|| herdr_conversation(pane)))
        .map(|session| session.map(|session| resolve_registered_session(registry, &session)))
}

fn session_from_sources<'a>(
    registered: anyhow::Result<Option<String>>,
    live: impl Iterator<Item = &'a dyn LiveSessions>,
    pane: &str,
    socket: Option<&str>,
) -> Option<String> {
    registered.ok().flatten().or_else(|| {
        live.filter_map(|source| session_from_live_in_pane(source, pane, socket))
            .next()
    })
}

/// A native wrapper records both its pane route and the frontend process bound
/// to that session. Prefer that relation while the recorded process is alive:
/// a harness breadcrumb can survive its TUI and later see the same tty reused
/// by a different harness in the same pane.
fn live_registered_session_in_pane(
    pane: &str,
    socket: Option<&str>,
    mail_dir: &Path,
) -> anyhow::Result<Option<String>> {
    let Some(panes) = boop_store::tmux::mux().list_panes(socket) else {
        return Ok(None);
    };
    if !panes.iter().any(|candidate| same_pane(&candidate.id, pane)) {
        return Ok(None);
    }
    let routes = boop_store::bus::read_routes(mail_dir)?;
    let store = boop_store::ident::Store::open_readonly(boop_store::bus::db_path(mail_dir)?)?;
    live_registered_session(&store, routes.values(), pane)
}

fn live_registered_session<'a>(
    store: &boop_store::ident::Store,
    routes: impl Iterator<Item = &'a boop_store::bus::Route>,
    pane: &str,
) -> anyhow::Result<Option<String>> {
    for route in routes {
        let Some((held, session)) = route.tmux.as_deref().zip(route.session_id.as_deref()) else {
            continue;
        };
        if !same_pane(held, pane) {
            continue;
        }
        let Some(live) = store.live_row(session)? else {
            continue;
        };
        let recorded_pane = live
            .tmux_pane
            .as_deref()
            .is_some_and(|held| same_pane(held, pane));
        let process_alive = live
            .pid
            .and_then(|pid| u32::try_from(pid).ok())
            .is_some_and(pid_alive);
        if recorded_pane && process_alive {
            return Ok(Some(session.to_owned()));
        }
    }
    Ok(None)
}

fn same_pane(left: &str, right: &str) -> bool {
    left.trim_start_matches('%') == right.trim_start_matches('%')
}

fn session_from_live_in_pane(
    live: &dyn LiveSessions,
    pane: &str,
    socket: Option<&str>,
) -> Option<String> {
    let bound = live
        .live_session_in_pane_on_socket(pane, socket)
        .ok()
        .flatten()?;
    let sessions = live.live_sessions().unwrap_or_default();
    Some(interactive_session_id(&bound, &sessions))
}

/// Resolve an observed process or pane to its interactive session. Only an
/// explicit native parent relation may redirect a child row. Cwd and start
/// time are descriptive fields, not identity evidence.
pub(crate) fn interactive_session_id(bound: &LiveSession, _sessions: &[LiveSession]) -> String {
    if bound.scope != LiveSessionScope::Child {
        return bound.session_id.clone();
    }
    if let Some(parent) = &bound.parent_session {
        return parent.clone();
    }
    bound.session_id.clone()
}

fn resolve_registered_session(registry: &Registry, session: &str) -> String {
    for harness in registry.all() {
        let Ok(sessions) = harness.live().live_sessions() else {
            continue;
        };
        if let Some(bound) = sessions
            .iter()
            .find(|candidate| candidate.session_id == session)
        {
            return interactive_session_id(bound, &sessions);
        }
    }
    session.to_owned()
}

// Only claude fills `LiveSession.tmux_pane`; the other three fall back to the
// boop route registry.
fn route_session_in_pane(
    pane: &str,
    socket: Option<&str>,
    mail_dir: &Path,
) -> anyhow::Result<Option<String>> {
    let Some(panes) = boop_store::tmux::mux().list_panes(socket) else {
        return Ok(None);
    };
    if !panes.iter().any(|candidate| same_pane(&candidate.id, pane)) {
        return Ok(None);
    }
    let routes = boop_store::bus::read_routes(mail_dir)?;
    Ok(routes.into_values().find_map(|route| {
        let held = route.tmux.as_deref()?;
        same_pane(held, pane).then_some(route.session_id).flatten()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Two;

    impl LiveSessions for Two {
        fn live_sessions(&self) -> Result<Vec<LiveSession>> {
            Ok(vec![session("a", Some("%1")), session("b", Some("%3418"))])
        }
    }

    struct SocketAware;

    impl LiveSessions for SocketAware {
        fn live_sessions(&self) -> Result<Vec<LiveSession>> {
            Ok(vec![])
        }

        fn live_session_in_pane_on_socket(
            &self,
            pane: &str,
            socket: Option<&str>,
        ) -> Result<Option<LiveSession>> {
            Ok((pane == "%7" && socket == Some("instant-fixture"))
                .then(|| session("tty-bound", None)))
        }
    }

    struct Listed(Vec<LiveSession>);

    impl LiveSessions for Listed {
        fn live_sessions(&self) -> Result<Vec<LiveSession>> {
            Ok(self.0.clone())
        }
    }

    #[test]
    fn off_tmux_sessions_come_from_every_harness_registry_not_a_binary_list() {
        let at = |harness, id: &str, pid: Option<u32>, pane: Option<&str>, scope| LiveSession {
            harness,
            pid,
            scope,
            ..session(id, pane)
        };
        let omp = Listed(vec![at(
            HarnessId::Omp,
            "omp-off",
            Some(10),
            None,
            LiveSessionScope::Root,
        )]);
        let claude = Listed(vec![
            at(
                HarnessId::Claude,
                "in-pane",
                Some(11),
                Some("%4"),
                LiveSessionScope::Root,
            ),
            at(
                HarnessId::Claude,
                "pane-tty",
                Some(12),
                None,
                LiveSessionScope::Unknown,
            ),
            at(
                HarnessId::Claude,
                "no-terminal",
                Some(13),
                None,
                LiveSessionScope::Root,
            ),
            at(
                HarnessId::Claude,
                "child",
                Some(14),
                None,
                LiveSessionScope::Child,
            ),
            at(
                HarnessId::Claude,
                "no-pid",
                None,
                None,
                LiveSessionScope::Root,
            ),
        ]);
        let panes = std::collections::HashSet::from(["ttys002".to_string()]);
        let mut asked = Vec::new();
        let found = off_tmux_sessions(
            [&omp as &dyn LiveSessions, &claude].into_iter(),
            &panes,
            |pids| {
                asked = pids.to_vec();
                [(10, "ttys023"), (12, "ttys002"), (13, "??")]
                    .into_iter()
                    .map(|(pid, tty)| (pid, tty.to_string()))
                    .collect()
            },
        );
        assert_eq!(
            (
                asked,
                found
                    .iter()
                    .map(|off| (
                        off.session.harness,
                        off.session.session_id.as_str(),
                        off.tty.as_str()
                    ))
                    .collect::<Vec<_>>()
            ),
            (
                vec![10, 12, 13],
                vec![(HarnessId::Omp, "omp-off", "ttys023")]
            )
        );
    }

    #[test]
    fn ps_ttys_answers_the_asked_pids() {
        let own = std::process::id();
        let ttys = ps_ttys(&[own]);
        assert_eq!(ttys.keys().copied().collect::<Vec<_>>(), vec![own]);
    }

    #[test]
    fn socket_aware_pane_lookup_preserves_the_explicit_server() {
        assert_eq!(
            session_from_live_in_pane(&SocketAware, "%7", Some("instant-fixture")),
            Some("tty-bound".into())
        );
        assert_eq!(session_from_live_in_pane(&SocketAware, "%7", None), None);
    }

    #[test]
    fn native_claim_survives_an_unavailable_route_store() {
        assert_eq!(
            session_from_sources(
                Err(anyhow::anyhow!("route store unavailable")),
                [&Two as &dyn LiveSessions].into_iter(),
                "%1",
                None,
            ),
            Some("a".into())
        );
    }

    #[test]
    fn registered_route_requires_its_live_process_and_pane_observation() {
        let dir = tempfile::tempdir().unwrap();
        let store = boop_store::ident::Store::open(dir.path().join("boop.db")).unwrap();
        store
            .record_status(
                "revived-codex",
                1,
                "live",
                Some(i64::from(std::process::id())),
                Some("%1"),
            )
            .unwrap();
        store
            .record_status("stale-omp", 1, "detached", None, None)
            .unwrap();
        let revived = boop_store::bus::route_from_value(&serde_json::json!({
            "kind":"coordinator", "harness":"codex", "tmux":"%1",
            "session_id":"revived-codex"
        }));
        let stale = boop_store::bus::route_from_value(&serde_json::json!({
            "kind":"coordinator", "harness":"omp", "tmux":"%1",
            "session_id":"stale-omp"
        }));

        let registered = live_registered_session(&store, [&stale, &revived].into_iter(), "1");
        assert_eq!(
            session_from_sources(
                registered,
                [&Two as &dyn LiveSessions].into_iter(),
                "%1",
                None,
            ),
            Some("revived-codex".into())
        );
    }

    fn session(id: &str, pane: Option<&str>) -> LiveSession {
        LiveSession {
            harness: HarnessId::Claude,
            session_id: id.into(),
            pid: None,
            cwd: None,
            tmux_pane: pane.map(str::to_string),
            status: LiveStatus::Unknown,
            door: DoorAddress::None,
            observed_ms: 0,
            started_ms: None,
            scope: LiveSessionScope::Unknown,
            parent_session: None,
        }
    }

    #[test]
    fn bound_route_never_selects_another_thread_by_pane() {
        let route = boop_store::bus::route_from_value(&serde_json::json!({
            "kind":"coordinator", "harness":"claude", "tmux":"%1", "session_id":"b"
        }));
        assert_eq!(
            Two.live_session_for_route(&route)
                .unwrap()
                .unwrap()
                .session_id,
            "b"
        );
        let mut stale = route;
        stale.session_id = Some("gone".into());
        assert!(Two.live_session_for_route(&stale).unwrap().is_none());
    }

    /// RECEIPT. A route holds a pane either spelling; both find the session.
    #[test]
    fn a_pane_lookup_ignores_the_percent_prefix() {
        assert_eq!(
            Two.live_session_in_pane("%3418")
                .unwrap()
                .map(|s| s.session_id),
            Some("b".to_string())
        );
        assert_eq!(
            Two.live_session_in_pane("3418")
                .unwrap()
                .map(|s| s.session_id),
            Some("b".to_string())
        );
        assert!(Two.live_session_in_pane("%9").unwrap().is_none());
        assert!(Two.live_session_in_pane("  ").unwrap().is_none());
    }

    /// RECEIPT. The registry writes a full tmux target; the pane is the tail.
    #[test]
    fn a_tmux_target_yields_its_pane() {
        assert_eq!(
            pane_of_target("projects-2:@3418.%3418"),
            Some("%3418".to_string())
        );
        assert_eq!(pane_of_target("projects-2:@3418"), None);
        assert_eq!(pane_of_target(""), None);
    }

    /// RECEIPT. This process is alive; pid 0 is not addressable as a process.
    #[test]
    fn a_live_pid_answers_the_signal_probe() {
        assert!(pid_alive(std::process::id()));
        assert!(!pid_alive(4_000_000));
    }
}
