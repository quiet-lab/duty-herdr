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
    // depth 2, only child -> two spaces before `└ `.
    assert!(row_prefix(&state, &rows, "c").starts_with("  └ "));
    // depth 1, last sibling -> `└ ` with no leading spaces.
    assert!(row_prefix(&state, &rows, "e").starts_with("└ "));
    // A root carries no branch connector.
    assert!(
        !row_prefix(&state, &rows, "a").starts_with("├")
            && !row_prefix(&state, &rows, "a").starts_with("└")
    );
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
fn aggregated_status_uses_the_priority_order() {
    // working parent, done child, blocked grandchild -> blocked.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Working, false, None, None),
            ws("b", Some("a"), AgentStatus::Done, false, None, None),
            ws("c", Some("b"), AgentStatus::Blocked, false, None, None),
        ],
        None,
    );
    let display = entries(&projected, &[]);
    assert_eq!(display[0].3, AgentStatus::Blocked);
    assert_eq!(display[1].3, AgentStatus::Blocked);
    assert_eq!(display[2].3, AgentStatus::Blocked);
}

#[test]
fn collapsed_subtree_still_aggregates_and_unknown_idle_working_pick_working() {
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Working, false, None, None),
            ws("b", Some("a"), AgentStatus::Done, false, None, None),
            ws("c", Some("b"), AgentStatus::Done, false, None, None),
        ],
        None,
    );
    // Collapsing a does not downgrade the deep `done` aggregate.
    let collapsed = entries(&projected, &["workspace-parent:a"]);
    assert_eq!(collapsed[0].3, AgentStatus::Done);

    // unknown / idle / working subtree aggregates to working regardless of order.
    let projected = tree(
        vec![
            ws("a", None, AgentStatus::Unknown, false, None, None),
            ws("b", Some("a"), AgentStatus::Idle, false, None, None),
            ws("c", Some("b"), AgentStatus::Working, false, None, None),
        ],
        None,
    );
    let display = entries(&projected, &[]);
    assert_eq!(display[0].3, AgentStatus::Working);
}

#[test]
fn worktree_group_root_aggregates_linked_worktree() {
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
    // repo, then linked, then child at depth 1.
    assert_eq!(display[0].3, AgentStatus::Blocked);
    assert_eq!(display[0].0, "repo");
    assert_eq!(display[1].0, "linked");
    assert_eq!(display[1].1, 1);
    assert_eq!(display[2].0, "child");
    assert_eq!(display[2].1, 1);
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
