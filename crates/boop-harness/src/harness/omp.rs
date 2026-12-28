//! The oh-my-pi (`omp`) adapter. omp writes one session file per conversation
//! under `$PI_CODING_AGENT_DIR/sessions` (default `~/.omp/agent/sessions`) in a
//! `<encoded cwd>/<timestamp>_<id>.jsonl` file whose header is the `type ==
//! "session"` line, not line 1.

use std::fs::File;
use std::io::BufRead;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde_json::Value;

use crate::harness::{
    jsonl_files, Capabilities, ControlCapabilities, Harness, HarnessId, Ingested, LanePolicy,
    MailPolicy, OneShotSpec, ReadChunk, SessionRef, SpawnSpec, VariantSupport,
};
use crate::live::{DoorAddress, LiveSession, LiveSessionScope, LiveSessions, LiveStatus};
use boop_store::event::AgentEvent;
use boop_store::ident::{Store, SyncStat, UsageRow};
use boop_store::tail;

pub struct Omp;

/// Build the deterministic loopback recipe for an OMP launch.
///
/// The executable is supplied by the caller so config-only tests can reuse
/// the recipe without requiring an installed `omp` binary.
pub fn mock_tui_launch_with_executable(
    ctx: &super::mock_tui::MockTuiContext<'_>,
    executable: impl Into<String>,
) -> anyhow::Result<super::mock_tui::MockTuiLaunch> {
    use super::mock_tui::{terminal_env, MockTuiReplay};
    let agent_dir = ctx.home.join(".omp").join("agent");
    std::fs::create_dir_all(&agent_dir)?;
    let config = agent_dir.join("models.yml");
    std::fs::write(
        &config,
        [
            "providers:".to_owned(),
            "  llmock:".to_owned(),
            format!("    baseUrl: http://127.0.0.1:{}/openai/v1", ctx.port),
            "    apiKey: test".to_owned(),
            "    api: openai-completions".to_owned(),
            "    models:".to_owned(),
            "      - id: mock-model".to_owned(),
            "        name: Mock Model".to_owned(),
            String::new(),
        ]
        .join("\n"),
    )?;
    let mut env = terminal_env(ctx.home);
    env.push((
        "PI_CODING_AGENT_DIR".into(),
        agent_dir.display().to_string(),
    ));
    // A fresh scratch HOME otherwise opens OMP's interactive provider
    // setup before it reads this recipe's loopback model configuration.
    env.push(("OMP_SKIP_SETUP".into(), "1".into()));
    Ok(super::mock_tui::MockTuiLaunch {
        executable: executable.into(),
        args: vec!["--model".into(), "llmock/mock-model".into()],
        env,
        config_paths: vec![config],
        replay: MockTuiReplay::TypePrompt {
            readiness: "Mock Model",
        },
    })
}

static CAPABILITIES: Capabilities = Capabilities {
    bans_plan_family_models: true,
    lanes: LanePolicy::Allowed,
    variant: VariantSupport::Flag,
    mail: MailPolicy::Keystrokes,
    image_paste_keys: None,
    interrupt_keys: Some("Escape"),
    native_tui_projector: true,
    wrapper_owns_alternate_screen: false,
    native_backend: super::NativeBackendSupport::Unsupported,
    native_settings: super::NativeSettingsSupport::Unsupported("omp has no control plane"),
    // omp's terminal-session record names the exact tmux pane and transcript.
    // It is an identity relation, so the native wrapper never falls back to a
    // cwd/newest-transcript selection for this harness.
    registry_names_processes: true,
};

struct OmpLive;

impl LiveSessions for OmpLive {
    fn live_sessions(&self) -> Result<Vec<LiveSession>> {
        omp_live_sessions_in(&omp_terminal_sessions_dir()?)
    }

    fn live_session_in_pane(&self, pane: &str) -> Result<Option<LiveSession>> {
        self.live_session_in_pane_on_socket(pane, None)
    }

    fn live_session_in_pane_on_socket(
        &self,
        pane: &str,
        socket: Option<&str>,
    ) -> Result<Option<LiveSession>> {
        let pane = pane.trim().trim_start_matches('%');
        if pane.is_empty() {
            return Ok(None);
        }
        let pane_id = match boop_store::tmux::HerdrTarget::parse(pane) {
            Some(_) => pane.to_owned(),
            None => format!("%{pane}"),
        };
        let Some(panes) = boop_store::tmux::mux().list_panes(socket) else {
            return Ok(None);
        };
        let Some(observed) = panes.iter().find(|candidate| candidate.id == pane_id) else {
            return Ok(None);
        };
        let base = omp_terminal_sessions_dir()?;
        omp_live_session_for_pane(&base, &pane_id, Some(&omp_terminal_id(&observed.tty)))
    }
}

static LIVE: OmpLive = OmpLive;

static DOOR: crate::door::omp::OmpDoor = crate::door::omp::OmpDoor;

/// The `--mode` values that run omp without its TUI; a value outside this set
/// (or no `--mode` at all) leaves the interactive frontend in charge. The
/// `acp` subcommand is separate and headless on its own.
const HEADLESS_MODES: [&str; 3] = ["json", "rpc", "rpc-ui"];

impl Harness for Omp {
    fn id(&self) -> HarnessId {
        HarnessId::Omp
    }

    fn capabilities(&self) -> &'static Capabilities {
        &CAPABILITIES
    }

    fn live(&self) -> &dyn LiveSessions {
        &LIVE
    }

    fn door(&self) -> &dyn crate::door::Door {
        &DOOR
    }

    fn matches_model(&self, _name: &str) -> bool {
        false
    }

    /// omp runs its TUI unless the invocation is headless: the `acp`
    /// subcommand as the first argument, a `--print`/`-p` one-shot, or a
    /// `--mode` (or `--mode=`) of `json|rpc|rpc-ui`.
    fn uses_native_tui(&self, args: &[String]) -> bool {
        if args.first().is_some_and(|arg| arg == "acp") {
            return false;
        }
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if arg == "--print" || arg == "-p" {
                return false;
            }
            if arg == "--mode" {
                if let Some(mode) = args.get(index + 1) {
                    if HEADLESS_MODES.contains(&mode.as_str()) {
                        return false;
                    }
                }
            } else if let Some(mode) = arg.strip_prefix("--mode=") {
                if HEADLESS_MODES.contains(&mode) {
                    return false;
                }
            }
            index += 1;
        }
        true
    }

    /// omp's interactive recipe holds open and points its provider config at
    /// the loopback llmock server, so the driver types the prompt.
    fn mock_tui_launch(
        &self,
        ctx: &super::mock_tui::MockTuiContext<'_>,
    ) -> anyhow::Result<super::mock_tui::MockTuiLaunch> {
        let executable = super::mock_tui::resolve_executable("omp", "OMP_BIN")
            .ok_or_else(|| anyhow::anyhow!("no omp executable: set OMP_BIN or put it on PATH"))?;
        mock_tui_launch_with_executable(ctx, executable.display().to_string())
    }

    fn sessions(&self) -> Result<Vec<SessionRef>> {
        sessions_in(&omp_sessions_dir()?)
    }

    fn sessions_for_cwd(&self, cwd: &str) -> Result<Vec<SessionRef>> {
        sessions_for_cwd_in(&omp_sessions_dir()?, cwd)
    }

    fn session_roots(&self) -> Result<Vec<PathBuf>> {
        Ok(vec![omp_sessions_dir()?])
    }

    fn read_from(&self, session: &SessionRef, offset: u64) -> Result<ReadChunk> {
        let mut file = File::open(&session.path)
            .with_context(|| format!("open transcript {}", session.path.display()))?;
        let result = tail::read_complete_lines(&mut file, offset)?;

        let mut events = Vec::new();
        let mut skipped = 0usize;
        for line in &result.lines {
            match parse_line(session, line) {
                Ok(mut decoded) => events.append(&mut decoded),
                Err(_) => skipped += 1,
            }
        }

        Ok(ReadChunk {
            events,
            next_offset: result.next_offset,
            reset: result.reset,
            skipped,
        })
    }

    fn ingest(&self, store: &Store, session: &SessionRef, from: u64) -> Result<Ingested> {
        let mut file = File::open(&session.path)
            .with_context(|| format!("open transcript {}", session.path.display()))?;
        let result = tail::read_complete_lines(&mut file, from)?;
        if result.lines.is_empty() {
            return Ok(Ingested {
                stat: SyncStat::default(),
                next_cursor: from,
            });
        }
        let mut turn = store.begin_walk(&session.session_id)?;
        let mut stat = SyncStat::default();
        for line in &result.lines {
            project_line(store, session, line, &mut turn, &mut stat)?;
        }
        Ok(Ingested {
            stat,
            next_cursor: result.next_offset,
        })
    }

    fn preview_command(&self, spec: &SpawnSpec) -> Option<String> {
        Some(crate::harness::supervisor_command(spec))
    }

    fn spawn(&self, spec: &SpawnSpec) -> Result<SessionRef> {
        let tmux_name = spec
            .tmux
            .clone()
            .unwrap_or_else(|| format!("boop-{}", spec.lane.as_deref().unwrap_or("lane")));
        let cwd = crate::worktree::prepare_spawn_dir(spec)?;
        let command = crate::harness::supervisor_command(spec);
        boop_store::tmux::mux().new_detached_session(
            spec.socket.as_deref(),
            &tmux_name,
            &cwd.display().to_string(),
            &command,
        )?;
        Ok(SessionRef {
            harness: HarnessId::Omp,
            session_id: spec.lane.clone().unwrap_or_default(),
            nickname: spec.lane.clone().unwrap_or_default(),
            path: omp_sessions_dir().unwrap_or_else(|_| cwd.join(".omp-sessions")),
            cwd: Some(cwd.display().to_string()),
            git_branch: spec.branch.clone(),
            modified_ms: boop_acp::channel::now_ms(),
            size: 0,
            tmux: Some(tmux_name),
            tmux_socket: spec.socket.clone(),
            parent: None,
        })
    }

    fn stop(&self, session: &SessionRef) -> Result<()> {
        if let Some(tmux) = &session.tmux {
            if boop_store::tmux::mux().has_session(session.tmux_socket.as_deref(), tmux)? {
                boop_store::tmux::mux().kill_session(session.tmux_socket.as_deref(), tmux)?;
            }
        }
        Ok(())
    }

    fn one_shot(&self, spec: &OneShotSpec) -> Result<String> {
        let mut command = std::process::Command::new("omp");
        command.args(["--print", "--allow-home", "--no-session"]);
        if let Some(model) = spec.model.as_deref().filter(|value| !value.is_empty()) {
            command.args(["--model", model]);
        }
        command.arg(&spec.prompt);
        let output = command.output().context("spawn omp --print")?;
        if !output.status.success() {
            anyhow::bail!(
                "omp --print failed: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
    }

    fn open_channel(
        &self,
        spec: &boop_acp::channel::ChannelSpec,
    ) -> anyhow::Result<Box<dyn boop_acp::channel::LaneChannel>> {
        Ok(Box::new(boop_acp::channel::acp::AcpChannel::open_adapter(
            spec,
            boop_acp::channel::acp::OMP_ADAPTER,
        )?))
    }

    /// `send_midflight` stays false: ACP takes one `session/prompt` per turn.
    fn control_capabilities(&self) -> ControlCapabilities {
        ControlCapabilities {
            send_midflight: false,
            resume: true,
            spawn: true,
            subagent_visible: false,
        }
    }

    fn describe(&self, session: &SessionRef) -> Option<crate::transcript::SessionMeta> {
        let (input_tokens, model, provider, created) = omp_meta(&session.path);
        Some(crate::transcript::SessionMeta {
            id: session.session_id.clone(),
            harness: HarnessId::Omp,
            cwd: session.cwd.clone().unwrap_or_default(),
            source_path: Some(session.path.to_string_lossy().into_owned()),
            title: None,
            model,
            provider,
            input_tokens,
            parent_id: session.parent.clone(),
            parent_kind: None,
            created_at_ms: created,
            last_activity_ms: session.modified_ms,
        })
    }

    fn messages(
        &self,
        session: &SessionRef,
        after_seq: Option<u64>,
    ) -> Vec<crate::transcript::Message> {
        read_omp(&session.path, &session.session_id, after_seq)
    }

    /// Every omp session is a strip row; there is no main/sub-agent split.
    fn lists_session(&self, _session: &SessionRef) -> bool {
        true
    }

    /// omp resumes on the header uuid, which is the session id.
    fn resume_id<'a>(&self, session: &'a SessionRef) -> &'a str {
        &session.session_id
    }

    fn session_by_id(&self, session_id: &str, cwd: Option<&str>) -> Result<Option<SessionRef>> {
        let sessions = match cwd {
            Some(cwd) => self.sessions_for_cwd(cwd)?,
            None => self.sessions()?,
        };
        if let Some(exact) = sessions
            .iter()
            .find(|session| session.session_id == session_id)
        {
            return Ok(Some(exact.clone()));
        }
        let prefixes: Vec<&SessionRef> = sessions
            .iter()
            .filter(|session| session.session_id.starts_with(session_id))
            .collect();
        Ok((prefixes.len() == 1).then(|| prefixes[0].clone()))
    }
}

/// omp's session root: `$PI_CODING_AGENT_DIR` when set, else `~/.omp/agent`,
/// under `sessions`.
fn omp_sessions_dir() -> Result<PathBuf> {
    Ok(omp_agent_dir()?.join("sessions"))
}

fn sessions_for_cwd_in(base: &Path, cwd: &str) -> Result<Vec<SessionRef>> {
    // OMP has used absolute, home-relative, temp-relative and hashed directory
    // names. The transcript header owns cwd across these storage layouts.
    let requested = std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd));
    Ok(sessions_in(base)?
        .into_iter()
        .filter(|session| {
            session.cwd.as_deref().is_some_and(|cwd| {
                std::fs::canonicalize(cwd).unwrap_or_else(|_| PathBuf::from(cwd)) == requested
            })
        })
        .collect())
}

/// omp's agent root, shared by transcript and terminal-session discovery.
pub fn omp_agent_dir() -> Result<PathBuf> {
    Ok(
        match std::env::var_os("PI_CODING_AGENT_DIR").filter(|value| !value.is_empty()) {
            Some(dir) => PathBuf::from(dir),
            None => dirs::home_dir()
                .ok_or_else(|| anyhow::anyhow!("resolve omp agent dir"))?
                .join(".omp")
                .join("agent"),
        },
    )
}

/// The custom-provider name omp resolves an `openrouter/<id>` model through
/// when its requests must land on one upstream: `openrouter-<upstream>`.
pub fn openrouter_upstream_provider(upstream: &str) -> String {
    format!("openrouter-{upstream}")
}

/// Spell `model` through the provider block that pins `upstream`, minting the
/// block in `<agent_dir>/models.yml` when it is missing. Under ACP omp accepts
/// only a `provider/id` it already lists, so a routing pin has to exist as a
/// provider row before the session opens; the CLI's `model@upstream` spelling
/// never reaches the ACP config option. A block already present for the same
/// model id is kept byte-for-byte, so the file is written only on first use.
pub fn pin_openrouter_upstream(agent_dir: &Path, model: &str, upstream: &str) -> Result<String> {
    let Some(model_id) = model.strip_prefix("openrouter/") else {
        anyhow::bail!(
            "upstream `{upstream}` pins an openrouter model; `{model}` is not spelled `openrouter/<id>`"
        )
    };
    if !upstream
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-')
        || upstream.is_empty()
    {
        anyhow::bail!("upstream `{upstream}` is not an openrouter provider slug");
    }
    let provider = openrouter_upstream_provider(upstream);
    let spelling = format!("{provider}/{model_id}");
    let path = agent_dir.join("models.yml");
    let text = match std::fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(error) => return Err(error).with_context(|| format!("read {}", path.display())),
    };
    let mut root: serde_yaml_ng::Value = if text.trim().is_empty() {
        serde_yaml_ng::Value::Mapping(Default::default())
    } else {
        serde_yaml_ng::from_str(&text).with_context(|| format!("parse {}", path.display()))?
    };
    let providers = root
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("{}: top level is not a mapping", path.display()))?
        .entry("providers".into())
        .or_insert_with(|| serde_yaml_ng::Value::Mapping(Default::default()));
    let providers = providers
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("{}: `providers` is not a mapping", path.display()))?;
    let listed = providers
        .get(provider.as_str())
        .and_then(|block| block.get("models"))
        .and_then(|models| models.as_sequence())
        .is_some_and(|models| {
            models
                .iter()
                .any(|row| row.get("id").and_then(|id| id.as_str()) == Some(model_id))
        });
    if listed {
        return Ok(spelling);
    }
    // The key an existing openrouter-* block already resolves, so a mint never
    // asks for a credential the user has not spelled; a bare file falls back to
    // the environment variable omp's own openrouter provider reads.
    let api_key = providers
        .iter()
        .filter(|(name, _)| name.as_str().is_some_and(|n| n.starts_with("openrouter-")))
        .find_map(|(_, block)| block.get("apiKey").cloned())
        .unwrap_or_else(|| "$OPENROUTER_API_KEY".into());
    let row: serde_yaml_ng::Value = serde_yaml_ng::from_str(&format!(
        r#"
id: {model_id}
name: "{model_id} via {upstream}"
reasoning: true
thinking: {{ mode: effort, efforts: [low, high, max], defaultLevel: high }}
input: [text]
supportsTools: true
contextWindow: 1048576
maxTokens: 131072
compat: {{ openRouterRouting: {{ only: [{upstream}], order: [{upstream}] }} }}
"#
    ))?;
    let block = providers
        .entry(provider.clone().into())
        .or_insert_with(|| serde_yaml_ng::Value::Mapping(Default::default()));
    let block = block
        .as_mapping_mut()
        .ok_or_else(|| anyhow::anyhow!("{}: `{provider}` is not a mapping", path.display()))?;
    block
        .entry("baseUrl".into())
        .or_insert_with(|| "https://openrouter.ai/api/v1".into());
    block
        .entry("api".into())
        .or_insert_with(|| "openai-completions".into());
    block.entry("apiKey".into()).or_insert(api_key);
    let models = block
        .entry("models".into())
        .or_insert_with(|| serde_yaml_ng::Value::Sequence(Vec::new()));
    models
        .as_sequence_mut()
        .ok_or_else(|| anyhow::anyhow!("{}: `{provider}.models` is not a list", path.display()))?
        .push(row);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let rendered = serde_yaml_ng::to_string(&root)?;
    std::fs::write(&path, rendered).with_context(|| format!("write {}", path.display()))?;
    Ok(spelling)
}

/// omp writes one exact active-TUI relation per terminal. A tmux record is
/// named `tmux-%<pane>` and contains the launch cwd followed by the active
/// transcript path. The transcript header supplies the active session UUID.
/// `parentSession` is transcript history lineage, not a live TUI parent edge.
fn omp_terminal_sessions_dir() -> Result<PathBuf> {
    Ok(omp_agent_dir()?.join("terminal-sessions"))
}

fn omp_live_sessions_in(base: &Path) -> Result<Vec<LiveSession>> {
    let mut live = Vec::new();
    let entries = match std::fs::read_dir(base) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(live),
        Err(error) => return Err(error).with_context(|| format!("read {}", base.display())),
    };
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if !file_type.is_file() {
            continue;
        }
        let filename = entry.file_name();
        let Some(terminal) = filename.to_str().filter(|name| !name.is_empty()) else {
            continue;
        };
        let pane = terminal
            .strip_prefix("tmux-")
            .filter(|pane| pane.starts_with('%') && pane.len() > 1);
        if let Some(session) = omp_live_session_from_record(&entry.path(), pane) {
            live.push(session);
        }
    }
    live.sort_by(|left, right| {
        left.tmux_pane
            .cmp(&right.tmux_pane)
            .then_with(|| left.session_id.cmp(&right.session_id))
    });
    Ok(live)
}

/// `getTerminalId()` removes `/dev/` and replaces remaining path separators.
/// tmux reports `#{pane_tty}` as `/dev/ttys094` on macOS and `/dev/pts/3` on
/// Linux, while OMP stores `ttys094` and `pts-3` respectively.
fn omp_terminal_id(tty: &str) -> String {
    tty.trim()
        .strip_prefix("/dev/")
        .unwrap_or(tty.trim())
        .replace('/', "-")
}

/// Resolve one OMP breadcrumb selected by a terminal identity. `pane` is
/// supplied by boop's mux observation and is not read from the breadcrumb.
fn omp_live_session_for_terminal(
    base: &Path,
    terminal: &str,
    pane: Option<&str>,
) -> Result<Option<LiveSession>> {
    Ok(omp_live_session_from_record(&base.join(terminal), pane))
}

/// Resolve the exact OMP breadcrumb for a visible pane. OMP uses the tty
/// whenever one exists; the tmux filename is only its documented no-tty
/// fallback. A missing tty breadcrumb therefore cannot borrow a fallback
/// record left by another frontend.
fn omp_live_session_for_pane(
    base: &Path,
    pane: &str,
    tty: Option<&str>,
) -> Result<Option<LiveSession>> {
    match tty.filter(|tty| !tty.is_empty()) {
        Some(tty) => omp_live_session_for_terminal(base, tty, Some(pane)),
        None => omp_live_session_for_terminal(base, &format!("tmux-{pane}"), Some(pane)),
    }
}

fn omp_live_session_from_record(record_path: &Path, pane: Option<&str>) -> Option<LiveSession> {
    let record = std::fs::read_to_string(record_path).ok()?;
    let mut lines = record.lines();
    let cwd = lines.next().filter(|line| !line.is_empty())?;
    let path = PathBuf::from(lines.next().filter(|line| !line.is_empty())?);
    let header = session_header(&path).filter(|header| !header.id.is_empty())?;
    let observed_ms = record_path
        .metadata()
        .ok()
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|modified| modified.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or_else(crate::live::now_ms);
    Some(LiveSession {
        harness: HarnessId::Omp,
        session_id: header.id,
        pid: None,
        cwd: Some(PathBuf::from(cwd)),
        tmux_pane: pane.map(str::to_owned),
        status: LiveStatus::Unknown,
        door: DoorAddress::None,
        observed_ms,
        started_ms: None,
        scope: LiveSessionScope::Root,
        parent_session: None,
    })
}

// ---- omp transcript reader and shaping.

/// The `type == "session"` header's identity fields; the session header is
/// found by type, never by line index (line 1 is a `title` record).
struct OmpHeader {
    id: String,
    cwd: Option<String>,
    parent: Option<String>,
}

fn session_header(path: &Path) -> Option<OmpHeader> {
    for value in crate::transcript::head_values(path) {
        if value.get("type").and_then(Value::as_str) == Some("session") {
            let id = value
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let cwd = value.get("cwd").and_then(Value::as_str).map(str::to_owned);
            let parent = value
                .get("parentSession")
                .and_then(Value::as_str)
                .map(str::to_owned);
            return Some(OmpHeader { id, cwd, parent });
        }
    }
    None
}

/// The session uuid from a `<timestamp>_<uuid>.jsonl` file stem.
fn file_stem_uuid(path: &Path) -> Option<String> {
    let stem = path.file_stem()?.to_str()?;
    stem.split_once('_').map(|(_, uuid)| uuid.to_owned())
}

/// One `SessionRef` per `jsonl` under the sessions root. `session_id` is the
/// header id (falling back to the file-stem uuid), `nickname` the file-stem
/// uuid, `cwd` the header cwd, `parent` the header `parentSession`.
fn sessions_in(base: &Path) -> Result<Vec<SessionRef>> {
    let mut sessions = Vec::new();
    for file in jsonl_files(base)? {
        let Some(header) = session_header(&file.path) else {
            continue;
        };
        let uuid = file_stem_uuid(&file.path).unwrap_or_else(|| header.id.clone());
        let session_id = if header.id.is_empty() {
            uuid.clone()
        } else {
            header.id.clone()
        };
        sessions.push(SessionRef {
            harness: HarnessId::Omp,
            session_id,
            nickname: uuid,
            path: file.path,
            cwd: header.cwd,
            git_branch: None,
            modified_ms: file.modified_ms,
            size: file.size,
            tmux: None,
            tmux_socket: None,
            parent: header.parent,
        });
    }
    sessions.sort_by_key(|session| session.modified_ms);
    Ok(sessions)
}

fn build_event(
    session: &SessionRef,
    line: &tail::CompleteLine,
    value: &Value,
    record_type: &str,
    tool_name: Option<String>,
) -> AgentEvent {
    AgentEvent {
        harness: session.harness.as_str(),
        session_id: session.session_id.clone(),
        ts_ms: value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(boop_store::session::parse_iso_ms)
            .unwrap_or(0),
        uuid: value.get("id").and_then(Value::as_str).map(str::to_owned),
        parent_uuid: value
            .get("parentId")
            .and_then(Value::as_str)
            .map(str::to_owned),
        cwd: session.cwd.clone(),
        git_branch: session.git_branch.clone(),
        record_type: record_type.to_owned(),
        tool_name,
        paths: Vec::new(),
        urls: Vec::new(),
        raw_line_offset: line.start,
    }
}

/// Decode one line into its events. `message` records emit one event each; an
/// assistant message additionally emits one `toolCall` event per tool call.
/// The recognized non-event records (`title`, `session`, `model_change`,
/// `thinking_level_change`, `title_change`, `custom`) and anything not a
/// `message` yield an empty vec. A line that fails to parse as JSON is an
/// error, which the caller counts as skipped.
fn parse_line(session: &SessionRef, line: &tail::CompleteLine) -> Result<Vec<AgentEvent>> {
    let value: Value = serde_json::from_slice(&line.bytes)
        .with_context(|| format!("invalid omp json at byte {}", line.start))?;
    let record_type = value.get("type").and_then(Value::as_str).unwrap_or("");
    if record_type != "message" {
        return Ok(Vec::new());
    }
    let Some(message) = value.get("message") else {
        return Ok(Vec::new());
    };
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("user");
    match role {
        "toolResult" => {
            let name = message
                .get("toolName")
                .and_then(Value::as_str)
                .map(str::to_owned);
            Ok(vec![build_event(session, line, &value, "toolResult", name)])
        }
        "assistant" => {
            let mut events = vec![build_event(session, line, &value, "message", None)];
            if let Some(items) = message.get("content").and_then(Value::as_array) {
                for item in items {
                    if item.get("type").and_then(Value::as_str) == Some("toolCall") {
                        let name = item.get("name").and_then(Value::as_str).map(str::to_owned);
                        events.push(build_event(session, line, &value, "toolCall", name));
                    }
                }
            }
            Ok(events)
        }
        _ => Ok(vec![build_event(session, line, &value, "message", None)]),
    }
}

fn record(stat: &mut SyncStat, inserted: usize) {
    if inserted == 0 {
        stat.dropped += 1;
    } else {
        stat.written += 1;
    }
}

/// The readable text of a message's `content`: a bare string, or the `text`
/// parts of a content array joined with newlines.
fn message_text(message: &Value) -> String {
    match message.get("content") {
        Some(Value::String(text)) => text.clone(),
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                if item.get("type").and_then(Value::as_str) == Some("text") {
                    item.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => String::new(),
    }
}

/// A tool call's readable body: the name, then the arguments verbatim.
fn tool_call_body(name: &str, arguments: Option<&Value>) -> String {
    let input = match arguments {
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
        None => String::new(),
    };
    format!("{name}\n{}", crate::transcript::cap(&input, 2000))
}

/// A tool result's readable body: the `text` parts of its content joined.
fn tool_result_body(content: Option<&Value>) -> String {
    let text = match content {
        Some(Value::Array(items)) => items
            .iter()
            .filter_map(|item| {
                if item.get("type").and_then(Value::as_str) == Some("text") {
                    item.get("text").and_then(Value::as_str)
                } else {
                    None
                }
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Some(Value::String(text)) => text.clone(),
        _ => String::new(),
    };
    if text.is_empty() {
        "tool result (empty)".to_owned()
    } else {
        crate::transcript::cap(&text, 4000)
    }
}

/// Write one `message` line's turns and usage. `turn` is the running ordinal
/// handed out by `begin_walk`; each written turn advances it.
fn project_line(
    store: &Store,
    session: &SessionRef,
    line: &tail::CompleteLine,
    turn: &mut u64,
    stat: &mut SyncStat,
) -> Result<()> {
    let value: Value = match serde_json::from_slice(&line.bytes) {
        Ok(value) => value,
        Err(_) => return Ok(()),
    };
    // `/clear` in omp drops the conversation in place: the session and its
    // transcript file stay and a `reset_boundary` entry marks where the context
    // was dropped. The turns before it are still in the file and still read as
    // history, so the boundary is carried as a session attribute — which is what
    // a reader that means "this conversation" consults — rather than as a turn
    // no role describes. An older boundary never overwrites a newer one: a
    // re-walk of the file from the top replays every one of them.
    if value.get("type").and_then(Value::as_str) == Some("reset_boundary") {
        let ts = value
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(boop_store::session::parse_iso_ms)
            .unwrap_or(0);
        let held = store
            .session_attr(&session.session_id, boop_store::RESET_ATTR_KEY)?
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or(0);
        if ts > held {
            store.set_session_attr(
                &session.session_id,
                boop_store::RESET_ATTR_KEY,
                &ts.to_string(),
                ts,
            )?;
        }
        return Ok(());
    }
    if value.get("type").and_then(Value::as_str) != Some("message") {
        return Ok(());
    }
    let Some(message) = value.get("message") else {
        return Ok(());
    };
    let ts = value
        .get("timestamp")
        .and_then(Value::as_str)
        .and_then(boop_store::session::parse_iso_ms)
        .unwrap_or(0);
    let sid = session.session_id.clone();
    let role = message
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("user");
    match role {
        "user" => {
            let text = message_text(message);
            if !text.is_empty() {
                *turn += 1;
                let inserted =
                    store.write_turn_classified(&sid, *turn, ts, "user", &text, None, "human")?;
                record(stat, inserted);
            }
        }
        "assistant" => {
            let mut prose = Vec::new();
            if let Some(items) = message.get("content").and_then(Value::as_array) {
                for item in items {
                    match item.get("type").and_then(Value::as_str) {
                        Some("text") => {
                            if let Some(text) = item.get("text").and_then(Value::as_str) {
                                prose.push(text.to_owned());
                            }
                        }
                        Some("toolCall") => {
                            let name = item.get("name").and_then(Value::as_str).unwrap_or("tool");
                            *turn += 1;
                            let body = tool_call_body(name, item.get("arguments"));
                            let inserted = store.write_turn_classified(
                                &sid, *turn, ts, "tool", &body, None, "harness",
                            )?;
                            record(stat, inserted);
                            store.write_tool_fact(&sid, *turn, ts, name, item.get("arguments"))?;
                        }
                        _ => {}
                    }
                }
            }
            let text = prose.join("\n");
            if !text.is_empty() {
                *turn += 1;
                let inserted = store.write_turn_classified(
                    &sid,
                    *turn,
                    ts,
                    "assistant",
                    &text,
                    None,
                    "harness",
                )?;
                record(stat, inserted);
            }
            if let Some(usage) = message.get("usage") {
                let model = message
                    .get("model")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown")
                    .to_owned();
                let message_id = format!("{sid}#t{turn}");
                let request_id = value
                    .get("responseId")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let input = usage.get("input").and_then(Value::as_i64).unwrap_or(0);
                let output = usage.get("output").and_then(Value::as_i64).unwrap_or(0);
                let cache_write = usage.get("cacheWrite").and_then(Value::as_i64).unwrap_or(0);
                let cached = usage.get("cacheRead").and_then(Value::as_i64).unwrap_or(0);
                let cost = usage
                    .get("cost")
                    .and_then(|cost| cost.get("total"))
                    .and_then(Value::as_f64);
                let usage_row = UsageRow {
                    ts,
                    message_id: &message_id,
                    request_id,
                    model: &model,
                    service_tier: None,
                    input_tokens: input,
                    output_tokens: output,
                    cache_create_5m_tokens: cache_write,
                    cache_create_1h_tokens: 0,
                    cache_read_tokens: cached,
                    is_sidechain: session.parent.is_some(),
                    cost_usd_recorded: cost,
                };
                let (is_new, changed) = store.write_usage(&sid, *turn, &usage_row)?;
                if changed {
                    if is_new {
                        stat.usage_written += 1;
                    } else {
                        stat.usage_updated += 1;
                    }
                }
            }
        }
        "toolResult" => {
            *turn += 1;
            let body = tool_result_body(message.get("content"));
            let inserted =
                store.write_turn_classified(&sid, *turn, ts, "tool", &body, None, "harness")?;
            record(stat, inserted);
        }
        _ => {}
    }
    Ok(())
}

/// The strip's metadata: input tokens from the last assistant `usage`, model
/// from the last assistant message (falling back to the last `model_change`),
/// provider from the last assistant message, and the session header timestamp
/// as the created time.
fn omp_meta(path: &Path) -> (Option<u64>, Option<String>, Option<String>, u64) {
    let Ok(file) = File::open(path) else {
        return (None, None, None, 0);
    };
    let mut input = None;
    let mut model = None;
    let mut model_change = None;
    let mut provider = None;
    let mut created = 0;
    for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
        let Some(value) = crate::transcript::json(&line) else {
            continue;
        };
        match value.get("type").and_then(Value::as_str) {
            Some("session") => {
                created = value
                    .get("timestamp")
                    .and_then(Value::as_str)
                    .and_then(boop_store::session::parse_iso_ms)
                    .unwrap_or(0);
            }
            Some("model_change") => {
                if let Some(name) = value.get("model").and_then(Value::as_str) {
                    model_change = Some(name.to_owned());
                }
            }
            Some("message") => {
                let Some(message) = value.get("message") else {
                    continue;
                };
                if message.get("role").and_then(Value::as_str) == Some("assistant") {
                    if let Some(name) = message.get("model").and_then(Value::as_str) {
                        model = Some(name.to_owned());
                    }
                    if let Some(name) = message.get("provider").and_then(Value::as_str) {
                        provider = Some(name.to_owned());
                    }
                    if let Some(usage) = message.get("usage") {
                        input = usage.get("input").and_then(Value::as_u64);
                    }
                }
            }
            _ => {}
        }
    }
    (input, model.or(model_change), provider, created)
}

/// Every `message` line as a `Message`, oldest first. `after_seq` returns only
/// newer lines.
fn read_omp(
    path: &Path,
    session_id: &str,
    after_seq: Option<u64>,
) -> Vec<crate::transcript::Message> {
    let Ok(file) = File::open(path) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (seq, line) in std::io::BufReader::new(file).lines().enumerate() {
        let seq = seq as u64;
        if after_seq.is_some_and(|n| seq <= n) {
            continue;
        }
        let Ok(v) = line
            .ok()
            .and_then(|line| serde_json::from_str::<Value>(&line).ok())
            .ok_or(())
        else {
            continue;
        };
        if v.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        let Some(message) = v.get("message") else {
            continue;
        };
        let role = message
            .get("role")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let text = message_text(message);
        if text.trim().is_empty() {
            continue;
        }
        let ts = v
            .get("timestamp")
            .and_then(Value::as_str)
            .and_then(boop_store::session::parse_iso_ms)
            .unwrap_or(0);
        let id = v.get("id").and_then(Value::as_str).unwrap_or("").to_owned();
        out.push(crate::transcript::Message {
            harness: HarnessId::Omp,
            session_id: session_id.to_owned(),
            id,
            seq,
            role,
            subtype: None,
            ts,
            preview: crate::transcript::cap(&text, 180),
            text,
            locator: format!("omp:{}#L{}", path.display(), seq + 1),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cwd_lookup_uses_headers_across_native_directory_layouts_and_aliases() {
        let root = tempfile::tempdir().unwrap();
        let cwd = root.path().join("repo");
        std::fs::create_dir(&cwd).unwrap();
        let alias = root.path().join("alias");
        std::os::unix::fs::symlink(&cwd, &alias).unwrap();
        let sessions = root.path().join("sessions");
        for (directory, id, header_cwd) in [
            ("--absolute-repo--", "absolute", &cwd),
            ("-tmp-repo", "temporary", &alias),
            ("-repo", "home", &cwd),
            ("abs-repo-hash", "hashed", &cwd),
            ("other", "other", &root.path().join("other")),
        ] {
            let dir = sessions.join(directory);
            std::fs::create_dir_all(&dir).unwrap();
            let header = serde_json::json!({"type": "session", "id": id, "cwd": header_cwd});
            std::fs::write(dir.join(format!("{id}.jsonl")), format!("{header}\n")).unwrap();
        }
        for spelling in [&cwd, &alias] {
            let mut ids: Vec<_> = sessions_for_cwd_in(&sessions, spelling.to_str().unwrap())
                .unwrap()
                .into_iter()
                .map(|session| session.session_id)
                .collect();
            ids.sort();
            assert_eq!(ids, ["absolute", "hashed", "home", "temporary"]);
        }
    }

    fn transcript(path: &Path, id: &str, parent: Option<&str>) {
        let mut session = serde_json::json!({
            "type": "session",
            "id": id,
            "cwd": "/fixture",
        });
        if let Some(parent) = parent {
            session["parentSession"] = serde_json::Value::String(parent.to_owned());
        }
        std::fs::write(path, format!("{session}\n")).unwrap();
    }

    #[test]
    fn omp_terminal_records_bind_only_their_exact_tmux_transcript() {
        let root = tempfile::tempdir().unwrap();
        let terminal = root.path().join("terminal-sessions");
        let sessions = root.path().join("sessions");
        std::fs::create_dir_all(&terminal).unwrap();
        std::fs::create_dir_all(&sessions).unwrap();
        let first = sessions.join("first.jsonl");
        let second = sessions.join("second.jsonl");
        transcript(&first, "first", None);
        transcript(
            &second,
            "second",
            Some("/fixture/sessions/previous-session.jsonl"),
        );
        std::fs::write(
            terminal.join("ttys094"),
            format!("/shared\n{}\n", first.display()),
        )
        .unwrap();
        std::fs::write(
            terminal.join("ttys095"),
            format!("/shared\n{}\n", second.display()),
        )
        .unwrap();
        std::fs::write(
            terminal.join("pts-3"),
            format!("/linux\n{}\n", first.display()),
        )
        .unwrap();
        std::fs::write(
            terminal.join("tmux-%41"),
            format!("/other\n{}\n", second.display()),
        )
        .unwrap();
        std::fs::write(terminal.join("ttys096"), "/stale\n/missing.jsonl\n").unwrap();

        let live = omp_live_sessions_in(&terminal).unwrap();
        assert_eq!(
            live.iter()
                .map(|session| {
                    (
                        session.tmux_pane.as_deref(),
                        session.session_id.as_str(),
                        session.parent_session.as_deref(),
                    )
                })
                .collect::<Vec<_>>(),
            vec![
                (None, "first", None),
                (None, "first", None),
                (None, "second", None),
                (Some("%41"), "second", None),
            ]
        );
        assert!(live
            .iter()
            .all(|session| session.scope == LiveSessionScope::Root));
        let second_live = live
            .iter()
            .find(|session| session.session_id == "second")
            .unwrap();
        assert_eq!(
            crate::live::interactive_session_id(second_live, &live),
            "second"
        );

        assert_eq!(
            omp_live_session_for_pane(&terminal, "%41", Some("ttys094"))
                .unwrap()
                .map(|session| (
                    crate::live::interactive_session_id(&session, &live),
                    session.session_id,
                )),
            Some(("first".into(), "first".into()))
        );
        assert_eq!(
            omp_live_session_for_pane(&terminal, "%42", Some("ttys095"))
                .unwrap()
                .map(|session| (session.tmux_pane, session.session_id)),
            Some((Some("%42".into()), "second".into()))
        );
        assert_eq!(
            omp_live_session_for_pane(&terminal, "%43", Some(&omp_terminal_id("/dev/pts/3")))
                .unwrap()
                .map(|session| session.session_id),
            Some("first".into())
        );
        // `%41` has a tmux fallback breadcrumb, but a tty-bearing frontend
        // must not borrow it when its own tty record is missing.
        assert_eq!(
            omp_live_session_for_pane(&terminal, "%41", Some("ttys097")).unwrap(),
            None
        );
        assert_eq!(
            omp_live_session_for_pane(&terminal, "%41", None)
                .unwrap()
                .map(|session| session.session_id),
            Some("second".into())
        );
    }

    fn pin_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("boop-omp-pin-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// RECEIPT (2026-09-16): the r4 dot-paths lane ran on deepinfra because
    /// the preset spelled the provider by hand; a pin names the upstream once.
    #[test]
    fn a_pin_mints_the_provider_block_once_and_spells_the_model_through_it() {
        let dir = pin_dir("mint");
        let first =
            pin_openrouter_upstream(&dir, "openrouter/deepseek/deepseek-v4.1-flash", "deepseek")
                .unwrap();
        assert_eq!(first, "openrouter-deepseek/deepseek/deepseek-v4.1-flash");
        let written = std::fs::read_to_string(dir.join("models.yml")).unwrap();
        let root: serde_yaml_ng::Value = serde_yaml_ng::from_str(&written).unwrap();
        let block = &root["providers"]["openrouter-deepseek"];
        assert_eq!(
            block["baseUrl"].as_str(),
            Some("https://openrouter.ai/api/v1")
        );
        assert_eq!(block["apiKey"].as_str(), Some("$OPENROUTER_API_KEY"));
        let row = &block["models"][0];
        assert_eq!(row["id"].as_str(), Some("deepseek/deepseek-v4.1-flash"));
        assert_eq!(
            row["compat"]["openRouterRouting"]["only"][0].as_str(),
            Some("deepseek")
        );
        let second =
            pin_openrouter_upstream(&dir, "openrouter/deepseek/deepseek-v4.1-flash", "deepseek")
                .unwrap();
        assert_eq!(second, first);
        assert_eq!(
            std::fs::read_to_string(dir.join("models.yml")).unwrap(),
            written,
            "a listed model rewrites nothing"
        );
    }

    /// A hand-written flow-style file with a `!command` secret keeps its
    /// blocks, and the mint copies that secret rather than inventing one.
    #[test]
    fn a_pin_keeps_existing_blocks_and_copies_their_api_key() {
        let dir = pin_dir("keep");
        std::fs::write(
            dir.join("models.yml"),
            "{providers: {openrouter-morph: {baseUrl: https://openrouter.ai/api/v1, api: openai-completions, apiKey: \"!sqlite3 keys.db 'select k'\", models: [{id: deepseek/deepseek-v4.1-flash, name: Morph}]}}}\n",
        )
        .unwrap();
        let spelled =
            pin_openrouter_upstream(&dir, "openrouter/deepseek/deepseek-v4.1-flash", "fireworks")
                .unwrap();
        assert_eq!(spelled, "openrouter-fireworks/deepseek/deepseek-v4.1-flash");
        let root: serde_yaml_ng::Value =
            serde_yaml_ng::from_str(&std::fs::read_to_string(dir.join("models.yml")).unwrap())
                .unwrap();
        assert_eq!(
            root["providers"]["openrouter-morph"]["models"][0]["name"].as_str(),
            Some("Morph")
        );
        assert_eq!(
            root["providers"]["openrouter-fireworks"]["apiKey"].as_str(),
            Some("!sqlite3 keys.db 'select k'")
        );
    }

    #[test]
    fn a_pin_refuses_a_model_not_spelled_through_openrouter() {
        let dir = pin_dir("refuse");
        let error = pin_openrouter_upstream(&dir, "deepseek/deepseek-v4.1-flash", "deepseek")
            .unwrap_err()
            .to_string();
        assert!(error.contains("openrouter/<id>"), "{error}");
        assert!(!dir.join("models.yml").exists());
    }
}
