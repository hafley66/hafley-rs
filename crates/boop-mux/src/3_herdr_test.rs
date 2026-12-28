use super::*;

#[test]
fn only_a_herdr_spelling_parses_and_it_prints_back() {
    let read = |target: &str| {
        HerdrTarget::parse(target).map(|found| {
            assert_eq!(found.to_string(), target);
            (found.session, found.id)
        })
    };
    let id = |session: Option<&str>, id: &str| Some((session.map(str::to_owned), id.to_owned()));
    for (target, expected) in [
        ("herdr:w1:p2", id(None, "w1:p2")),
        ("herdr:wA", id(None, "wA")),
        ("herdr@work-2:w10:t3", id(Some("work-2"), "w10:t3")),
        ("herdr:=feature-x.1", id(None, "=feature-x.1")),
        ("herdr@work:=lane", id(Some("work"), "=lane")),
        ("herdr:=", None),
        ("herdr:=a:b", None),
        // tmux targets, including a tmux session that is itself called herdr.
        ("%12", None),
        ("w1:p2", None),
        ("herdr", None),
        ("herdr:0.1", None),
        ("herdr:@3.%4", None),
        // Nothing here may climb out of the sessions directory.
        ("herdr@../x:w1:p1", None),
        ("herdr@:w1:p1", None),
        ("herdr:w1:p1:p2", None),
    ] {
        assert_eq!(read(target), expected, "{target}");
    }
}

#[test]
fn tmux_key_names_become_herdr_key_names() {
    let keys = [
        "Enter", "Escape", "C-u", "C-M-x", "BTab", "BSpace", "-", "C--", "+",
    ];
    assert_eq!(
        keys.map(herdr_key),
        [
            "Enter",
            "esc",
            "ctrl+u",
            "ctrl+alt+x",
            "shift+tab",
            "backspace",
            "-",
            "ctrl+-",
            "plus"
        ]
    );
}

#[test]
fn a_snapshot_joins_labels_and_reads_either_session_reference() {
    let snapshot = json!({
        "workspaces": [{ "workspace_id": "w1", "label": "repo" }],
        "tabs": [{ "tab_id": "w1:t1", "label": "build" }],
        "panes": [
            { "pane_id": "w1:p1", "terminal_id": "term_a", "workspace_id": "w1", "tab_id": "w1:t1",
              "cwd": "/", "foreground_cwd": "/repo", "focused": true, "agent": "omp",
              "agent_status": "blocked", "terminal_title_stripped": "fix it",
              "agent_session": { "kind": "path", "value": "/s/2026-12-25T20-25-51-755Z_01a2-b3.jsonl" } },
            { "pane_id": "w1:p2", "terminal_id": "term_b", "workspace_id": "w1", "tab_id": "w1:t1",
              "cwd": "/", "focused": false, "agent": "claude", "agent_status": "idle",
              "agent_session": { "kind": "id", "value": "c0ff_ee" } },
        ],
    });
    let seen: Vec<_> = parse_snapshot(&snapshot, Some("lab".into()))
        .into_iter()
        .map(|pane| {
            [
                pane.target.to_string(),
                pane.workspace_label,
                pane.tab_label,
                pane.title,
                pane.cwd,
                pane.agent_status,
                pane.agent_session,
            ]
            .join(" | ")
        })
        .collect();
    assert_eq!(
        seen,
        [
            "herdr@lab:w1:p1 | repo | build | fix it | /repo | blocked | 01a2-b3",
            "herdr@lab:w1:p2 | repo | build |  | / | idle | c0ff_ee",
        ]
    );
}

#[test]
fn a_chosen_host_decides_how_a_new_pane_is_addressed() {
    let on = |host: &str, name: &str| target_on(host, name).map_err(|error| error.to_string());
    assert_eq!(on("tmux", "lane"), Ok("lane".into()));
    assert_eq!(on("herdr", "lane"), Ok("herdr:=lane".into()));
    assert_eq!(on("herdr@work", "lane"), Ok("herdr@work:=lane".into()));
    // Already addressed: a revive or an explicit target keeps what it has.
    assert_eq!(on("herdr", "herdr:=lane"), Ok("herdr:=lane".into()));
    let refused = "no multiplexer `zellij`; use tmux, herdr or herdr@<session>";
    assert_eq!(on("zellij", "lane"), Err(refused.into()));
}
