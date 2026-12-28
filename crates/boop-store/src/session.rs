//! The transcript session types the store and every harness adapter share:
//! what one session on disk is, what the store already knows about it, and
//! what one ingest pass wrote.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use crate::bus::RouteKind;
use crate::event::AgentEvent;
use crate::harness_id::HarnessId;

/// One prompt run to completion, reply text returned. The harness owns the
/// command spelling; no caller learns which binary ran.
pub struct OneShotSpec {
    /// The model in the harness's own flag spelling; `None` lets the harness
    /// default, and a harness with no default refuses.
    pub model: Option<String>,
    pub prompt: String,
}

/// What one ingest pass wrote, plus where the next pass resumes.
pub struct Ingested {
    pub stat: crate::ident::SyncStat,
    pub next_cursor: u64,
}

/// One transcript on disk that belongs to a harness.
#[derive(Clone, Debug)]
pub struct SessionRef {
    pub harness: HarnessId,
    /// Unique across every transcript the harness can see; a file stem is not
    /// (52 of 1318 claude stems name two different subagents).
    pub session_id: String,
    /// The short name a human types; unique only by luck.
    pub nickname: String,
    pub path: PathBuf,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    /// Last modified time in milliseconds since the epoch.
    pub modified_ms: u64,
    /// Forward-read cursor: file bytes for transcript files, adapter-defined
    /// monotonic position for database-backed transcripts.
    pub size: u64,
    /// The tmux session that runs this harness (a transport handle the
    /// control facet targets); `None` when there is no live pane.
    pub tmux: Option<String>,
    /// The tmux socket the session lives on (throwaway sockets in tests).
    pub tmux_socket: Option<String>,
    /// The session id that spawned this one, when the harness records it.
    pub parent: Option<String>,
}

/// Session metadata retained by the store for a transcript path it has
/// already projected. Adapters update file size and mtime from the filesystem.
#[derive(Clone, Debug)]
pub struct KnownSession {
    pub harness: String,
    pub session_id: String,
    pub nickname: String,
    pub cwd: Option<String>,
    pub git_branch: Option<String>,
    pub parent: Option<String>,
    pub cursor: u64,
    pub modified_ms: u64,
    /// Adapter projection contract already applied to this cursor. A higher
    /// harness version schedules one bounded migration pass for the session.
    pub projection_version: u32,
}

/// Persisted transcript metadata grouped by source path. File-backed
/// harnesses normally have one session per path; database-backed harnesses can
/// retain many session cursors in one file without collapsing them.
#[derive(Default)]
pub struct KnownSessions {
    by_path: HashMap<PathBuf, Vec<KnownSession>>,
    paths_by_harness_session: HashMap<String, HashMap<String, Vec<PathBuf>>>,
}

impl KnownSessions {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, path: PathBuf, session: KnownSession) {
        let paths = self
            .paths_by_harness_session
            .entry(session.harness.clone())
            .or_default()
            .entry(session.session_id.clone())
            .or_default();
        if !paths.contains(&path) {
            paths.push(path.clone());
        }
        let sessions = self.by_path.entry(path).or_default();
        if let Some(current) = sessions.iter_mut().find(|current| {
            current.harness == session.harness && current.session_id == session.session_id
        }) {
            *current = session;
        } else {
            sessions.push(session);
        }
    }

    pub fn upsert_ref(&mut self, session: &SessionRef, cursor: u64, projection_version: u32) {
        let known = KnownSession {
            harness: session.harness.as_str().to_owned(),
            session_id: session.session_id.clone(),
            nickname: session.nickname.clone(),
            cwd: session.cwd.clone(),
            git_branch: session.git_branch.clone(),
            parent: session.parent.clone(),
            cursor,
            modified_ms: session.modified_ms,
            projection_version,
        };
        self.insert(session.path.clone(), known);
    }

    pub fn get(&self, path: &Path) -> Option<&KnownSession> {
        let sessions = self.by_path.get(path)?;
        (sessions.len() == 1).then(|| &sessions[0])
    }

    pub fn get_session(&self, path: &Path, session_id: &str) -> Option<&KnownSession> {
        self.by_path
            .get(path)?
            .iter()
            .find(|session| session.session_id == session_id)
    }

    /// The stored source path and metadata for one harness session. Session ids
    /// are only interpreted inside their harness namespace. When a copied
    /// transcript gives one session id multiple paths, the newest source wins
    /// this session-only lookup while path-qualified lookups retain every row.
    pub fn find(&self, harness: &str, session_id: &str) -> Option<(&Path, &KnownSession)> {
        self.paths_by_harness_session
            .get(harness)?
            .get(session_id)?
            .iter()
            .filter_map(|path| {
                let session = self.by_path.get(path)?.iter().find(|session| {
                    session.harness == harness && session.session_id == session_id
                })?;
                Some((path.as_path(), session))
            })
            .max_by_key(|(_, session)| session.modified_ms)
    }

    /// How many transcript paths this store already knows; a caller measuring
    /// a sync pass reports it beside the pass's own wall.
    pub fn len(&self) -> usize {
        self.paths_by_harness_session
            .values()
            .flat_map(HashMap::values)
            .map(Vec::len)
            .sum()
    }

    pub fn is_empty(&self) -> bool {
        self.paths_by_harness_session.is_empty()
    }
}

/// The decoded events from one forward read, plus where to resume.
#[derive(Clone, Debug)]
pub struct ReadChunk {
    pub events: Vec<AgentEvent>,
    pub next_offset: u64,
    /// True when the file was shorter than the requested offset (truncated or
    /// rotated); the read restarted from byte 0.
    pub reset: bool,
    /// Lines skipped because they failed to parse as JSON.
    pub skipped: usize,
}

/// What a harness can do, for the control facet. A capability is `true` only
/// when a test exercises it.
#[derive(Clone, Copy, Debug, Default)]
pub struct ControlCapabilities {
    pub send_midflight: bool,
    pub resume: bool,
    pub spawn: bool,
    pub subagent_visible: bool,
}

/// The result of sending text to a live session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendOutcome {
    Injected,
    QueuedForNextSpawn,
    Unsupported,
}

/// What a spawn should create.
#[derive(Clone, Debug)]
pub struct SpawnSpec {
    /// Route kind and identity fields share this one persisted spawn shape.
    pub kind: RouteKind,
    pub harness: Option<HarnessId>,
    pub tmux: Option<String>,
    /// The multiplexer the pane opens in, overriding the config's `lane-mux`.
    pub mux: Option<String>,
    pub cwd: Option<String>,
    pub model: Option<String>,
    pub mode: Option<String>,
    pub session_id: Option<String>,
    pub source_path: Option<String>,
    pub parent: Option<String>,
    pub goal: Option<String>,
    pub registered_at: Option<String>,
    pub base_sha: Option<String>,
    pub worktree_dir: Option<String>,
    pub app_server_socket: Option<String>,

    /// Resolved spawn inputs used by adapters and the supervisor.
    pub branch: Option<String>,
    pub main_tree: bool,
    /// Worktree gap steps (install, build) run in order before the prompt.
    pub setup: Vec<String>,
    pub prompt: String,
    /// Resume an existing transcript under this session id.
    pub resume_session: Option<String>,
    /// The tmux socket to spawn on (`None` is the default server).
    pub socket: Option<String>,
    /// The directory to run the harness in (the worktree, once created).
    /// The git checkout a worktree branches from (or the main-tree working
    /// dir when `main_tree` is true).
    pub repo: std::path::PathBuf,
    /// Env assignments prefixed to the launch command. Every value describes
    /// the CHILD; the spawner appears only as BOOP_PARENT.
    pub env_stamp: Option<String>,
    /// The model the lane runs, in the harness's own flag spelling. `None`
    /// lets the harness default; a harness with no default refuses.
    /// Reasoning effort, carried beside the model rather than inside it:
    /// codex spells it `-c model_reasoning_effort=`, never `model@effort`.
    pub effort: Option<String>,
    /// opencode reasoning-effort variant (`--variant low|medium|high`).
    /// `None` emits no flag, keeping opencode's own per-model default.
    pub variant: Option<String>,
    /// The executable the harness runs as, replacing its own binary (`ccz` is
    /// claude under the z.ai env). `None` is the harness's own binary.
    pub bin: Option<String>,
    /// Shell appended after the harness command exits; it may read `$__rc`
    /// (the harness exit code), which the lane re-raises afterwards.
    pub on_exit: Option<String>,
    /// The tmux session name to spawn under; `None` mints `boop-agent-<hex>`.
    /// The lane id the supervisor drains messages for.
    pub lane: Option<String>,
    /// The mailbox directory the lane's inbox lives in.
    pub mail_dir: PathBuf,
    /// An explicit CLI mailbox override, resolved into `mail_dir` at dispatch.
    pub mail_dir_override: Option<PathBuf>,
    /// The CLI cwd before it is resolved into `repo`.
    pub cwd_arg: Option<String>,
    /// Run the repo's `boop-start` recipe in a new worktree before spawning.
    pub warm_start: bool,

    /// CLI inputs carried to the same spawn value without a parallel struct.
    pub interactive: bool,
    pub brief: Option<PathBuf>,
    pub preset: Option<String>,
    pub no_start: bool,
    pub dry_run: bool,
    pub wait: bool,
    pub wait_timeout: u64,
    pub expect_path: Vec<String>,
    pub expect_commit_subject: Vec<String>,
    pub expect_commits_at_least: Option<u32>,
    /// Validation command Boop runs before writing the lane result row.
    pub verify: Option<String>,
    pub env: Vec<(String, String)>,
    pub commit_push: Option<String>,
    pub no_post_pr: bool,
    pub from: Option<String>,
    pub body: Option<String>,
    pub r#ref: Option<String>,
    pub resolve_wait: u64,
    pub spawn_id: Option<i64>,
    pub post_pr: bool,
    pub pr_base: Option<String>,
    pub mood: Option<String>,
    pub trace: Option<String>,
}

impl Default for SpawnSpec {
    fn default() -> Self {
        Self {
            kind: RouteKind::Lane,
            harness: None,
            tmux: None,
            mux: None,
            cwd: None,
            model: None,
            mode: None,
            session_id: None,
            source_path: None,
            parent: None,
            goal: None,
            registered_at: None,
            base_sha: None,
            worktree_dir: None,
            app_server_socket: None,
            branch: None,
            main_tree: false,
            setup: Vec::new(),
            prompt: String::new(),
            resume_session: None,
            socket: None,
            repo: PathBuf::new(),
            env_stamp: None,
            effort: None,
            variant: None,
            bin: None,
            on_exit: None,
            lane: None,
            mail_dir: PathBuf::new(),
            mail_dir_override: None,
            cwd_arg: None,
            warm_start: false,
            interactive: false,
            brief: None,
            preset: None,
            no_start: false,
            dry_run: false,
            wait: false,
            wait_timeout: 3600,
            expect_path: Vec::new(),
            expect_commit_subject: Vec::new(),
            expect_commits_at_least: None,
            verify: None,
            env: Vec::new(),
            commit_push: None,
            no_post_pr: false,
            from: None,
            body: None,
            r#ref: None,
            resolve_wait: 3,
            spawn_id: None,
            post_pr: false,
            pr_base: None,
            mood: None,
            trace: None,
        }
    }
}

impl SpawnSpec {
    /// Wrap a composed harness command with the on-exit epilogue, preserving
    /// the harness's own exit code.
    pub fn with_on_exit(&self, command: String) -> String {
        match &self.on_exit {
            Some(epilogue) => format!("{command}; __rc=$?; {epilogue}; exit $__rc"),
            None => command,
        }
    }
}

/// Milliseconds since the epoch from an RFC 3339 transcript timestamp. Every
/// harness stamps its records this way; a record with no parseable stamp
/// projects at 0 rather than failing the pass.
pub fn parse_iso_ms(text: &str) -> Option<u64> {
    use time::format_description::well_known::Rfc3339;
    use time::OffsetDateTime;
    let parsed = OffsetDateTime::parse(text, &Rfc3339).ok()?;
    let seconds = parsed.unix_timestamp();
    u64::try_from(seconds)
        .ok()?
        .checked_mul(1000)?
        .checked_add(parsed.millisecond() as u64)
}

/// The codex reasoning efforts; the only spellings an `@` suffix takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Effort {
    Low,
    Medium,
    High,
    /// claude `--effort xhigh`; codex names it the same on `turn/start`.
    XHigh,
    /// claude `--effort max`.
    Max,
}

impl Effort {
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::XHigh => "xhigh",
            Effort::Max => "max",
        }
    }
}

impl std::str::FromStr for Effort {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<Effort> {
        match value {
            "low" => Ok(Effort::Low),
            "medium" => Ok(Effort::Medium),
            "high" => Ok(Effort::High),
            "xhigh" => Ok(Effort::XHigh),
            "max" => Ok(Effort::Max),
            other => {
                anyhow::bail!("effort `{other}` is not one of low, medium, high, xhigh, max")
            }
        }
    }
}

/// A model spelling, split on the last `@`. `name@effort` names a reasoning
/// effort; a bare name carries none. An `@` present with no recognized effort
/// after it is a parse error, never a silently-kept model name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelSpec {
    pub name: String,
    pub effort: Option<Effort>,
}

impl std::str::FromStr for ModelSpec {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<ModelSpec> {
        match value.rsplit_once('@') {
            Some((name, suffix)) => {
                let effort = suffix.parse::<Effort>().with_context(|| {
                    format!(
                        "model `{value}` has an `@` suffix that names no reasoning effort \
                         (only low, medium, high are recognized)"
                    )
                })?;
                Ok(ModelSpec {
                    name: name.to_owned(),
                    effort: Some(effort),
                })
            }
            None => Ok(ModelSpec {
                name: value.to_owned(),
                effort: None,
            }),
        }
    }
}

/// What a lane does when its registered parent stops being addressable.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(feature = "clap", derive(clap::ValueEnum))]
pub enum ParentDeathPolicy {
    /// End the lane the way a stall kill does, reporting `parent-died`.
    Kill,
    /// Rewrite the parent edge onto the one registered coordinator, keep going.
    Reparent,
    /// Keep running with the dead edge, which is what every spawn did before
    /// the policy existed.
    #[default]
    Orphan,
}

impl ParentDeathPolicy {
    pub fn as_str(self) -> &'static str {
        match self {
            ParentDeathPolicy::Kill => "kill",
            ParentDeathPolicy::Reparent => "reparent",
            ParentDeathPolicy::Orphan => "orphan",
        }
    }
}

impl std::str::FromStr for ParentDeathPolicy {
    type Err = anyhow::Error;

    fn from_str(value: &str) -> Result<ParentDeathPolicy> {
        match value {
            "kill" => Ok(ParentDeathPolicy::Kill),
            "reparent" => Ok(ParentDeathPolicy::Reparent),
            "orphan" => Ok(ParentDeathPolicy::Orphan),
            other => anyhow::bail!("on-parent-death must be kill, reparent or orphan: `{other}`"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{KnownSession, KnownSessions};

    fn known(modified_ms: u64) -> KnownSession {
        KnownSession {
            harness: "claude".to_owned(),
            session_id: "copied-session".to_owned(),
            nickname: "copied-session".to_owned(),
            cwd: None,
            git_branch: None,
            parent: None,
            cursor: 10,
            modified_ms,
            projection_version: 0,
        }
    }

    #[test]
    fn copied_session_id_retains_each_path_and_session_lookup_uses_newest() {
        let older = std::path::PathBuf::from("/transcripts/older.jsonl");
        let newer = std::path::PathBuf::from("/transcripts/newer.jsonl");
        let mut sessions = KnownSessions::new();
        sessions.insert(older.clone(), known(10));
        sessions.insert(newer.clone(), known(20));

        assert_eq!(sessions.len(), 2);
        assert_eq!(
            (
                sessions
                    .get_session(&older, "copied-session")
                    .map(|session| session.modified_ms),
                sessions
                    .get_session(&newer, "copied-session")
                    .map(|session| session.modified_ms),
                sessions
                    .find("claude", "copied-session")
                    .map(|(path, session)| (path.to_owned(), session.modified_ms)),
            ),
            (Some(10), Some(20), Some((newer, 20)))
        );
    }
}
