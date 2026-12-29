use super::*;

fn ws(
    id: &str,
    parent: Option<&str>,
    status: AgentStatus,
    focused: bool,
    branch: Option<&str>,
    worktree: Option<ClientShellWorktree>,
) -> ClientShellWorkspace {
    ClientShellWorkspace {
        workspace_id: id.into(),
        active_tab_id: format!("{id}:t1"),
        new_workspace_cwd: "/repo".into(),
        number: 0,
        label: id.into(),
        custom_label: false,
        branch: branch.map(str::to_owned),
        git_ahead_behind: None,
        tokens: Vec::new(),
        worktree,
        focused,
        agent_status: status,
        parent_workspace_id: parent.map(str::to_owned),
    }
}

fn tree(workspaces: Vec<ClientShellWorkspace>, focused: Option<&str>) -> ClientShellSnapshot {
    let mut projected = snapshot();
    for workspace in &mut projected.workspaces {
        workspace.focused = false;
    }
    projected.workspaces.clear();
    for mut workspace in workspaces {
        workspace.focused = Some(workspace.workspace_id.as_str()) == focused;
        projected.workspaces.push(workspace);
    }
    projected.focused_workspace_id = focused.map(str::to_owned);
    projected.focused_pane_id = None;
    projected.focused_tab_id = None;
    projected
}

fn entries(
    snapshot: &ClientShellSnapshot,
    collapsed: &[&str],
) -> Vec<(String, usize, bool, AgentStatus)> {
    let collapsed = collapsed.iter().map(|key| (*key).to_owned()).collect();
    render::workspace_entries(snapshot, &collapsed)
        .into_iter()
        .map(|entry| {
            (
                snapshot.workspaces[entry.index].workspace_id.clone(),
                entry.depth,
                entry.last_child,
                entry.status,
            )
        })
        .collect()
}

fn composed(snapshot: ClientShellSnapshot) -> (ClientShellState, Vec<String>) {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(snapshot));
    state.set_pane_surface(surface());
    let frame = state.compose(106, 24).expect("composed frame");
    let rows = frame_rows(&frame);
    (state, rows)
}

fn row_prefix(state: &ClientShellState, rows: &[String], id: &str) -> String {
    let hit = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == id)
        .expect("workspace hit");
    rows[usize::from(hit.rect.y)]
        .chars()
        .skip(usize::from(hit.rect.x))
        .take(usize::from(hit.rect.width))
        .collect()
}

#[test]
fn depth_first_order_and_last_child_follow_workspace_order() {
    // siblings B, D under A; C under B; E under D.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("d", Some("a"), AgentStatus::Idle, false, None, None),
            ws("e", Some("d"), AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let display = entries(&projected, &[]);
    let ids = display
        .iter()
        .map(|(id, _, _, _)| id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["a", "b", "c", "d", "e"]);
    let (_, depth, last, _) = display[0];
    assert_eq!((depth, last), (0, false));
    // b is not the last visible sibling (d follows), c is b's only child.
    assert_eq!((display[1].1, display[1].2), (1, false));
    assert_eq!((display[2].1, display[2].2), (2, true));
    assert_eq!((display[3].1, display[3].2), (1, true));
    assert_eq!((display[4].1, display[4].2), (2, true));
}

#[test]
fn connector_indent_follows_absolute_depth() {
    // a has children b and e; b has child c. b is not last, c is the only child,
    // e is last.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("e", Some("a"), AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let (state, rows) = composed(projected);
    // depth 1, not last sibling -> `├ ` right at the block start.
    assert!(row_prefix(&state, &rows, "b").starts_with("├ "));
    // depth 2, only child -> ancestor trunk continues, then `└ `.
    assert!(row_prefix(&state, &rows, "c").starts_with("│ └ "));
    // depth 1, last sibling -> `└ ` with no leading spaces.
    assert!(row_prefix(&state, &rows, "e").starts_with("└ "));
    // The root status icon starts in the tree-line column, without indent or connector.
    let root = row_prefix(&state, &rows, "a");
    assert!(!root.starts_with(' '), "{root:?}");
    assert!(!root.starts_with('├') && !root.starts_with('└'), "{root:?}");
}

#[test]
fn branches_stay_connected_across_nested_nodes() {
    // root has two chains of three nested workspaces: a1->a2->a3 and b1->b2->b3.
    let projected = tree(
        vec![
            ws("root", None, AgentStatus::Idle, false, None, None),
            ws("a1", Some("root"), AgentStatus::Idle, false, None, None),
            ws("a2", Some("a1"), AgentStatus::Idle, false, None, None),
            ws("a3", Some("a2"), AgentStatus::Idle, false, None, None),
            ws("b1", Some("root"), AgentStatus::Idle, false, None, None),
            ws("b2", Some("b1"), AgentStatus::Idle, false, None, None),
            ws("b3", Some("b2"), AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let (state, rows) = composed(projected);
    let root = row_prefix(&state, &rows, "root");
    assert!(!root.starts_with(' '), "{root:?}");
    assert!(row_prefix(&state, &rows, "a1").starts_with("├ "));
    assert!(row_prefix(&state, &rows, "a2").starts_with("│ └ "));
    assert!(row_prefix(&state, &rows, "a3").starts_with("│   └ "));
    assert!(row_prefix(&state, &rows, "b1").starts_with("└ "));
    assert!(row_prefix(&state, &rows, "b2").starts_with("  └ "));
    assert!(row_prefix(&state, &rows, "b3").starts_with("    └ "));
}

#[test]
fn collapsed_focused_descendant_keeps_visible_ancestor_trunk() {
    // a has children b and e; b -> c -> d, focus d, b collapsed.
    // b is not last, so its trunk column stays visible beside the hidden path.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("d", Some("c"), AgentStatus::Idle, true, None, None),
            ws("e", Some("a"), AgentStatus::Idle, false, None, None),
        ],
        Some("d"),
    );
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.collapsed_groups.insert("workspace-parent:b".into());
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    let frame = state.compose(106, 24).expect("collapsed frame");
    let rows = frame_rows(&frame);
    assert!(row_prefix(&state, &rows, "d").starts_with("│   └ "));
}

#[test]
fn tabs_are_not_tree_nodes_and_keep_ancestor_trunks_and_block_height() {
    // A -> B (2 tabs, active second), E; B -> C; every workspace has branch for 2 rows.
    let mut projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, true, Some("main"), None),
            ws("b", Some("a"), AgentStatus::Idle, false, Some("main"), None),
            ws("e", Some("a"), AgentStatus::Idle, false, Some("main"), None),
            ws("c", Some("b"), AgentStatus::Idle, false, Some("main"), None),
        ],
        Some("a"),
    );
    let mut tabs = Vec::new();
    for (ws_id, t_id, place, app, focused) in [
        ("a", "a:t1", "root", "pi", true),
        ("a", "a:t2", "notes", "htop", false),
        ("b", "b:t1", "b-one", "vim", true),
        ("b", "b:t2", "b-two", "top", false),
        ("c", "c:t1", "c-one", "sh", false),
        ("e", "e:t1", "e-one", "sh", false),
    ] {
        let mut tab = projected.tabs[0].clone();
        tab.tab_id = t_id.into();
        tab.workspace_id = ws_id.into();
        tab.label = t_id.into();
        tab.custom_label = false;
        tab.focused = focused;
        tab.place = Some(place.into());
        tab.foreground_process = Some(app.into());
        tab.agent_label = None;
        tabs.push(tab);
    }
    projected.tabs = tabs;
    projected.workspaces[0].active_tab_id = "a:t2".into(); // not focused_tab, background multi-pane-free workspace
    projected.workspaces[1].active_tab_id = "b:t2".into();

    let config: Config = toml::from_str(
        "[ui.sidebar.spaces]\nrows = [[\"state_icon\", \"workspace\"], [\"auto_label\"]]",
    )
    .expect("config");
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    let frame = state.compose(106, 24).expect("composed frame");
    let rows = frame_rows(&frame);
    // Depth-first workspace order without tab rows between blocks.
    let hits: Vec<_> = state
        .hits
        .workspaces
        .iter()
        .map(|h| (h.workspace_id.as_str(), h.rect))
        .collect();
    let pos = |id: &str| hits.iter().position(|(h, _)| *h == id).unwrap();
    assert!(pos("a") < pos("b") && pos("b") < pos("c") && pos("c") < pos("e"));
    let b_rect = state
        .hits
        .workspaces
        .iter()
        .find(|h| h.workspace_id == "b")
        .unwrap()
        .rect;
    let e_rect = state
        .hits
        .workspaces
        .iter()
        .find(|h| h.workspace_id == "e")
        .unwrap()
        .rect;
    let c_rect = state
        .hits
        .workspaces
        .iter()
        .find(|h| h.workspace_id == "c")
        .unwrap()
        .rect;
    assert_eq!(b_rect.height, 2);
    assert_eq!(c_rect.y, b_rect.y + 2);
    assert_eq!(e_rect.y, c_rect.y + 2);
    assert_eq!(b_rect.y, state.hits.workspaces[0].rect.y + 2);

    assert!(
        row_prefix(&state, &rows, "b").starts_with("├ "),
        "{:?}",
        row_prefix(&state, &rows, "b")
    );
    assert!(
        row_prefix(&state, &rows, "c").starts_with("│ └ "),
        "{:?}",
        row_prefix(&state, &rows, "c")
    );
    assert!(
        row_prefix(&state, &rows, "e").starts_with("└ "),
        "{:?}",
        row_prefix(&state, &rows, "e")
    );

    // Continuation row of root a has two leading spaces and no branch connector.
    let a_rect = state.hits.workspaces[0].rect;
    let cont = rows[usize::from(a_rect.y + 1)]
        .chars()
        .skip(usize::from(a_rect.x))
        .take(usize::from(a_rect.width))
        .collect::<String>();
    assert!(
        cont.starts_with("  ") && !cont.contains('├') && !cont.contains('└'),
        "{cont:?}"
    );

    // Active second tab label is shown in b's own row, with no child row for b's tab.
    let b_first = &rows[usize::from(b_rect.y)];
    assert!(
        b_first.contains("b-two") || b_first.contains("b-one"),
        "{b_first}"
    );
    assert!(b_first.contains("b-two"), "{b_first}");
    assert!(!rows
        .iter()
        .any(|r| r.contains("└ b-two") || r.contains("│ └ b-two")));
}

#[test]
fn multi_tab_workspace_hit_and_collapse_ignore_tab_rows() {
    let mut projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, true, Some("main"), None),
            ws("b", Some("a"), AgentStatus::Idle, false, Some("main"), None),
            ws("x", None, AgentStatus::Idle, false, None, None),
        ],
        Some("x"),
    );
    let mut tabs = Vec::new();
    for (ws_id, t_id, place, app, focused) in [
        ("a", "a:t1", "herdr", "pi", false),
        ("a", "a:t2", "notes", "htop", true),
        ("b", "b:t1", "child", "vim", false),
        ("x", "x:t1", "out", "sh", true),
    ] {
        let mut tab = snapshot().tabs[0].clone();
        tab.tab_id = t_id.into();
        tab.workspace_id = ws_id.into();
        tab.place = Some(place.into());
        tab.foreground_process = Some(app.into());
        tab.focused = focused;
        tabs.push(tab);
    }
    projected.tabs = tabs;
    projected.workspaces[0].active_tab_id = "a:t2".into();
    projected.focused_tab_id = Some("x:t1".into());

    let (mut state, _) = composed(projected.clone());
    let a_rect = state.hits.workspaces[0].rect;
    assert_eq!(a_rect.height, 2, "{a_rect:?}");
    let b_y = state
        .hits
        .workspaces
        .iter()
        .find(|h| h.workspace_id == "b")
        .unwrap()
        .rect
        .y;
    assert_eq!(b_y, a_rect.y + 2);

    let key = super::super::sidebar::parent_group_key(&projected, 0).expect("group key");
    state.collapsed_groups.insert(key);
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    let frame = state.compose(106, 24).expect("collapsed frame");
    let rows = frame_rows(&frame);
    let visible: Vec<_> = state
        .hits
        .workspaces
        .iter()
        .map(|h| h.workspace_id.as_str())
        .collect();
    assert_eq!(visible, vec!["a", "x"], "{rows:#?}");
    assert_eq!(state.hits.workspaces[0].rect.height, 2);
}
#[test]
fn last_visible_sibling_uses_corner_after_collapse_hides_the_next_sibling() {
    // Parent a has children b and c in that order. Collapsing b's subtree does
    // not hide c, so b keeps `├`; collapsing the parent a hides c and leaves only
    // the focused child b visible, which then uses `└`.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, true, None, None),
            ws("b", Some("a"), AgentStatus::Idle, true, None, None),
            ws("c", Some("a"), AgentStatus::Idle, false, None, None),
        ],
        Some("b"),
    );
    let collapsed = entries(&projected, &["workspace-parent:a"]);
    assert_eq!(collapsed.len(), 2);
    assert_eq!(collapsed[0].0, "a");
    assert_eq!(collapsed[1].0, "b");
    assert!(
        collapsed[1].2,
        "b is the only visible child so it uses the corner"
    );
    assert_eq!(collapsed[1].1, 1);
}

#[test]
fn collapse_shows_focused_descendant_at_original_depth_without_ancestors() {
    // a -> b -> c -> d, focus d, collapse a: only a and d remain.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("d", Some("c"), AgentStatus::Idle, true, None, None),
        ],
        Some("d"),
    );
    let collapsed = entries(&projected, &["workspace-parent:a"]);
    let ids = collapsed
        .iter()
        .map(|(id, _, _, _)| id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["a", "d"]);
    assert_eq!(collapsed[1].1, 3, "d keeps its absolute depth");
    assert!(collapsed[1].2);
}

#[test]
fn multiple_collapsed_ancestors_show_focus_exactly_once() {
    // Focus d while both a and b are collapsed.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("d", Some("c"), AgentStatus::Idle, true, None, None),
        ],
        Some("d"),
    );
    let collapsed = entries(&projected, &["workspace-parent:a", "workspace-parent:b"]);
    let ids = collapsed
        .iter()
        .map(|(id, _, _, _)| id.as_str())
        .collect::<Vec<_>>();
    assert_eq!(ids, ["a", "d"]);
}

#[test]
fn own_status_is_shown_without_descendant_aggregation() {
    // working parent, done child, blocked grandchild -> each own row stays its own.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Working, false, None, None),
            ws("b", Some("a"), AgentStatus::Done, false, None, None),
            ws("c", Some("b"), AgentStatus::Blocked, false, None, None),
        ],
        None,
    );
    let display = entries(&projected, &[]);
    assert_eq!(display[0].3, AgentStatus::Working);
    assert_eq!(display[1].3, AgentStatus::Done);
    assert_eq!(display[2].3, AgentStatus::Blocked);
}

#[test]
fn collapsed_subtree_keeps_own_status_and_descendants_do_not_override() {
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Working, false, None, None),
            ws("b", Some("a"), AgentStatus::Done, false, None, None),
            ws("c", Some("b"), AgentStatus::Done, false, None, None),
        ],
        None,
    );
    // Collapsing a keeps its own status; the deep `done` descendants stay hidden.
    let collapsed = entries(&projected, &["workspace-parent:a"]);
    assert_eq!(collapsed.len(), 1);
    assert_eq!(collapsed[0].3, AgentStatus::Working);

    // unknown / idle / working stay per-row regardless of order.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Unknown, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Working, false, None, None),
        ],
        None,
    );
    let display = entries(&projected, &[]);
    assert_eq!(display[0].3, AgentStatus::Unknown);
    assert_eq!(display[1].3, AgentStatus::Idle);
    assert_eq!(display[2].3, AgentStatus::Working);
}

#[test]
fn worktree_group_rows_keep_own_status_and_order() {
    let projected = tree(
        vec![
            ws(
                "repo",
                None,
                AgentStatus::Working,
                false,
                None,
                Some(ClientShellWorktree {
                    key: "repo".into(),
                    label: "repo".into(),
                    is_linked_worktree: false,
                }),
            ),
            ws(
                "linked",
                None,
                AgentStatus::Blocked,
                false,
                None,
                Some(ClientShellWorktree {
                    key: "repo".into(),
                    label: "repo".into(),
                    is_linked_worktree: true,
                }),
            ),
            ws("child", Some("repo"), AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let display = entries(&projected, &[]);
    // repo, then linked, then child at depth 1; each shows its own status.
    assert_eq!(display[0].0, "repo");
    assert_eq!(display[0].3, AgentStatus::Working);
    assert_eq!(display[1].0, "linked");
    assert_eq!(display[1].1, 1);
    assert_eq!(display[1].3, AgentStatus::Blocked);
    assert_eq!(display[2].0, "child");
    assert_eq!(display[2].1, 1);
    assert_eq!(display[2].3, AgentStatus::Idle);
}

#[test]
fn nested_continuation_row_has_two_spaces_per_depth_without_connector() {
    // A depth-2 node with a second configured row (state text) draws its
    // continuation as `2 × depth` spaces with no branch or bar.
    let mut config = Config::default();
    config.ui.sidebar.spaces.rows = vec![
        vec![
            crate::config::SpaceSidebarToken::StateIcon,
            crate::config::SpaceSidebarToken::Workspace,
        ],
        vec![crate::config::SpaceSidebarToken::StateText],
    ];
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    let frame = state.compose(106, 24).expect("frame");
    let rows = frame_rows(&frame);
    let c = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "c")
        .expect("c hit");
    let first = &rows[usize::from(c.rect.y)];
    let second = rows[usize::from(c.rect.y + 1)]
        .chars()
        .skip(usize::from(c.rect.x))
        .collect::<String>();
    assert!(first.contains("└ ") || first.contains("├ "));
    assert!(second.starts_with("    "), "{second:?}");
    assert!(
        !second.starts_with("    ├")
            && !second.starts_with("    └")
            && !second.starts_with("    │")
    );
}

#[test]
fn multirow_branch_keeps_trunk_bars() {
    let mut config = Config::default();
    config.ui.sidebar.spaces.rows = vec![
        vec![
            crate::config::SpaceSidebarToken::StateIcon,
            crate::config::SpaceSidebarToken::Workspace,
        ],
        vec![crate::config::SpaceSidebarToken::StateText],
    ];
    // a children b,e; b children c,d. Both b and c have following siblings.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("d", Some("b"), AgentStatus::Idle, false, None, None),
            ws("e", Some("a"), AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&config));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    let frame = state.compose(106, 24).expect("frame");
    let rows = frame_rows(&frame);
    let c = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "c")
        .expect("c hit");
    let line = |row: u16| {
        rows[usize::from(row)]
            .chars()
            .skip(usize::from(c.rect.x))
            .collect::<String>()
    };
    assert!(line(c.rect.y).starts_with("│ ├ "), "{:?}", line(c.rect.y));
    assert!(
        line(c.rect.y + 1).starts_with("│ │ "),
        "{:?}",
        line(c.rect.y + 1)
    );
}

#[test]
fn nested_node_drag_does_not_emit_a_move_command() {
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("x", None, AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    state.compose(106, 24).expect("tree");
    let c = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "c")
        .expect("c hit")
        .rect;
    let x = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "x")
        .expect("x hit")
        .rect;
    state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Down(MouseButton::Left),
        column: c.x + 2,
        row: c.y,
        modifiers: KeyModifiers::empty(),
    })]);
    let drag = state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
        kind: MouseEventKind::Drag(MouseButton::Left),
        column: x.x + 2,
        row: x.bottom() - 1,
        modifiers: KeyModifiers::empty(),
    })]);
    let no_move = |outcome: &ClientShellInput| {
        outcome.actions.iter().all(|action| {
            !matches!(
                action,
                ClientShellAction::Endpoint { request, .. }
                    if matches!(
                        request.method,
                        crate::api::schema::Method::WorkspaceMove(_)
                            | crate::api::schema::Method::WorkspaceMoveBlock(_)
                    )
            )
        })
    };
    assert!(no_move(&drag));
    assert!(state.chrome_drag.is_none());
    let release =
        state.handle_raw_events(vec![RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind: MouseEventKind::Up(MouseButton::Left),
            column: x.x + 2,
            row: x.bottom() - 1,
            modifiers: KeyModifiers::empty(),
        })]);
    assert!(no_move(&release));
}

#[test]
fn move_key_binds_a_nested_node_with_its_subtree() {
    // p has children b (with child c) and e. Focusing b and pressing Down moves
    // the `[b, c]` block among p's children.
    let projected = tree(
        vec![
            ws("p", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("p"), AgentStatus::Idle, true, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("e", Some("p"), AgentStatus::Idle, false, None, None),
        ],
        Some("b"),
    );
    let (mut state, _) = composed(projected);
    let mut outcome = ClientShellInput::default();
    state.record_binding(
        crate::input::KeybindMatch::Action(crate::input::KeybindAction::MoveWorkspaceDown),
        &mut outcome,
    );
    assert!(matches!(
        &outcome.actions[..],
        [ClientShellAction::Endpoint { request, .. }]
            if matches!(
                &request.method,
                crate::api::schema::Method::WorkspaceMoveBlock(params)
                    if params.workspace_ids == ["b", "c"] && params.before_workspace_id.is_none()
            )
    ));
}

#[test]
fn root_drag_moves_whole_subtree_including_grandchildren() {
    // a has child b, b has child c, and x is an unrelated root. Dragging a
    // below x must move a, b and c as one block, not just a and b.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Idle, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("x", None, AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let (mut state, _) = composed(projected);
    let a = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "a")
        .expect("a hit")
        .rect;
    let x = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "x")
        .expect("x hit")
        .rect;
    let mouse = |kind, column, row| {
        RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        })
    };
    state.handle_raw_events(vec![mouse(
        MouseEventKind::Down(MouseButton::Left),
        a.x + 2,
        a.y,
    )]);
    state.handle_raw_events(vec![mouse(
        MouseEventKind::Drag(MouseButton::Left),
        x.x + 2,
        x.bottom(),
    )]);
    let moved = state.handle_raw_events(vec![mouse(
        MouseEventKind::Up(MouseButton::Left),
        x.x + 2,
        x.bottom(),
    )]);
    assert!(matches!(
        &moved.actions[..],
        [ClientShellAction::Endpoint { request, .. }]
            if matches!(
                &request.method,
                crate::api::schema::Method::WorkspaceMoveBlock(params)
                    if params.workspace_ids == ["a", "b", "c"]
                        && params.before_workspace_id.is_none()
            )
    ));
}

#[test]
fn root_drag_moves_worktree_group_with_deep_subtree() {
    // a is the root of a worktree group with linked child l and an explicit
    // subtree b -> c; x is an unrelated root. Dragging a below x must move the
    // whole group and the whole explicit subtree as one block.
    let root_worktree = || ClientShellWorktree {
        key: "repo".into(),
        label: "repo".into(),
        is_linked_worktree: false,
    };
    let linked_worktree = || ClientShellWorktree {
        key: "repo".into(),
        label: "repo".into(),
        is_linked_worktree: true,
    };
    let projected = tree(
        vec![
            ws(
                "a",
                None,
                AgentStatus::Idle,
                false,
                None,
                Some(root_worktree()),
            ),
            ws(
                "l",
                None,
                AgentStatus::Idle,
                false,
                None,
                Some(linked_worktree()),
            ),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Idle, false, None, None),
            ws("x", None, AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let (mut state, _) = composed(projected);
    let a = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "a")
        .expect("a hit")
        .rect;
    let x = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "x")
        .expect("x hit")
        .rect;
    let mouse = |kind, column, row| {
        RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        })
    };
    state.handle_raw_events(vec![mouse(
        MouseEventKind::Down(MouseButton::Left),
        a.x + 2,
        a.y,
    )]);
    state.handle_raw_events(vec![mouse(
        MouseEventKind::Drag(MouseButton::Left),
        x.x + 2,
        x.bottom(),
    )]);
    let moved = state.handle_raw_events(vec![mouse(
        MouseEventKind::Up(MouseButton::Left),
        x.x + 2,
        x.bottom(),
    )]);
    assert!(matches!(
        &moved.actions[..],
        [ClientShellAction::Endpoint { request, .. }]
            if matches!(
                &request.method,
                crate::api::schema::Method::WorkspaceMoveBlock(params)
                    if params.workspace_ids == ["a", "l", "b", "c"]
                        && params.before_workspace_id.is_none()
            )
    ));
}

#[test]
fn root_drag_preserves_snapshot_order_when_child_precedes_parent() {
    // C(parent→P) then P then X. Block [C,P] — child C has smaller index.
    // Old code put source first → ["P","C"]; spec says snapshot order → ["C","P"].
    let projected = tree(
        vec![
            ws("c", Some("p"), AgentStatus::Idle, false, None, None),
            ws("p", None, AgentStatus::Idle, false, None, None),
            ws("x", None, AgentStatus::Idle, false, None, None),
        ],
        None,
    );
    let (mut state, _) = composed(projected);
    let p = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "p")
        .expect("p hit")
        .rect;
    let x = state
        .hits
        .workspaces
        .iter()
        .find(|hit| hit.workspace_id == "x")
        .expect("x hit")
        .rect;
    let mouse = |kind, column, row| {
        RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind,
            column,
            row,
            modifiers: KeyModifiers::empty(),
        })
    };
    state.handle_raw_events(vec![mouse(
        MouseEventKind::Down(MouseButton::Left),
        p.x + 2,
        p.y,
    )]);
    state.handle_raw_events(vec![mouse(
        MouseEventKind::Drag(MouseButton::Left),
        x.x + 2,
        x.bottom(),
    )]);
    let moved = state.handle_raw_events(vec![mouse(
        MouseEventKind::Up(MouseButton::Left),
        x.x + 2,
        x.bottom(),
    )]);
    // Red: old code emits ["p","c"]. Green: snapshot order ["c","p"].
    assert!(matches!(
        &moved.actions[..],
        [ClientShellAction::Endpoint { request, .. }]
            if matches!(
                &request.method,
                crate::api::schema::Method::WorkspaceMoveBlock(params)
                    if params.workspace_ids == ["c", "p"]
                        && params.before_workspace_id.is_none()
            )
    ));
}

fn symbol_config() -> Config {
    let mut config = Config::default();
    config.ui.status_indicators = crate::config::StatusIndicatorStyle::Symbols;
    config
}

fn framed(snapshot: ClientShellSnapshot) -> (ClientShellState, Vec<String>) {
    framed_with_collapsed(snapshot, &[])
}

fn framed_with_collapsed(
    snapshot: ClientShellSnapshot,
    collapsed: &[&str],
) -> (ClientShellState, Vec<String>) {
    // Round-trip through the public snapshot JSON so the check only relies on
    // the wire snapshot fields and the composed frame.
    let wire = serde_json::to_string(&snapshot).expect("snapshot JSON");
    let snapshot: ClientShellSnapshot = serde_json::from_str(&wire).expect("snapshot decode");
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&symbol_config()));
    state.set_snapshot(Box::new(snapshot));
    state.set_pane_surface(surface());
    let endpoint = state.active_endpoint_id.clone();
    for key in collapsed {
        state.toggle_collapsed_group(&endpoint, (*key).to_owned());
    }
    let frame = state.compose(106, 24).expect("composed frame");
    let rows = frame_rows(&frame);
    (state, rows)
}

fn row_status(state: &ClientShellState, rows: &[String], id: &str) -> AgentStatus {
    let prefix = row_prefix(state, rows, id);
    let icon = prefix
        .chars()
        .find(|symbol| matches!(symbol, '×' | '◐' | '✓' | '○' | '·'))
        .unwrap_or_else(|| panic!("no status icon for {id} in {prefix:?}"));
    match icon {
        '×' => AgentStatus::Blocked,
        '◐' => AgentStatus::Working,
        '✓' => AgentStatus::Done,
        '○' => AgentStatus::Idle,
        '·' => AgentStatus::Unknown,
        _ => unreachable!(),
    }
}

fn visible_workspace_ids(state: &ClientShellState) -> Vec<String> {
    state
        .hits
        .workspaces
        .iter()
        .map(|hit| hit.workspace_id.clone())
        .collect()
}

fn worktree(key: &str, linked: bool) -> ClientShellWorktree {
    ClientShellWorktree {
        key: key.into(),
        label: key.into(),
        is_linked_worktree: linked,
    }
}

fn tab_for(workspace: &str, tab_id: &str, number: usize, status: AgentStatus) -> ClientShellTab {
    ClientShellTab {
        tab_id: tab_id.into(),
        workspace_id: workspace.into(),
        number,
        label: number.to_string(),
        custom_label: false,
        zoomed: false,
        focused: number == 1,
        agent_status: status,
        place: None,
        agent_label: None,
        foreground_process: None,
    }
}

fn pane_for(workspace: &str, tab_id: &str, pane_id: &str) -> ClientShellPane {
    ClientShellPane {
        pane_id: pane_id.into(),
        workspace_id: workspace.into(),
        tab_id: tab_id.into(),
        label: None,
        cwd: Some("/repo".into()),
        foreground_cwd: Some("/repo".into()),
        foreground_process: None,
        focused: true,
        right_click_passthrough: false,
    }
}

fn agent_for(
    workspace: &str,
    tab_id: &str,
    pane_id: &str,
    status: AgentStatus,
    sequence: u64,
) -> ClientShellAgent {
    ClientShellAgent {
        pane_id: pane_id.into(),
        workspace_id: workspace.into(),
        tab_id: tab_id.into(),
        name: None,
        display_agent: None,
        agent: Some("pi".into()),
        title: None,
        terminal_title: None,
        terminal_title_stripped: None,
        agent_status: status,
        state_change_seq: sequence,
        state_labels: Vec::new(),
        tokens: Vec::new(),
        focused: false,
    }
}

#[test]
fn spaces_rows_show_own_idle_and_done_while_child_works() {
    for own in [AgentStatus::Idle, AgentStatus::Done] {
        let projected = tree(
            vec![
                ws("a", None, own, false, None, None),
                ws("b", Some("a"), AgentStatus::Working, false, None, None),
            ],
            None,
        );
        let (state, rows) = framed(projected);
        assert_eq!(row_status(&state, &rows, "a"), own);
        assert_eq!(row_status(&state, &rows, "b"), AgentStatus::Working);
    }
}

#[test]
fn spaces_rows_show_own_working_under_blocked_and_done_descendants_including_collapsed() {
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Working, false, None, None),
            ws("b", Some("a"), AgentStatus::Done, false, None, None),
            ws("c", Some("b"), AgentStatus::Blocked, false, None, None),
        ],
        None,
    );
    let (state, rows) = framed(projected.clone());
    assert_eq!(row_status(&state, &rows, "a"), AgentStatus::Working);
    assert_eq!(row_status(&state, &rows, "b"), AgentStatus::Done);
    assert_eq!(row_status(&state, &rows, "c"), AgentStatus::Blocked);

    let (collapsed, rows) = framed_with_collapsed(projected, &["workspace-parent:a"]);
    assert_eq!(visible_workspace_ids(&collapsed), ["a"]);
    assert_eq!(row_status(&collapsed, &rows, "a"), AgentStatus::Working);
}

#[test]
fn spaces_rows_do_not_inherit_active_descendants() {
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Unknown, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Working, false, None, None),
        ],
        None,
    );
    let (state, rows) = framed(projected);
    assert_eq!(row_status(&state, &rows, "a"), AgentStatus::Unknown);
    assert_eq!(row_status(&state, &rows, "b"), AgentStatus::Idle);
    assert_eq!(row_status(&state, &rows, "c"), AgentStatus::Working);
}

#[test]
fn spaces_rows_keep_independent_sibling_statuses() {
    let projected = tree(
        vec![
            ws("p", None, AgentStatus::Unknown, false, None, None),
            ws("b", Some("p"), AgentStatus::Blocked, false, None, None),
            ws("c", Some("p"), AgentStatus::Working, false, None, None),
        ],
        None,
    );
    let (state, rows) = framed(projected);
    assert_eq!(row_status(&state, &rows, "p"), AgentStatus::Unknown);
    assert_eq!(row_status(&state, &rows, "b"), AgentStatus::Blocked);
    assert_eq!(row_status(&state, &rows, "c"), AgentStatus::Working);
}

#[test]
fn spaces_rows_use_priority_of_own_agents_across_tabs() {
    let mut projected = tree(
        vec![ws("a", None, AgentStatus::Unknown, true, None, None)],
        Some("a"),
    );
    projected.tabs = vec![
        tab_for("a", "a:t1", 1, AgentStatus::Working),
        tab_for("a", "a:t2", 2, AgentStatus::Blocked),
    ];
    projected.panes = vec![pane_for("a", "a:t1", "a:p1"), pane_for("a", "a:t2", "a:p2")];
    projected.agents = vec![
        agent_for("a", "a:t1", "a:p1", AgentStatus::Working, 1),
        agent_for("a", "a:t2", "a:p2", AgentStatus::Blocked, 2),
    ];
    projected.focused_tab_id = Some("a:t1".into());
    projected.focused_pane_id = Some("a:p1".into());
    let (state, rows) = framed(projected);
    assert_eq!(row_status(&state, &rows, "a"), AgentStatus::Blocked);
}

#[test]
fn worktree_group_rows_show_own_statuses_in_group_order() {
    let projected = tree(
        vec![
            ws(
                "repo",
                None,
                AgentStatus::Working,
                false,
                None,
                Some(worktree("repo", false)),
            ),
            ws(
                "linked",
                None,
                AgentStatus::Blocked,
                false,
                None,
                Some(worktree("repo", true)),
            ),
            ws("child", Some("repo"), AgentStatus::Done, false, None, None),
        ],
        None,
    );
    let (state, rows) = framed(projected);
    assert_eq!(visible_workspace_ids(&state), ["repo", "linked", "child"]);
    assert_eq!(row_status(&state, &rows, "repo"), AgentStatus::Working);
    assert_eq!(row_status(&state, &rows, "linked"), AgentStatus::Blocked);
    assert_eq!(row_status(&state, &rows, "child"), AgentStatus::Done);
    let repo_row = row_prefix(&state, &rows, "repo");
    assert!(repo_row.starts_with("◐"), "{repo_row:?}");
    assert!(row_prefix(&state, &rows, "linked").starts_with("├ "));
    assert!(row_prefix(&state, &rows, "child").starts_with("└ "));
}

#[test]
fn collapsed_worktree_group_shows_root_and_focused_descendant_own_statuses() {
    let projected = tree(
        vec![
            ws(
                "repo",
                None,
                AgentStatus::Working,
                false,
                None,
                Some(worktree("repo", false)),
            ),
            ws(
                "linked",
                None,
                AgentStatus::Blocked,
                false,
                None,
                Some(worktree("repo", true)),
            ),
            ws("mid", Some("repo"), AgentStatus::Idle, false, None, None),
            ws("deep", Some("mid"), AgentStatus::Done, true, None, None),
        ],
        Some("deep"),
    );
    let (collapsed, rows) = framed_with_collapsed(projected.clone(), &["repo"]);
    assert_eq!(visible_workspace_ids(&collapsed), ["repo", "deep"]);
    assert_eq!(row_status(&collapsed, &rows, "repo"), AgentStatus::Working);
    assert_eq!(row_status(&collapsed, &rows, "deep"), AgentStatus::Done);

    let mut unfocused = projected;
    unfocused.focused_workspace_id = None;
    for workspace in &mut unfocused.workspaces {
        workspace.focused = false;
    }
    let (collapsed, rows) = framed_with_collapsed(unfocused, &["repo"]);
    assert_eq!(visible_workspace_ids(&collapsed), ["repo"]);
    assert_eq!(row_status(&collapsed, &rows, "repo"), AgentStatus::Working);
}

#[test]
fn spaces_parent_status_survives_child_changes_close_and_sibling_appearance() {
    let initial = tree(
        vec![
            ws("a", None, AgentStatus::Idle, true, None, None),
            ws("b", Some("a"), AgentStatus::Working, false, None, None),
        ],
        Some("a"),
    );
    let (state, rows) = framed(initial.clone());
    assert_eq!(row_status(&state, &rows, "a"), AgentStatus::Idle);
    assert_eq!(row_status(&state, &rows, "b"), AgentStatus::Working);

    let mut changed = initial.clone();
    changed.revision += 1;
    changed.workspaces[1].agent_status = AgentStatus::Blocked;
    let (state, rows) = framed(changed.clone());
    assert_eq!(row_status(&state, &rows, "a"), AgentStatus::Idle);
    assert_eq!(row_status(&state, &rows, "b"), AgentStatus::Blocked);

    let mut with_sibling_and_group = changed.clone();
    with_sibling_and_group.revision += 1;
    with_sibling_and_group
        .workspaces
        .push(ws("s", None, AgentStatus::Blocked, false, None, None));
    with_sibling_and_group.workspaces.push(ws(
        "repo",
        None,
        AgentStatus::Working,
        false,
        None,
        Some(worktree("repo", false)),
    ));
    with_sibling_and_group.workspaces.push(ws(
        "linked",
        None,
        AgentStatus::Blocked,
        false,
        None,
        Some(worktree("repo", true)),
    ));
    let (state, rows) = framed(with_sibling_and_group.clone());
    assert_eq!(row_status(&state, &rows, "a"), AgentStatus::Idle);
    assert_eq!(row_status(&state, &rows, "b"), AgentStatus::Blocked);
    assert_eq!(row_status(&state, &rows, "s"), AgentStatus::Blocked);
    assert_eq!(row_status(&state, &rows, "repo"), AgentStatus::Working);
    assert_eq!(row_status(&state, &rows, "linked"), AgentStatus::Blocked);

    let mut closed = with_sibling_and_group;
    closed.revision += 1;
    closed
        .workspaces
        .retain(|workspace| workspace.workspace_id != "b");
    let (state, rows) = framed(closed);
    assert!(!visible_workspace_ids(&state).contains(&"b".to_owned()));
    assert_eq!(row_status(&state, &rows, "a"), AgentStatus::Idle);
    assert_eq!(row_status(&state, &rows, "s"), AgentStatus::Blocked);
    assert_eq!(row_status(&state, &rows, "repo"), AgentStatus::Working);
    assert_eq!(row_status(&state, &rows, "linked"), AgentStatus::Blocked);
}
