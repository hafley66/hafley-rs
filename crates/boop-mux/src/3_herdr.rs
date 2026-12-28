//! herdr as a backend. herdr's server owns the panes and answers one JSON
//! line per connection on a unix socket; every read and write here is one such
//! call. No server means no socket, so a machine without herdr pays a stat.
//!
//! herdr ids (`w1:p2`) read as tmux `session:window` targets, so everything
//! outside this file spells them `herdr:w1:p2`, or `herdr@name:w1:p2` for a
//! named herdr session. Pane ids repeat across herdr sessions; the name is what
//! keeps text meant for one server out of the other's pane.
//!
//! herdr picks pane ids, but a lane has to know its address before it spawns.
//! `herdr:=lane` is the pane boop created under that name, kept in a metadata
//! token: renaming the pane, its tab or its workspace leaves the address alone.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use serde_json::{json, Value};

use crate::{
    rows_from_capture, History, LiveSessions, Multiplexer, Pane, PaneHit, Screen, Session,
    TerminalSize, TerminalSnapshot, TerminalTarget,
};

const TIMEOUT: Duration = Duration::from_secs(3);
/// herdr answers at most this many rows per read.
const READ_CAP: u32 = 1000;
/// The metadata token holding the name boop gave a pane, and the longest value
/// herdr keeps whole.
const NAME_TOKEN: &str = "boop_name";
const NAME_CAP: usize = 80;
/// The workspace named panes are created in.
const WORKSPACE: &str = "boop lanes";

/// A herdr pane, tab or workspace, and the herdr session whose server owns it.
/// `session: None` is herdr's default session. An `id` of `=name` is the pane
/// boop created under that name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HerdrTarget {
    pub session: Option<String>,
    pub id: String,
}

impl HerdrTarget {
    /// `None` for anything tmux could own.
    pub fn parse(target: &str) -> Option<HerdrTarget> {
        let rest = target.strip_prefix("herdr")?;
        let (session, id) = match rest.strip_prefix('@') {
            Some(named) => {
                let (name, id) = named.split_once(':')?;
                (valid_session(name).then(|| name.to_owned())?.into(), id)
            }
            None => (None, rest.strip_prefix(':')?),
        };
        if let Some(name) = id.strip_prefix('=') {
            let plain = |c: char| !c.is_whitespace() && !c.is_control() && c != ':';
            return (!name.is_empty() && name.chars().all(plain)).then(|| HerdrTarget {
                session,
                id: id.to_owned(),
            });
        }
        let mut parts = id.split(':');
        let word = |part: &str| part.len() > 1 && part.chars().all(|c| c.is_ascii_alphanumeric());
        let workspace = parts.next()?;
        let inner = parts.next();
        let shaped = workspace.starts_with('w')
            && word(workspace)
            && inner.map_or(true, |inner| inner.starts_with(['p', 't']) && word(inner))
            && parts.next().is_none();
        shaped.then(|| HerdrTarget {
            session,
            id: id.to_owned(),
        })
    }

    fn name(&self) -> Option<&str> {
        self.id.strip_prefix('=')
    }

    fn is_pane(&self) -> bool {
        self.name().is_some()
            || self
                .id
                .split_once(':')
                .is_some_and(|(_, inner)| inner.starts_with('p'))
    }
}

impl std::fmt::Display for HerdrTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match &self.session {
            Some(session) => write!(f, "herdr@{session}:{}", self.id),
            None => write!(f, "herdr:{}", self.id),
        }
    }
}

/// herdr's own rule, minus dots: a name is one path component and one target field.
fn valid_session(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
}

fn config_dir() -> Option<PathBuf> {
    match std::env::var_os("XDG_CONFIG_HOME") {
        Some(dir) => Some(PathBuf::from(dir).join("herdr")),
        None => Some(PathBuf::from(std::env::var_os("HOME")?).join(".config/herdr")),
    }
}

fn socket_path(session: Option<&str>) -> Option<PathBuf> {
    let base = config_dir()?;
    Some(match session {
        Some(name) => base.join("sessions").join(name).join("herdr.sock"),
        None => base.join("herdr.sock"),
    })
}

/// The herdr session a socket path belongs to; outer `None` for a socket that
/// sits outside herdr's own layout, which no target can name.
fn session_of_socket(path: &Path) -> Option<Option<String>> {
    if socket_path(None).as_deref() == Some(path) {
        return Some(None);
    }
    let name = path.parent()?.file_name()?.to_str()?;
    (socket_path(Some(name)).as_deref() == Some(path) && valid_session(name))
        .then(|| Some(name.to_owned()))
}

/// Every herdr session with a socket on disk. A stopped server's socket
/// refuses the connection and drops out at the first call.
fn sessions_on_disk() -> Vec<Option<String>> {
    let named = config_dir()
        .and_then(|dir| std::fs::read_dir(dir.join("sessions")).ok())
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| valid_session(name))
        .map(Some);
    std::iter::once(None)
        .chain(named)
        .filter(|session| socket_path(session.as_deref()).is_some_and(|path| path.exists()))
        .collect()
}

/// Where a pane created as `name` lives: `host` is `tmux`, `herdr`, or
/// `herdr@session` for a named herdr session.
pub fn target_on(host: &str, name: &str) -> Result<String> {
    if host == "tmux" || HerdrTarget::parse(name).is_some() {
        return Ok(name.to_owned());
    }
    let target = format!("{host}:={name}");
    HerdrTarget::parse(&target)
        .map(|_| target)
        .with_context(|| format!("no multiplexer `{host}`; use tmux, herdr or herdr@<session>"))
}

/// Start the server when none answers. It outlives this process.
fn ensure_server(session: Option<&str>) -> Result<()> {
    if call(session, "ping", json!({})).is_ok() {
        return Ok(());
    }
    use std::os::unix::process::CommandExt;
    let mut command = Command::new("herdr");
    if let Some(session) = session {
        command.args(["--session", session]);
    }
    command
        .arg("server")
        .env_remove("HERDR_SOCKET_PATH")
        .env_remove("HERDR_SESSION")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    let mut child = command.spawn().context("start the herdr server")?;
    std::thread::spawn(move || child.wait());
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while let Err(error) = call(session, "ping", json!({})) {
        anyhow::ensure!(
            std::time::Instant::now() < deadline,
            "herdr server did not start: {error}"
        );
        std::thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

fn call(session: Option<&str>, method: &str, params: Value) -> Result<Value> {
    let path = socket_path(session).context("no HOME to find the herdr socket under")?;
    let mut stream = UnixStream::connect(&path)
        .with_context(|| format!("herdr server is not running at {}", path.display()))?;
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut request = json!({ "id": "boop", "method": method, "params": params }).to_string();
    request.push('\n');
    stream.write_all(request.as_bytes())?;
    let mut line = String::new();
    BufReader::new(stream)
        .read_line(&mut line)
        .with_context(|| format!("herdr {method}"))?;
    let mut answer: Value =
        serde_json::from_str(&line).with_context(|| format!("herdr {method} answer"))?;
    if let Some(error) = answer.get("error") {
        bail!(
            "herdr {method}: {}",
            error["message"].as_str().unwrap_or("unknown error")
        );
    }
    Ok(answer["result"].take())
}

fn text(value: &Value) -> String {
    value.as_str().unwrap_or_default().to_owned()
}

/// What herdr knows about one pane beyond the tmux-shaped `Pane` fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HerdrPane {
    pub target: HerdrTarget,
    /// The id `herdr terminal attach` takes.
    pub terminal_id: String,
    pub workspace_label: String,
    pub tab_label: String,
    /// The name boop created the pane under, empty for every other pane.
    pub name: String,
    /// The name a person gave the pane, empty when nobody has.
    pub label: String,
    /// The title the program in the pane last announced.
    pub title: String,
    pub cwd: String,
    /// herdr's name for the agent in the pane, empty when it sees none.
    pub agent: String,
    /// `idle`, `working`, `blocked`, `done` or `unknown`.
    pub agent_status: String,
    /// The agent's own conversation id, empty when no integration reported one.
    pub agent_session: String,
    pub focused: bool,
}

impl HerdrPane {
    /// The address a listing calls this pane's session: its boop name, else its id.
    pub fn session_name(&self) -> String {
        let mut target = self.target.clone();
        if !self.name.is_empty() {
            target.id = format!("={}", self.name);
        }
        target.to_string()
    }

    fn answers_to(&self, target: &HerdrTarget) -> bool {
        self.target.session == target.session
            && match target.name() {
                Some(name) => self.name == name,
                None => {
                    self.target.id == target.id
                        || self.target.id.split(':').next() == Some(target.id.as_str())
                }
            }
    }
}

/// Every pane of every running herdr server.
pub fn herdr_panes() -> Vec<HerdrPane> {
    sessions_on_disk()
        .into_iter()
        .filter_map(|session| panes_of(session).ok())
        .flatten()
        .collect()
}

/// The panes of one herdr session. A server that is not running has none; one
/// that does not answer is an error.
fn panes_of(session: Option<String>) -> Result<Vec<HerdrPane>> {
    let path = socket_path(session.as_deref()).context("no HOME to find the herdr socket under")?;
    if UnixStream::connect(&path).is_err_and(|error| {
        matches!(
            error.kind(),
            std::io::ErrorKind::NotFound | std::io::ErrorKind::ConnectionRefused
        )
    }) {
        return Ok(Vec::new());
    }
    let answer = call(session.as_deref(), "session.snapshot", json!({}))?;
    Ok(parse_snapshot(&answer["snapshot"], session))
}

fn parse_snapshot(snapshot: &Value, session: Option<String>) -> Vec<HerdrPane> {
    let label = |list: &str, key: &str, id: &Value| {
        snapshot[list]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| &row[key] == id))
            .map(|row| text(&row["label"]))
            .unwrap_or_default()
    };
    snapshot["panes"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|pane| HerdrPane {
            target: HerdrTarget {
                session: session.clone(),
                id: text(&pane["pane_id"]),
            },
            terminal_id: text(&pane["terminal_id"]),
            workspace_label: label("workspaces", "workspace_id", &pane["workspace_id"]),
            tab_label: label("tabs", "tab_id", &pane["tab_id"]),
            name: text(&pane["tokens"][NAME_TOKEN]),
            label: text(&pane["label"]),
            title: text(&pane["terminal_title_stripped"]),
            cwd: text(pane.get("foreground_cwd").unwrap_or(&pane["cwd"])),
            agent: text(&pane["agent"]),
            agent_status: text(&pane["agent_status"]),
            agent_session: conversation_id(&pane["agent_session"]),
            focused: pane["focused"] == true,
        })
        .collect()
}

/// An integration names the conversation by id, or by a transcript path whose
/// file name ends in it: `<timestamp>_<id>.jsonl`.
fn conversation_id(session: &Value) -> String {
    let value = session["value"].as_str().unwrap_or_default();
    if session["kind"] != "path" {
        return value.to_owned();
    }
    let stem = Path::new(value)
        .file_stem()
        .and_then(|stem| stem.to_str())
        .unwrap_or_default();
    stem.rsplit('_').next().unwrap_or_default().to_owned()
}

/// The pane's root process and the name of what runs in its foreground.
fn process(target: &HerdrTarget) -> Option<(u32, String)> {
    let answer = call(
        target.session.as_deref(),
        "pane.process_info",
        json!({ "pane_id": target.id }),
    )
    .ok()?;
    let info = &answer["process_info"];
    let group = &info["foreground_process_group_id"];
    let processes = info["foreground_processes"].as_array();
    let command = processes
        .and_then(|list| {
            list.iter()
                .find(|one| &one["pid"] == group)
                .or(list.first())
        })
        .map(|one| text(&one["name"]))
        .unwrap_or_default();
    Some((info["shell_pid"].as_u64()? as u32, command))
}

/// herdr leaves `tty` out on macOS, so the kernel's process table names it.
fn ttys(pids: &[u32]) -> std::collections::HashMap<u32, String> {
    if pids.is_empty() {
        return Default::default();
    }
    let list = pids
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let Ok(output) = Command::new("ps")
        .args(["-o", "pid=,tty=", "-p", &list])
        .output()
    else {
        return Default::default();
    };
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let (pid, tty) = line.trim().split_once(char::is_whitespace)?;
            Some((pid.parse().ok()?, tty.trim().to_owned()))
        })
        .collect()
}

/// The size of the pty itself. herdr's layout rect is the size its own UI draws
/// the pane at, which a direct attach overrides.
fn tty_size(tty: &str) -> Option<TerminalSize> {
    use rustix::fs::{open, Mode, OFlags};
    let path = Path::new("/dev").join(tty);
    let fd = open(
        path,
        OFlags::RDONLY | OFlags::NOCTTY | OFlags::NONBLOCK,
        Mode::empty(),
    )
    .ok()?;
    let size = rustix::termios::tcgetwinsize(fd).ok()?;
    (size.ws_col > 0 && size.ws_row > 0).then_some(TerminalSize {
        columns: size.ws_col,
        rows: size.ws_row,
    })
}

/// Run `command` as the root process of the tab at `place`; the pane's id.
fn apply_command(
    session: Option<&str>,
    place: Value,
    label: &str,
    cwd: &str,
    command: &str,
) -> Result<String> {
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_owned());
    let mut params = json!({
        "tab_label": label,
        "root": { "type": "pane", "cwd": cwd, "command": [shell, "-c", command] },
    });
    for (key, value) in place.as_object().into_iter().flatten() {
        params[key] = value.clone();
    }
    let answer = call(session, "layout.apply", params)?;
    let id = text(&answer["layout"]["focused_pane_id"]);
    anyhow::ensure!(!id.is_empty(), "herdr layout.apply named no pane");
    Ok(id)
}

/// tmux key names as herdr spells them: `C-u` is `ctrl+u`, `BSpace` is `backspace`.
fn herdr_key(key: &str) -> String {
    let mut rest = key;
    let mut out = String::new();
    while let Some((prefix, tail)) = rest.split_once('-').filter(|(_, tail)| !tail.is_empty()) {
        out.push_str(match prefix {
            "C" => "ctrl+",
            "M" => "alt+",
            "S" => "shift+",
            _ => break,
        });
        rest = tail;
    }
    out.push_str(match rest {
        "BSpace" => "backspace",
        "BTab" => "shift+tab",
        "Escape" => "esc",
        "Space" => "space",
        "+" => "plus",
        other => other,
    });
    out
}

pub struct Herdr;

impl Herdr {
    /// The command that shows one pane, without herdr's own UI around it, in
    /// the terminal it runs in. A client already attached there is replaced.
    pub fn attach_argv(&self, target: &str) -> Result<Vec<String>> {
        let target = self.target(target)?;
        let terminal = text(&self.pane(&target)?["terminal_id"]);
        let session = target.session.iter().flat_map(|name| ["--session", name]);
        Ok(std::iter::once("herdr")
            .chain(session)
            .chain(["terminal", "attach", &terminal, "--takeover"])
            .map(str::to_owned)
            .collect())
    }

    /// Name a pane; an empty name takes the old one off.
    pub fn rename(&self, target: &str, label: &str) -> Result<()> {
        let target = self.target(target)?;
        let label = (!label.is_empty()).then_some(label);
        let params = json!({ "pane_id": target.id, "label": label });
        call(target.session.as_deref(), "pane.rename", params).map(drop)
    }

    /// The target as herdr spells it; a boop name becomes its pane's id.
    fn target(&self, target: &str) -> Result<HerdrTarget> {
        let parsed = self.spelled(target)?;
        if parsed.name().is_none() {
            return Ok(parsed);
        }
        panes_of(parsed.session.clone())?
            .into_iter()
            .find(|pane| pane.answers_to(&parsed))
            .map(|pane| pane.target)
            .with_context(|| format!("no herdr pane named {target}"))
    }

    fn spelled(&self, target: &str) -> Result<HerdrTarget> {
        HerdrTarget::parse(target).with_context(|| format!("{target} is not a herdr target"))
    }

    fn pane(&self, target: &HerdrTarget) -> Result<Value> {
        call(
            target.session.as_deref(),
            "pane.get",
            json!({ "pane_id": target.id }),
        )
        .map(|mut answer| answer["pane"].take())
    }

    fn read(&self, target: &HerdrTarget, source: &str, lines: Option<u32>) -> Result<String> {
        let mut params = json!({ "pane_id": target.id, "source": source });
        if let Some(lines) = lines {
            params["lines"] = json!(lines.min(READ_CAP));
        }
        call(target.session.as_deref(), "pane.read", params)
            .map(|answer| text(&answer["read"]["text"]))
    }
}

impl Multiplexer for Herdr {
    fn caller_pane(&self) -> Option<String> {
        let id = std::env::var("HERDR_PANE_ID").ok()?;
        let session = match std::env::var_os("HERDR_SOCKET_PATH") {
            Some(path) => session_of_socket(Path::new(&path))?,
            None => None,
        };
        let target = HerdrTarget { session, id }.to_string();
        HerdrTarget::parse(&target).map(|_| target)
    }

    fn current_pane(&self, _socket: Option<&str>) -> Option<String> {
        self.caller_pane()
    }

    /// A herdr pane is attached on its own, so it is its own session.
    fn session_of_pane(&self, socket: Option<&str>, pane: &str) -> Option<String> {
        self.pane_id(socket, pane)
    }

    fn pane_id(&self, _socket: Option<&str>, target: &str) -> Option<String> {
        let target = self.target(target).ok().filter(HerdrTarget::is_pane)?;
        self.pane(&target).ok()?;
        Some(target.to_string())
    }

    fn pane_pid(&self, _socket: Option<&str>, target: &str) -> Option<u32> {
        process(&self.target(target).ok()?).map(|(pid, _)| pid)
    }

    fn pane_pids(&self, socket: Option<&str>) -> Option<std::collections::BTreeMap<String, u32>> {
        Some(
            self.list_panes(socket)?
                .into_iter()
                .filter_map(|pane| Some([(pane.id, pane.pid?), (pane.session, pane.pid?)]))
                .flatten()
                .collect(),
        )
    }

    fn live_sessions(&self, _socket: Option<&str>) -> Option<LiveSessions> {
        let names = herdr_panes()
            .iter()
            .flat_map(|pane| [pane.target.to_string(), pane.session_name()])
            .collect();
        Some(LiveSessions { names })
    }

    fn list_panes(&self, _socket: Option<&str>) -> Option<Vec<Pane>> {
        let rows: Vec<_> = herdr_panes()
            .into_iter()
            .map(|pane| (process(&pane.target), pane))
            .collect();
        let pids: Vec<u32> = rows
            .iter()
            .filter_map(|(found, _)| Some(found.as_ref()?.0))
            .collect();
        let mut ttys = ttys(&pids);
        Some(
            rows.into_iter()
                .map(|(found, pane)| {
                    let id = pane.target.to_string();
                    let (pid, command) = found.unzip();
                    Pane {
                        session: pane.session_name(),
                        target: id.clone(),
                        id,
                        tty: pid.and_then(|pid| ttys.remove(&pid)).unwrap_or_default(),
                        pid,
                        current_path: pane.cwd,
                        current_command: command.unwrap_or_default(),
                    }
                })
                .collect(),
        )
    }

    fn live_sessions_detailed(&self, socket: Option<&str>) -> Option<Vec<Session>> {
        Some(
            self.list_panes(socket)?
                .into_iter()
                .map(|pane| Session {
                    name: pane.session.clone(),
                    windows: 1,
                    attached: false,
                    activity: 0,
                    created: 0,
                    panes: vec![pane],
                })
                .collect(),
        )
    }

    fn attach_session(
        &self,
        _socket: Option<&str>,
        target: &str,
    ) -> Result<std::process::ExitStatus> {
        let argv = self.attach_argv(target)?;
        Command::new(&argv[0])
            .args(&argv[1..])
            .status()
            .context("run herdr terminal attach")
    }

    fn has_session(&self, _socket: Option<&str>, session: &str) -> Result<bool> {
        let target = self.spelled(session)?;
        let panes = panes_of(target.session.clone())?;
        Ok(panes.iter().any(|pane| pane.answers_to(&target)))
    }

    fn kill_session(&self, _socket: Option<&str>, session: &str) -> Result<()> {
        let target = self.target(session)?;
        anyhow::ensure!(target.is_pane(), "{session} is not one herdr pane");
        call(
            target.session.as_deref(),
            "pane.close",
            json!({ "pane_id": target.id }),
        )
        .map(drop)
    }

    fn target_alive(&self, socket: Option<&str>, target: &str) -> bool {
        self.has_session(socket, target).unwrap_or(false)
    }

    fn capture_pane(
        &self,
        _socket: Option<&str>,
        target: &str,
        lines: Option<u32>,
    ) -> Result<String> {
        let target = self.target(target)?;
        let Some(above) = lines else {
            return self.read(&target, "visible", None);
        };
        let scroll = &self.pane(&target)?["scroll"];
        let held = scroll["max_offset_from_bottom"].as_u64().unwrap_or(0) as u32;
        // With no history held, asking for more makes herdr wheel-scroll an
        // idle agent's full-screen UI to collect it.
        if held == 0 {
            return self.read(&target, "visible", None);
        }
        let rows = scroll["viewport_rows"].as_u64().unwrap_or(0) as u32;
        self.read(&target, "recent", Some(rows + above.min(held)))
    }

    fn pane_snapshot(
        &self,
        _socket: Option<&str>,
        target: &str,
        above: u32,
    ) -> Option<TerminalSnapshot> {
        let target = self.target(target).ok()?;
        let pane = self.pane(&target).ok()?;
        let (pid, _) = process(&target)?;
        let size = tty_size(ttys(&[pid]).get(&pid)?)?;
        let count = |key: &str| pane["scroll"][key].as_u64().unwrap_or(0) as u32;
        let held = count("max_offset_from_bottom");
        let scroll = count("offset_from_bottom");
        let depth = above
            .saturating_add(scroll)
            .min(held)
            .min(READ_CAP.saturating_sub(size.rows.into()));
        let total = u32::from(size.rows) + depth;
        let physical = self.read(&target, "recent", Some(total)).ok()?;
        let joined = self.read(&target, "recent_unwrapped", Some(total)).ok()?;
        let grid = TerminalSize {
            rows: total as u16,
            ..size
        };
        let mut rows = rows_from_capture(&physical, &joined, grid);
        // herdr 0.8.0 also joins rows that ended short of the edge, which no
        // terminal wrap can produce. A wide glyph may leave one cell over.
        for index in 1..rows.len() {
            let above = unicode_width::UnicodeWidthStr::width(rows[index - 1].text.as_str());
            rows[index].wraps_previous &= above + 1 >= usize::from(size.columns);
        }
        Some(TerminalSnapshot {
            target: TerminalTarget {
                host: "herdr".to_owned(),
                terminal: target.to_string(),
                incarnation: pid.into(),
            },
            generation: 0,
            size,
            screen: Screen::Primary,
            history: match held {
                0 => History::Unavailable,
                rows => History::Retained {
                    rows: rows.min(READ_CAP),
                    capacity: READ_CAP,
                },
            },
            cursor: None,
            scroll,
            rows,
        })
    }

    /// The target is one pane shown alone, so a client cell is a pane cell.
    fn pane_at(&self, _socket: Option<&str>, session: &str, col: u16, row: u16) -> Option<PaneHit> {
        let target = self.target(session).ok()?;
        let pane = self.pane(&target).ok()?;
        Some(PaneHit {
            pane: target.to_string(),
            pane_current_path: text(pane.get("foreground_cwd").unwrap_or(&pane["cwd"])).into(),
            pane_col: col,
            pane_row: row,
        })
    }

    /// A tab in boop's own workspace, reachable as `name` from here on. The
    /// herdr server is started if it is not running.
    fn new_detached_session(
        &self,
        socket: Option<&str>,
        name: &str,
        cwd: &str,
        command: &str,
    ) -> Result<()> {
        let target = self.spelled(name)?;
        let label = target
            .name()
            .with_context(|| format!("herdr picks its own pane ids, so it cannot create {name}"))?;
        anyhow::ensure!(
            label.len() <= NAME_CAP,
            "{label} is over herdr's {NAME_CAP} bytes"
        );
        let session = target.session.as_deref();
        ensure_server(session)?;
        anyhow::ensure!(
            !self.has_session(socket, name)?,
            "duplicate session: {name}"
        );
        let snapshot = call(session, "session.snapshot", json!({}))?;
        let workspace = snapshot["snapshot"]["workspaces"]
            .as_array()
            .and_then(|rows| rows.iter().find(|row| row["label"] == WORKSPACE))
            .map(|row| text(&row["workspace_id"]));
        // A new workspace comes with a shell; the first lane takes its tab.
        let place = match workspace {
            Some(id) => json!({ "workspace_id": id }),
            None => {
                let made = call(
                    session,
                    "workspace.create",
                    json!({ "label": WORKSPACE, "cwd": cwd }),
                )?;
                json!({ "tab_id": made["tab"]["tab_id"] })
            }
        };
        let id = apply_command(session, place, label, cwd, command)?;
        call(
            session,
            "pane.report_metadata",
            json!({ "pane_id": id, "source": "boop", "tokens": { NAME_TOKEN: label } }),
        )
        .with_context(|| format!("{name} ended before it could be named"))
        .map(drop)
    }

    fn new_bare_session(&self, socket: Option<&str>, name: &str) -> Result<()> {
        self.new_detached_session(socket, name, "", "")
    }

    /// A tab in the workspace `session` names, running `command` as its root
    /// process. The pane closes when the command exits.
    fn new_window(
        &self,
        _socket: Option<&str>,
        session: &str,
        name: &str,
        cwd: &str,
        command: &str,
    ) -> Result<String> {
        let target = self.target(session)?;
        let workspace = target.id.split(':').next().unwrap_or_default();
        let place = json!({ "workspace_id": workspace });
        let id = apply_command(target.session.as_deref(), place, name, cwd, command)?;
        Ok(HerdrTarget {
            session: target.session,
            id,
        }
        .to_string())
    }

    fn swap_windows(&self, _socket: Option<&str>, source: &str, destination: &str) -> Result<()> {
        bail!("herdr tabs have no index to swap {source} and {destination} by")
    }

    fn kill_window(&self, socket: Option<&str>, target: &str) -> Result<()> {
        self.kill_session(socket, target)
    }

    fn send_key_named(&self, _socket: Option<&str>, pane: &str, key: &str) -> Result<()> {
        let target = self.target(pane)?;
        let params = json!({ "pane_id": target.id, "keys": [herdr_key(key)] });
        call(target.session.as_deref(), "pane.send_keys", params).map(drop)
    }

    /// herdr brackets the paste when the program in the pane asked for it.
    fn send_text(&self, _socket: Option<&str>, pane: &str, body: &str) -> Result<()> {
        let target = self.target(pane)?;
        let params = json!({ "pane_id": target.id, "text": body, "keys": [] });
        call(target.session.as_deref(), "pane.send_input", params).map(drop)
    }

    fn send_keys_literal(&self, _socket: Option<&str>, pane: &str, body: &str) -> Result<()> {
        let target = self.target(pane)?;
        let params = json!({ "pane_id": target.id, "text": body });
        call(target.session.as_deref(), "pane.send_text", params).map(drop)
    }
}

#[cfg(test)]
#[path = "3_herdr_test.rs"]
mod tests;
