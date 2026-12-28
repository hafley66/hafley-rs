pub(crate) mod _2_wait_target;
pub(crate) mod _3_gc;
pub(crate) mod acpx;
pub(crate) mod control;
pub(crate) mod db;
pub(crate) mod debug;
pub(crate) use _3_gc as gc;
pub(crate) mod _1_target_root;
pub(crate) mod job;
pub(crate) mod mail;
pub(crate) mod me;
pub(crate) mod paste;
#[path = "1_reminder.rs"]
pub(crate) mod reminder;
#[cfg(feature = "agent-read")]
pub(crate) mod screen;
pub(crate) mod selection;
pub(crate) mod shout;
pub(crate) mod subscribe;
pub(crate) mod tag;
pub(crate) use _1_target_root as target_root;

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use boop::bus::Route;
use boop::{bus, ident};

/// The schema version is interpolated, not literal, so a bump to
/// `ident::SCHEMA_VERSION` cannot leave this text stale.
pub(crate) fn doctrine() -> String {
    format!(
        "\
DOCTRINE (this help is the usage contract; agents read it with `boop --help`):

COORDINATOR: `boop --preset codex` opens a named persistent ACPX session and
  registers it as `coordinator`. Standard input is one prompt per line. Worker
  hails enter the same ACPX queue with `--no-wait`; successful queue admission
  stamps the mailbox row. A configured model preset such as `terra` may replace
  the direct agent name. `BOOP_ACPX_BIN` selects an installed acpx executable;
  absent that, Boop runs the pinned published ACPX package.

WARMUP: after the worktree exists and before the agent starts, lane create runs
  the repo's `boop-start` just recipe if it declares one, and a repo that does
  not is skipped in silence. A FAILING recipe blocks the spawn: the pre-commit
  hook needs what it installs, and a lane that cannot commit reads the abort as
  success. `--no-start` opts out.

REGISTER: one path per kind of caller. A pane registers itself by running a
  harness TUI through Boop; a pane-less agent (a coordinator with no tmux
  session, or a native subagent) registers by name:
    boop tui <harness> [--cwd <dir>] [--name <id>]      interactive pane
    boop me register <name> [--parent <id>]            pane-less route

SPAWN: every lane spawn goes through lane create; bare tmux spawns leave no
edge and stay invisible to tracking:
    boop job create --branch feature/<name> --brief <abs-path> \\
      --preset <p> [--goal <text>] [--wait] [--mail-dir <d>] [--dry-run]
  ONE derivation, from the whole branch name: `feature/schema-emit` gives lane
  id and tmux session `feature-schema-emit` (`/` spelled `-`, the one character
  tmux cannot hold) and worktree `.boop-worktrees/feature/schema-emit` (the same
  name as a path). No prefix is dropped and no `lane/` prefix is added.
  Kinds are feature/fix/refactor/chore, a convention the CLI prints, not a gate.
  REPO: --cwd wins; without it the repo holding --brief wins (and prints
  `repo: <toplevel> (from the brief; caller stands in <other>)` when your shell
  stands elsewhere); only a brief outside any repo falls back to your own cwd.
  A dead name resets itself: `lane create` on a name whose worktree, branch or
  tmux session is left over removes all three and the conversation pin before
  spawning; a live pane refuses and names the hail instead. --reclaim is a
  no-op alias now.
  --base-sha defaults to origin/main's head
  (resolved at spawn and printed), --parent to you then to the one registered
  coordinator; the harness is the preset's.
  Overrides: --lane <id>, --tmux <name>, --base-sha <sha>.
  Model preset: --preset flash4 resolves through the platform config directory's
  boop/config.json; `boop config presets` lists every name with its model, bin
  and harness, and `--format json` prints the rows machine-shaped.
  Alternate binary: --bin ccz runs the harness as that executable instead of its
  own (ccz is claude under the z.ai env); a preset's `bin` key sets it per name.
  Completion assertions: --expect-path <rel> (repeatable) names a worktree file
  that must exist; --expect-commit-subject <text> (repeatable) an exact commit
  subject after base-sha; --expect-commits-at-least <n> a floor on those commits.
  One shot: worktree at base sha + spawn + route registration.
  Always --dry-run first; the printed `cmd:` line is the literal spawn.

COMPLETION: the supervisor writes ONE row `lane <id> done rc=<n>` into the
  parent's mailbox on every exit path, including a signalled pane; the pane's
  own epilogue only drops the lane's route.
  A lane spawned with --parent reports completion; do not poll.
  A parent whose route is kind=coordinator (what `boop tui <harness>` writes)
  gets that hail through its harness door as its next prompt; no wait needs
  arming.
  `--wait` blocks on that row and exits with the lane's rc, so spawn-and-join is
  one command; `--wait-timeout <s>` (default 3600, 0 waits forever) exits 124.
  The same wait after the fact is the one wait verb, given the lane's name:
    boop job wait <lane> [--timeout <s>]
  A wait whose lane route goes dead with no row exits 3 instead of blocking.

COMMIT PUSH: a lane reports by committing; its parent watches HEAD. Every
  commit carries trailers, one per line after the subject:
    git commit -m \"area: what changed\" -m \"Boop-Status: wip\"
  Boop-Status  wip (the default checkpoint), done, or blocked
  Boop-Ask     the one question, required on a blocked commit
  Boop-Check   an optional validation receipt, `<command> -> <result>`
  A blocked commit mints a request and takes the door, ending a
  `boop job wait <lane>`; a done commit stays in the mailbox and the result row
  carries the head. The parent watches the worktree reflog (its mtime plus the
  git-write tool-call nudge); BOOP_COMMIT_QUIET_SECS (default 3) coalesces a
  burst into one row `old..new n=<count>`, and one push per commit goes to each
  subscriber. The body names the range:
    git -C <worktree> log -p old..new
  A wip commit takes the door for subscribed routes: the parent by default,
  door for coordinator/native/acpx parents and mailbox for lane parents. Change
  it per lane or per edge:
    boop beep agent subscribe <lane|children|*> [--mode door|mailbox] [--as <me>]
    boop beep agent unsubscribe <lane|children|*> [--as <me>]
  `children` writes one row per current child plus a wildcard row. At spawn:
    boop job create --branch feature/<name> --brief <abs-path> \\
      --preset <p> --commit-push mailbox
  Absent a row the parent's kind picks the default.

PR PUSH: a lane can finish by opening a PR; any PR a lane or a coordinator
  opens is pushed once to the route's subscribers.
    boop job create --branch feature/<name> --brief <abs-path> \\
      --post-pr [--pr-base <branch>]
  Config `post-pr` (global or per preset) is the default; `--no-post-pr`
  overrides it. The supervisor's `gh pr create` and transcript ingest both
  notify; one `agent_pr_notice` row per url keeps them to one notice.

WHERE LANES OPEN: tmux, unless config `lane-mux` or `--mux` says `herdr` (or
  `herdr@<session>`). A herdr lane is a tab in herdr's `boop lanes` workspace;
  create starts the herdr server if none is running. Every job verb works on
  either, and lanes already open stay where they are.
    boop job create --branch feature/<name> --brief <abs-path> --mux herdr

RETIRE + REVIVE: a lane whose result row is written and then sees no mail for
  BOOP_IDLE_SHUTDOWN_SECS (default 60; 0 disables) closes its harness and
  exits with the rc it already mailed; residency reads `retired` and the
  parent gets one `note` row. Nothing is lost: the conversation id is pinned
  in ~/.agent/lanes/<lane>/conversation and the exact spawn in spawn.json.
    boop mail send --to <lane> <body>
  to a retired lane replays that spawn, re-registers the route, resumes the
  pinned conversation, waits up to 60 s for the supervisor to report live,
  and hands it the body as its opening turn. The send's wait then ends on the
  lane's next yield or result row, the same rows its parent reads.
  A coordinator pane (`boop tui <harness>`) killed without `/exit` (tmux server
  death, SIGKILL, sleep) comes back on the conversation its route already holds.
  After a tmux server death this is the one command to type:
    boop job revive --dead [--since 1h] [--yes] [--socket <s>]
    boop job revive --list [--json]      look, do not spawn
    boop job revive <name>               one route by name
  The precondition is THREE route fields: harness, session_id and cwd. A dead
  coordinator row carrying all three prints REVIVABLE in `lane list`; one
  missing a field is named and skipped by --dead. --dead offers kind=coordinator
  routes only (a revived coordinator revives its own lanes), active within
  --since. Registered sessions remain eligible before transcript sync. Live
  wrapper ownership excludes a route; a restored shell does not. One row per
  session: a session resumed by hand under a second route name shows once. A
  transcript ending in claude's `/exit` user row is still offered, marked
  `exited` in the age column (codex and opencode record no exit at all). It
  prints one table, one row per candidate, with that session's first user message, last user message
  and last assistant message read from the transcript, then asks
  `revive [all|1,3,5|none]:`; --yes answers `all`. Each pick spawns a tmux
  session named for the route running `boop tui <harness> --name <name> --cwd
  <cwd>` with the harness's own resume argument, and waits up to 60 s for the
  route to re-register that same session on a live pane. A live target refuses.

DEBUG: what just went wrong, without opening a log:
    boop debug [--since 2m] [--lane <id>] [--json]
  The WARN/ERROR tail of every ~/.agent/lanes/<lane>/supervise.log plus the
  store's kind=error trace events, grouped by lane, oldest first inside a lane.
  Named, it answers one lane in full, five sections, `none` for an empty one:
    boop debug <lane>
  1 route (kind, harness, model, session, cwd, parent, liveness, last turn),
  2 the last 5 mail rows with the rung each landed on, 3 the worktree's last 5
  commits and its dirty count, 4 the last 3 assistant turns and tool calls,
  5 the alert window above.
  `boop --help` prints a one-line banner when that window is non-empty, and
  nothing when it is clean.

LIVENESS: a lane can die silently, producing nothing. Liveness is TWO checks:
    1. process alive:    boop job get <lane>
    2. worktree changed: git -C <worktree> status --short
  A REPORT.md at the root alone proves nothing; check its mtime and first line
  against the lane you dispatched.
  `boop job list --all` adds what the registry does not hold: unregistered
  tmux sessions and claude Agent-tool worktrees, with measured liveness for
  pane-less routes.

MONITOR: one lane report joins route state, resolved trace sessions, latest-turn
token deltas, the last 100 structured events, supervisor logs, report progress,
mail and exit state:
    boop job get <lane>
  `phase` distinguishes active thinking, active tool work, clean completion,
  pre-model death, silent death, failed completion, idle, and unknown. Use
  `boop job get <lane> --touched` to include worktree changes.

TRANSPORT: every lane pane runs ONE command, whatever the harness:
    boop job run --lane <id> --harness <h> --brief <abs> --model <m>
  That supervisor owns the harness conversation and the lane's mailbox. It opens
  the conversation with the brief, drains the mailbox every 700 ms, and starts a
  resume turn for anything the harness would not take mid-turn. Nothing is ever
  dropped and no hail needs a human re-dispatch.

DELIVERY: what one send does after the row is written.
  A kind=lane route is handed to its supervisor (stream-json stdin for claude,
  app-server turn/steer for codex). A kind=coordinator route (a pane running
  `boop tui <harness>`) goes through the harness door; nothing is typed:
    claude    unix socket `~/.claude/sessions/<pid>.json` names; next turn boundary
    codex     `codex queue --thread <id> --remote` on the remote-control daemon
    opencode  `POST /session/<id>/prompt_async` on boop's `opencode serve` (:4097)
    kimi      no door; spawn a lane instead
  The recipient takes it as its next prompt; no agent reads a mailbox. A route
  with no harness, or a session the door cannot find, walks down the ladder to
  the hook inbox, the pane, then the mailbox; no send reports a refusal.
  Proof of delivery is the transition history, one row per rung the ladder
  walked (appended, held-for-turn-boundary, queued-in-hook-inbox,
  pasted-into-pane, held-in-mailbox, accepted-by-harness):
    boop db \"SELECT * FROM agent_delivery_transition ORDER BY sequence\"
  and `boop mail wait <message-id>` prints that history.
  A route takes at most its live connects' worth of door pushes per window
  (lane children, floor BOOP_DOOR_FLOOR=32, window BOOP_DOOR_WINDOW_SECS=60);
  past that it is cooled off for BOOP_DOOR_COOLDOWN_SECS=300, the row lands
  `cooled-off`, and the trip is a row in agent_door_blowout.
  A held row whose route's session is dead (no live session, or a failed door
  transport) for BOOP_DEAD_ROUTE_ATTEMPTS=3 holds lands `route-dead`, along
  with every other held row of that route; the drain stops pushing them and
  `boop mail wait --me` still reads them.

REMINDERS: recurring sends to an existing explicit route, no agent spawn:
    boop beep remind add <name> <route> <body> --every 30m --until <unix-seconds-or-RFC3339>
    boop beep remind run [--once] [--mail-dir <dir>]
    boop beep remind list [--mail-dir <dir>]
    boop beep remind cancel <name> [--mail-dir <dir>]
  First occurrence follows one interval; expiry is exclusive and mandatory.
  One active schedule and outstanding occurrence per route. Turn-ended or a
  threaded reply releases the next occurrence; admission/ack alone does not.
  One runner per mail directory, at most 32 active schedules. Missed intervals
  collapse. Definite refusals retry the same envelope at the interval.
  Uncertain delivery after a crash remains outstanding for inspection.
  Run stays foreground and observes door turn ends until expiry. --once is a
  single tick for supervisor/threaded-reply receipts; use foreground for doors.
  Restart it with the same mail dir. At most 32 completion observers run.
  Cancel/expiry prevent future delivery; already accepted work cannot be recalled.
  Native doors and existing supervised lanes are supported. ACPX mode is held
  with an explanation because the configured queue can accept without a turn.

MARKDOWN MAIL: opt in to watching a directory; each ready `.md` file is
  imported once, delivered, then moved under its receipt-state directory:
    boop mail watch <dir> [--once] [--mail-dir <dir>]
  YAML-style frontmatter accepts `to`, `from`, `harness`, `cwd`, `worktree`,
  optional `branch`, and optional `preset`. `to` falls back to the filename
  stem. Unknown recipients need `harness`, `cwd`, and `worktree`; refusal is
  recorded in the mail row. Files with only an appended receipt after a watcher
  restart move to `uncertain/` for inspection without automatic redelivery.

SEND: one verb, `boop mail send`. It sends and then blocks for the answer:
    boop mail send --to <route> <body> [--timeout <s>] [--kind <k>] [--as <name>]
    boop mail send --to <route> <body> --no-wait   send and return
  <route> is a lane, a coordinator, a native, or one of two aliases:
    boop mail send --to parent \"done with x\"   the caller's own parent edge
    boop mail send --to children \"stop\"        every live child of the caller
  Neither end of an alias edge is spelled by the caller; the registry holds it.
SHOUT + SCREAM: the broadcast pair, scoped to every connected agent (live
  panes and registered pane-less routes), the caller excepted:
    boop beep shout [body] [--kind hail]   one row per agent; a bare shout
                                           sends \"stahp what ur doing please\"
    boop beep scream [body]              interrupt too: the harness's
                                           interrupt key into every live TUI
                                           pane (claude/codex Esc, opencode
                                           C-g) and a kind=cancel row into
                                           every lane; a bare scream sends
                                           \"stop what ur doing check ps\"
  A lane supervisor answers a cancel row with channel.interrupt() and the
  body opens the lane's next turn. TUI keys require a measured busy session;
  idle and unknown sessions take no keys. One declared key is sent, then idle
  is confirmed before the hail is delivered. A fan-out
  prints one line per target and ends in a tally; nothing blocks.
  It walks the same ladder every send walks, prints the rung that took the row,
  then blocks. Exits: 0 on a reply or the recipient's turn ending, 124 on the
  timeout, 3 when the route dies first. The last line is always the next
  command: `boop mail wait <id>` after an answer, `boop debug <route>` after a
  failure. `--as <name>` is the sender when the whoami ladder cannot say it,
  the same spelling `boop mail wait --me --as <name>` takes.
  A route named after a `beep` subcommand (lane, agent, ps, pstree, harness) is
  unreachable and says so; rename it.

WAIT: every agent can background a shell, so the universal push is a block.
  A wait on a door-delivered hail also ends when the recipient's turn ends
  (claude registry status, codex thread/status/changed, opencode session.idle),
  printing `<route> turn ended (<status>)`; a reply mail ends it sooner.
    boop mail wait <message-id>     the reply to what you just sent
    boop job wait <lane>            a registered lane's result row, its rc
    boop mail wait --me [--as <name>]   the next unread mail addressed to you
  A wip commit arrives as your next prompt; `boop mail wait --me` serves the rows
  that stop at the mailbox (yield, head_rewound, a done commit and result), so a
  coordinator running lanes keeps one armed.
  Default timeout 540s (under the 10-minute cap a background shell gives you),
  `--wait-timeout <s>` overrides it, and a timeout exits 124 printing the
  re-run line on stdout AND stderr. A lane whose typed expectations are unmet
  after a clean exit is rewritten to exit 4, the \"task incomplete\" exit, with
  the failed assertions in the row's detail; a lane route that goes dead with
  no result row exits 3. A reply is a row naming your id in `reply_to`, or the
  recipient's next mail back to you. Every arrival is
  printed and stamped delivered, so a second wait on the same id blocks
  instead of replaying it. The LAST line of every exit is the next command to
  run; nobody composes one by hand.

ACK: age-based bulk-mark, NOT proof-of-read:
    boop beep message ack
  An ack proves a read at best, never compliance; compliance is the work's own
  artifacts.

ROUTE: the session id one lane answers on, whose route cwd is its worktree:
    boop beep lane route <lane>
  Mailbox: ~/.agent/boop.db (agent_mail + agent_route); --mail-dir names the
  directory holding it.

TRACE + PURPOSE: a process can host successive conversation ids after /clear
or /new. A resumed conversation can retain its id in a new process. Compaction
can retain the conversation id. Traces group conversations on recorded evidence:
    agent_trace       trace_id, root_session_id, started_ts
    agent_trace_span  session_id -> trace_id, attach (WHY it attached)
    agent_lane        one row per spawn: goal text, brief path id, brief body id
    markdown_cache    digest UNIQUE, body, bytes, first_ts (briefs dedupe here)
  `lane create` opens `trace-<lane>`; `--trace <id>` continues an existing one.
  Native wrappers record session-boundary events when the conversation changes
  within one frontend process. Each event names both sessions, PID and process
  start time. Both sessions retain process_pid and process_start_secs attributes;
  process_previous_session names the prior conversation. A close followed by a
  new conversation retains that relation. A new process starts a new history.
  These boundaries record observed conversation changes, without guessing which
  command or task caused them. Existing trace memberships remain unchanged.
  A session attaches only on evidence boop holds: lane-create, lane-run,
  supervisor-conversation, backfill-spawned-edge. Adjacency in time is NOT
  evidence, so an unattached session stays unattached; a wrong attach would
  silently merge two arcs.
    boop db \"SELECT t.value, d.value FROM agent_trace_span s
      JOIN dict_trace t ON t.id=s.trace_id
      JOIN dict_session d ON d.id=s.session_id\"
  The brief body is stored AS OF SPAWN. Editing the file afterward does not
  change what the store says the lane was told.

STORE SCHEMA: this build writes version {version}. A store written by an older
build is refused, and `boop db sync create --rebuild` drops every stored row
and re-projects every transcript from byte 0 (about 18 s over 1.5 GB here).
Nothing is wiped without that flag.

SQL: the store is SQLite at ~/.agent/boop.db; `boop db \"<sql>\"` queries it
  read-only. sqlite3 dot-commands (.schema, .tables) are NOT supported; the
  passthrough takes plain SQL only.

BOOP_NO_SYNC=1 in the environment skips the startup transcript sync for every
  verb, so a read hits the store as it stands instead of paying a cold sync.

READ: the questions agents ask most, each one verb, no SQL and no schema probe:
    boop db search <text> [--days 7] [--harness H] [--limit 50] [--sync]
                                                who said X
    boop db sessions [--days 7] [--harness H]   what ran where: id, harness,
                                                cwd, branch, turns, last_ts
    boop db lanes [--days 7]                    spawns with model, branch,
                                                parent, goal, result rc+detail
    boop db mail <route> [--kind result]        one route's inbox and outbox
    boop db schema                              every table with its columns
    boop db status [--window <min>]             who is alive and what it cost
    boop db usage burn-rate                     tokens/min, dollars/hour
    boop db price list                          the model price table
  search, sessions, lanes, mail, favorite list/show and `me whoami` neither
  sync transcripts nor drain held mail: stdout carries only their rows, read
  from the store as the last sync left it. `db search --sync` projects new
  transcript bytes first; any other sync-carrying verb (db status, db turn,
  db chat, db \"<sql>\") also refreshes the store.
  `--format text` prints tab-separated rows; the default is NDJSON. Every
  open vocabulary uses ids into `dict_*` tables. Closed vocabulary uses checked
  TEXT columns (`agent_turn` holds `role`, `session_id`, and its text in `said`);
  the verbs above resolve dictionary joins.

FAVORITE: pin markdown you want to keep, read it back later:
    boop me favorite -1 --note <why>      the newest assistant turn of the
      caller's own conversation; -2 is the one before, and -1 is the default
    boop me favorite --session <session_id> --turn <turn> [--note <why>]
      the exact turn a `db search` hit names; `db search --format text`
      prints this command under every hit
    boop db favorite add --file <md> [--note <why>] [--source <text>]
    boop db favorite list --limit 10 --format text
    boop db favorite show <id>
    boop db favorite edit <id> --note <why>
    boop db favorite delete <id>
  `me` resolves the caller from BOOP_SESSION, so run it inside the pane whose
  turn you want. Bodies dedupe through markdown_cache and are immutable; note
  and source are editable.

TAGS: one tag table every surface shares (favorites, comments, turns, lanes).
  Search reads agent_tag only, never message bodies, so offering past tags
  never drags comment prose into the list:
    boop tag add rust perf --source favorite:12   apply; --source defaults to
      the caller's own route, `cli` when the whoami ladder cannot name it
    boop tag recent -n 5              the recently used tags, newest use first
    boop tag search rus -n 20         substring match on the tag column
    boop tag list                     every tag, most used first
    boop tag of favorite:12           the tags one source carries
    boop tag for turn:s1:4 turn:s1:7  the same read for a whole batch: text
                                      rows are `source tag...`, json is one
                                      object keyed by source
    boop tag sources rust             the sources one tag hangs on
    boop tag rm rust --source favorite:12
    boop tag backfill                 favorite notes become tags, once
  Text rows are tab-separated `tag uses last_used_iso`; `--format json` prints
  the same rows as one array. `boop me favorite --note` tags what it pins.

ME: the caller's own conversation.
    boop me mood [--as <name>]        the mood template hails render with
    boop me favorite -1               see FAVORITE
    boop remind 3                     print the latest three user messages
                                      from the BOOP_SESSION conversation
  `remind` requires a tracked caller session; it never infers a session from
  the current working directory. Messages print oldest-to-newest within the
  selected window.

SHELL: `eval \"$(boop shell-init bash)\"` defines codex, claude, ccz, kimi and
  opencode as functions. Inside tmux they run `boop tui <harness>`, registering
  the pane. Outside tmux they register a pane-less coordinator <entry>-<dir>
  and stamp BOOP_SESSION, so fresh launches and resumes keep one boop id per
  directory. Every wrapped TUI logs to
  ~/.agent/lanes/<harness>-<pane>/supervise.log and never into its own screen.

IDENTITY: two rungs only: `--as <name>`, then the BOOP_SESSION env stamp.
  `boop tui` writes the stamp; a session that predates it passes
  BOOP_SESSION=<name> on spawns or `--as` on every verb. A native subagent
  shares its spawner's process, so the stamp names the spawner:
    boop me register <name> --parent <route>
  prints the instruction; every verb the native runs carries `--as <name>`.
  A bare `wait --me` under a lane stamp with live native children is refused
  with the candidates listed. `boop me whoami` prints which rung named you.

PRESETS: model spelling is presets only; `boop config presets` lists name,
  harness, model, effort, bin (`--format json` prints the same rows as a JSON
  array). Lane defaults: flash4 or pro4; luna for codex
  (sol only on an explicit ask); k3 for kimi; glm53 for claude through z.ai
  (bin ccz). The codex/gpt and claude families through opencode are refused at
  spawn: each has a flat-rate harness and opencode bills them metered. Gemini is allowed.

DISK: each lane's cargo target dir belongs to boop, so no lane fills the laptop.
  PLACEMENT: `lane create` sets CARGO_TARGET_DIR=<lanes root>/<lane>/target on
    the lane's spawn (lanes root = BOOP_LANE_TARGET_ROOT, else ~/.cache/boop/lanes).
    A caller `--env CARGO_TARGET_DIR=...` must stay under that root; `--dry-run` prints `target:`.
    The `boop-start` warmup uses <lanes root>/_shared, counted by the disk floor.
  RECLAIM: every supervisor exit path (result written, retired, signalled)
    deletes that lane's target dir; so does `lane delete`. Only a path under the
    lane target root is ever removed; anything else is refused with a WARN. A
    revive rebuilds the dir.
  WORKTREE: `lane delete <lane>` also removes the worktree and branch when
    `git branch --merged <base>` lists it (`--merged-into <branch>`, else the
    lane's base branch, else main); an unmerged worktree stays and prints
    `kept worktree <path> (unmerged)`.
  FLOOR: `lane create` and each parked supervisor tick (once a minute) read the
    free disk on the target root's volume. Below BOOP_DISK_FLOOR_GB (default
    30), retired or dead lane targets are evicted oldest-first until above it.
    Still below: `lane create` exits non-zero naming free space and the biggest
    targets, and a parked lane mails one `disk-low free=<n>G` row (per 10 min).

LAWS:
  1 Every lane spawn goes through `lane create`; a bare tmux spawn leaves no
    edge and no tracking.
  2 Claude-model workers on the user's own plan are the coordinator's native
    subagents (Agent tool). Lanes are for opencode, codex, kimi and ccz.
  3 A lane can die silently. Liveness is reported by `boop job get <lane>`
    AND `git -C <worktree> status --short`. A REPORT.md alone proves nothing.
  4 Give each lane its own CARGO_TARGET_DIR; boop places it and reclaims it,
    so no lane and no hand-run spawn shares one.
  5 A brief never writes an absolute `cd` to the primary checkout; the lane
    works in $PWD, its worktree.
  6 `lane delete --state dead` removes each dead lane's own worktree and
    nothing above it; `--dry-run` first. Nothing in boop runs rm -rf on
    .boop-worktrees.
  7 A mail receipt proves a read at best, never compliance.
  8 Codex native subagents need sandbox_mode=danger-full-access plus ACP
    session mode agent-full-access, or their boop calls cannot write the mail
    dir or .git/worktrees.
  9 Yield, head_rewound and done-status commit rows stay in the mailbox; a wip
    commit and a blocked commit take the door for subscribed routes (the parent
    by default). The parent collects the mailbox rows with `boop job wait <lane>`
    for an rc, a backgrounded `boop mail wait --me &` for the batch.

BUILD: hafley-rs crates/boop; `cargo install --path crates/boop --force` from
  main installs ~/.cargo/bin/boop. `boop --version` prints version and sha.

MOCK TUI: every harness adapter declares `mock_tui_launch`, the recipe that
  runs its real TUI against a loopback llmock provider (no credentials).
  Executable overrides: CODEX_BIN, CLAUDE_BIN (ccz rides this), OPENCODE_BIN,
  KIMI_BIN, LLMOCK_BIN. Provider install:
    cargo install --git https://github.com/larsakerlund/llmock.git \\
      --tag v0.1.2 --locked llmock
  The recipe lives in boop-harness `harness/mock_tui.rs`; the integration
  test that drives it is crates/boop/tests/shout_interrupt.rs.",
        version = ident::SCHEMA_VERSION
    )
}

/// Write one line, treating a closed pipe as a normal end. Rust masks SIGPIPE,
/// so a bare `println!` panics the moment output is piped into `head`. A TUI
/// reads its own terminal as typed input, so those lines take the trail.
pub(crate) fn line(text: &str) {
    use std::io::Write;
    if let Some(trail) = tui_owned_trail() {
        if let Ok(mut file) = trail.lock() {
            let _ = writeln!(file, "{text}");
            return;
        }
    }
    let mut out = std::io::stdout().lock();
    match write_line(&mut out, text) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => std::process::exit(0),
        Err(error) => {
            let _ = writeln!(std::io::stderr(), "write failed: {error}");
            std::process::exit(1);
        }
    }
}

/// The trail a caller writes to when a harness TUI owns its terminal, resolved
/// once per process. `None` is every ordinary caller, which keeps stdout.
fn tui_owned_trail() -> Option<&'static std::sync::Mutex<std::fs::File>> {
    static TRAIL: std::sync::OnceLock<Option<std::sync::Mutex<std::fs::File>>> =
        std::sync::OnceLock::new();
    TRAIL.get_or_init(open_tui_owned_trail).as_ref()
}

/// Both conditions are required: a redirected stdout reaches no composer, and
/// a process outside a TUI carries no stamp. Neither reads the store.
fn open_tui_owned_trail() -> Option<std::sync::Mutex<std::fs::File>> {
    use std::io::IsTerminal;
    let name = std::env::var(TUI_PANE_ENV)
        .ok()
        .filter(|it| !it.is_empty())?;
    if !std::io::stdout().is_terminal() {
        return None;
    }
    boop::trail::open(&name, boop::trail::SUPERVISE_LOG).map(std::sync::Mutex::new)
}

/// Stamped into every process a harness TUI wrapper spawns, naming its route.
/// A descendant that finds it is sharing that TUI's terminal.
pub(crate) const TUI_PANE_ENV: &str = "BOOP_TUI_PANE";

pub(crate) fn write_line(output: &mut impl std::io::Write, text: &str) -> std::io::Result<()> {
    writeln!(output, "{text}")
}

pub(crate) fn mail_dir(value: Option<&Path>) -> Result<PathBuf> {
    match value {
        Some(path) => Ok(path.to_path_buf()),
        None => bus::default_mail_dir(),
    }
}

/// Pad `value` to `width` with trailing spaces (Rust strings pad a mix of
/// byte and char semantics; bus uses JS padEnd which pads code units, close
/// enough for lane names here).
pub(crate) fn pad(value: &str, width: usize) -> String {
    let mut out = value.to_owned();
    if out.chars().count() < width {
        out.extend(std::iter::repeat_n(' ', width - out.chars().count()));
    }
    out
}

pub(crate) fn write_route(dir: &std::path::Path, lane_id: &str, route: Route) -> Result<()> {
    bus::write_route(dir, lane_id, &route)
}

pub(crate) fn append_message(dir: &std::path::Path, message: &bus::Message) -> Result<()> {
    append_message_to(dir, "bus", message)
}

/// `filename` is the old ndjson spelling of a mailbox name; its stem is the
/// `mailbox` column now.
pub(crate) fn append_message_to(
    dir: &std::path::Path,
    filename: &str,
    message: &bus::Message,
) -> Result<()> {
    let mailbox = filename.strip_suffix(".ndjson").unwrap_or(filename);
    bus::append(dir, mailbox, message).context("append mailbox row")
}

pub(crate) fn append_ack(
    dir: &std::path::Path,
    _box_name: Option<&str>,
    message: &bus::Message,
) -> Result<()> {
    append_acks(dir, std::slice::from_ref(message)).map(|_| ())
}

/// Take delivery of a whole batch in one open: a drained inbox is N rows and a
/// per-row append would be N opens of the same file.
pub(crate) fn append_acks(dir: &std::path::Path, messages: &[bus::Message]) -> Result<usize> {
    if messages.is_empty() {
        return Ok(0);
    }
    let ids: Vec<String> = messages.iter().map(|message| message.id.clone()).collect();
    let store = bus::open_store(dir).context("open the mailbox")?;
    bus::ack_messages(&store, &ids, &bus::now_iso()).context("stamp mailbox rows taken")?;
    Ok(messages.len())
}

pub(crate) use boop::live::now_ms;

#[cfg(test)]
pub(crate) mod testkit {
    use std::path::PathBuf;

    use boop::bus::Route;
    use boop::harness::HarnessId;

    pub(crate) fn temp_mail_dir() -> PathBuf {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let root = std::env::temp_dir().join(format!(
            "boop_mail_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(root.join(".agent")).unwrap();
        boop_store::_0_test_paths::set_root(&root);
        root
    }

    pub(crate) fn route_with(parent: Option<&str>) -> Route {
        Route {
            kind: "lane".into(),
            harness: Some(HarnessId::Opencode),
            tmux: Some("lane-x".into()),
            cwd: None,
            model: None,
            mode: None,
            session_id: None,
            source_path: None,
            parent: parent.map(str::to_owned),
            goal: None,
            registered_at: None,
            base_sha: None,
            worktree_dir: None,
            app_server_socket: None,
            ..Default::default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::testkit::temp_mail_dir;
    use boop::bus::{read_routes, Route};

    /// RECEIPT (job 1). A route written with --goal round-trips through the
    /// registry.
    #[test]
    fn route_goal_round_trips() {
        use boop::harness::HarnessId;
        let dir = temp_mail_dir();
        let route = Route {
            kind: "lane".into(),
            harness: Some(HarnessId::Opencode),
            tmux: Some("lane-x".into()),
            cwd: None,
            model: None,
            mode: None,
            session_id: None,
            source_path: None,
            parent: None,
            goal: Some("ship the edge".into()),
            registered_at: None,
            base_sha: None,
            worktree_dir: None,
            app_server_socket: None,
            ..Default::default()
        };
        write_route(&dir, "child", route).unwrap();
        let routes = read_routes(&dir).unwrap();
        assert_eq!(
            routes["child"].goal.as_deref(),
            Some("ship the edge"),
            "registry: {:#?}",
            routes
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
