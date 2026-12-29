use super::*;

/// One workspace with a manual label, symbol `@`, and label facts in its
/// first tab: Git place `herdr`, foreground process `nvim`.
fn labelled_snapshot() -> ClientShellSnapshot {
    let mut projected = snapshot();
    let workspace = &mut projected.workspaces[0];
    workspace.label = "mine".into();
    workspace.custom_label = true;
    workspace.tokens = vec![("symbol".into(), "@".into())];
    let tab = &mut projected.tabs[0];
    tab.place = Some("herdr".into());
    tab.foreground_process = Some("nvim".into());
    projected
}

fn with_second_tab(mut projected: ClientShellSnapshot, active: bool) -> ClientShellSnapshot {
    let mut second = projected.tabs[0].clone();
    second.tab_id = "tab_2".into();
    second.number = 2;
    second.label = "2".into();
    second.custom_label = false;
    second.focused = active;
    second.place = Some("notes".into());
    second.foreground_process = Some("htop".into());
    projected.tabs[0].focused = !active;
    projected.tabs.push(second);
    if active {
        projected.workspaces[0].active_tab_id = "tab_2".into();
        projected.focused_tab_id = Some("tab_2".into());
    }
    projected
}

fn agent(tab_id: &str, display_agent: &str) -> ClientShellAgent {
    ClientShellAgent {
        pane_id: "pane_1".into(),
        workspace_id: "ws_1".into(),
        tab_id: tab_id.into(),
        name: None,
        display_agent: Some(display_agent.into()),
        agent: Some("claude".into()),
        title: None,
        terminal_title: None,
        terminal_title_stripped: None,
        agent_status: AgentStatus::Working,
        state_change_seq: 1,
        state_labels: Vec::new(),
        tokens: Vec::new(),
        focused: true,
    }
}

fn compose_text(
    config: &Config,
    projected: ClientShellSnapshot,
) -> (ClientShellState, Vec<String>) {
    let mut state = ClientShellState::new(ClientShellConfig::from_config(config));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    let frame = state.compose(106, 24).expect("composed frame");
    let rows = frame_rows(&frame);
    (state, rows)
}

fn line_with<'a>(rows: &'a [String], needle: &str) -> &'a str {
    rows.iter()
        .find(|row| row.contains(needle))
        .unwrap_or_else(|| panic!("missing row with {needle}: {rows:#?}"))
}

#[test]
fn workspace_token_hides_manual_label_without_agent_and_shows_place_and_process() {
    let config = Config::default();
    let (_, rows) = compose_text(&config, labelled_snapshot());
    line_with(&rows, "@ herdr · nvim");
    assert!(!rows.iter().any(|row| row.contains("mine")));
}

#[test]
fn workspace_token_shows_manual_label_while_agent_lives_in_first_tab() {
    let mut projected = labelled_snapshot();
    projected.tabs[0].agent_label = Some("opus".into());
    projected.agents.push(agent("tab_1", "opus"));
    let config = Config::default();
    // The workspace row shows the manual label; tab labels keep the tab rule.
    let (state, rows) = compose_text(&config, projected.clone());
    let block = state.hits.workspaces[0].rect;
    let workspace_row = rows[usize::from(block.y)]
        .chars()
        .take(usize::from(block.width))
        .collect::<String>();
    assert!(workspace_row.contains("mine"), "{workspace_row}");
    assert!(!workspace_row.contains("@ herdr"), "{workspace_row}");

    // Without a manual label the app is the agent, not the foreground process.
    projected.workspaces[0].custom_label = false;
    projected.workspaces[0].label = "herdr".into();
    let (_, rows) = compose_text(&config, projected);
    line_with(&rows, "@ herdr · opus");
}

#[test]
fn space_tokens_compose_symbol_place_app_and_auto_label() {
    let config: Config = toml::from_str(
        r#"
[ui.sidebar.spaces]
rows = [["place", "app"], ["auto_label"]]
"#,
    )
    .expect("config");
    let mut projected = labelled_snapshot();
    projected.tabs[0].place = Some("notes".into());
    let (_, rows) = compose_text(&config, projected);
    line_with(&rows, "notes · nvim");
    line_with(&rows, "@ notes · nvim");
}

#[test]
fn active_tab_shares_single_workspace_row_and_keeps_hits_aligned() {
    let config = Config::default();
    let (state, rows) = compose_text(&config, with_second_tab(labelled_snapshot(), false));
    assert!(!rows.iter().any(|row| row.contains("└ ")));
    let single = state.hits.workspaces[0].rect;
    assert!(rows[usize::from(single.y)].contains("@ herdr · nvim"));

    let (mut state, rows) = compose_text(&config, with_second_tab(labelled_snapshot(), true));
    let block = state.hits.workspaces[0].rect;
    assert_eq!(block.y, single.y);
    assert_eq!(block.height, single.height);
    let sidebar = |row: u16| -> String {
        rows[usize::from(row)]
            .chars()
            .take(usize::from(block.width))
            .collect()
    };
    assert!(
        sidebar(block.y).contains("@ notes · htop"),
        "{}",
        sidebar(block.y)
    );
    assert!(!rows.iter().any(|row| row.contains("└ @")));
    assert!(
        sidebar(block.y + 1).contains("main"),
        "{}",
        sidebar(block.y + 1)
    );

    // A click on any configured row of the block focuses the workspace.
    let click = |kind, row| {
        RawInputEvent::Mouse(crossterm::event::MouseEvent {
            kind,
            column: 8,
            row,
            modifiers: KeyModifiers::empty(),
        })
    };
    state.handle_raw_events(vec![click(
        MouseEventKind::Down(MouseButton::Left),
        block.y + 1,
    )]);
    let up = state.handle_raw_events(vec![click(
        MouseEventKind::Up(MouseButton::Left),
        block.y + 1,
    )]);
    let [ClientShellAction::Endpoint { request, .. }] = &up.actions[..] else {
        panic!(
            "workspace row click should focus the workspace: {:?}",
            up.actions
        );
    };
    assert!(matches!(
        &request.method,
        crate::api::schema::Method::WorkspaceFocus(target) if target.workspace_id == "ws_1"
    ));
}

#[test]
fn active_tab_manual_label_in_workspace_row_needs_live_agent_in_that_tab() {
    let mut projected = with_second_tab(labelled_snapshot(), true);
    projected.tabs[1].label = "review".into();
    projected.tabs[1].custom_label = true;
    let config = Config::default();
    let (single_state, _) = compose_text(&config, with_second_tab(labelled_snapshot(), false));
    let single_height = single_state.hits.workspaces[0].rect.height;
    let (state, rows) = compose_text(&config, projected.clone());
    let block = state.hits.workspaces[0].rect;
    assert_eq!(block.height, single_height);
    let first_row = &rows[usize::from(block.y)];
    assert!(first_row.contains("@ notes · htop"), "{first_row}");
    assert!(!first_row.contains("review"), "{first_row}");
    assert!(!first_row.contains("mine"), "{first_row}");

    projected.tabs[1].agent_label = Some("opus".into());
    let (state, rows) = compose_text(&config, projected);
    let block = state.hits.workspaces[0].rect;
    assert_eq!(block.height, single_height);
    let first_row = &rows[usize::from(block.y)];
    assert!(first_row.contains("review"), "{first_row}");
    assert!(!first_row.contains("@ notes"), "{first_row}");
}

#[test]
fn tab_bar_labels_follow_the_shared_rule() {
    let mut projected = with_second_tab(labelled_snapshot(), true);
    projected.tabs[0].label = "main".into();
    projected.tabs[0].custom_label = true;
    let config = Config::default();
    let (_, rows) = compose_text(&config, projected.clone());
    let bar = &rows[0];
    assert!(bar.contains("@ herdr · nvim"), "{bar}");
    assert!(bar.contains("@ notes · htop"), "{bar}");
    assert!(!bar.contains("main"), "{bar}");

    projected.tabs[0].agent_label = Some("opus".into());
    let (_, rows) = compose_text(&config, projected);
    assert!(rows[0].contains("main"), "{}", rows[0]);
}

fn agent_tab_tokens(projected: &ClientShellSnapshot) -> Vec<String> {
    agent_tab_tokens_in(projected, r#"rows = [["state_icon", "tab"]]"#)
}

/// Resolved tokens of every agent row for `[ui.sidebar.agents]` body `rows`,
/// as `tab:<text>` and `workspace:<text>` strings, one list per row.
fn agent_row_tokens_in(projected: &ClientShellSnapshot, rows: &str) -> Vec<Vec<String>> {
    let config: Config = toml::from_str(&format!("[ui.sidebar.agents]\n{rows}\n")).expect("config");
    let shell_config = ClientShellConfig::from_config(&config);
    let labels = super::super::labels::SnapshotLabels::new(projected);
    super::super::agent_sidebar::agent_rows(
        super::super::labels::LabeledSnapshot::new(projected, Some(&labels)),
        &shell_config,
        None,
    )
    .into_iter()
    .flat_map(|row| row.rows)
    .map(|row| {
        row.into_iter()
            .filter_map(|token| match token.kind {
                crate::ui::ResolvedTokenKind::Tab(label) => Some(format!("tab:{label}")),
                crate::ui::ResolvedTokenKind::Workspace(label) => {
                    Some(format!("workspace:{label}"))
                }
                _ => None,
            })
            .collect()
    })
    .collect()
}

fn agent_tab_tokens_in(projected: &ClientShellSnapshot, rows: &str) -> Vec<String> {
    let config: Config = toml::from_str(&format!("[ui.sidebar.agents]\n{rows}\n")).expect("config");
    let shell_config = ClientShellConfig::from_config(&config);
    let labels = super::super::labels::SnapshotLabels::new(projected);
    super::super::agent_sidebar::agent_rows(
        super::super::labels::LabeledSnapshot::new(projected, Some(&labels)),
        &shell_config,
        None,
    )
    .into_iter()
    .flat_map(|row| row.rows.into_iter().flatten())
    .filter_map(|token| match token.kind {
        crate::ui::ResolvedTokenKind::Tab(label) => Some(label),
        _ => None,
    })
    .collect()
}

#[test]
fn agent_panel_tab_token_follows_the_shared_rule() {
    let mut projected = with_second_tab(labelled_snapshot(), false);
    projected.tabs[0].agent_label = Some("opus".into());
    projected.agents.push(agent("tab_1", "opus"));
    assert_eq!(agent_tab_tokens(&projected), vec!["@ herdr · opus"]);

    projected.tabs[0].label = "review".into();
    projected.tabs[0].custom_label = true;
    assert_eq!(agent_tab_tokens(&projected), vec!["review"]);
}

#[test]
fn lone_tab_without_manual_label_shows_workspace_label_in_tab_token() {
    let mut projected = labelled_snapshot();
    projected.tabs[0].agent_label = Some("opus".into());
    projected.agents.push(agent("tab_1", "opus"));
    // Same text as the `workspace` token of the spaces row.
    assert_eq!(agent_tab_tokens(&projected), vec!["mine"]);

    // Workspace without a manual label: its automatic label.
    projected.workspaces[0].custom_label = false;
    assert_eq!(agent_tab_tokens(&projected), vec!["@ herdr · opus"]);
    projected.workspaces[0].custom_label = true;

    // Navigator: the lone pane row names its workspace, not the tab.
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected.clone()));
    state.open_navigator_overlay();
    let Some(ClientShellOverlay::Navigator(navigator)) = state.overlay.as_ref() else {
        panic!("expected navigator");
    };
    let found =
        render::client_navigator_rows(&state.endpoints, &state.active_endpoint_id, navigator);
    let pane = found
        .iter()
        .find(|row| matches!(row.target, ClientNavigatorTarget::Pane { .. }))
        .expect("pane row");
    assert_eq!(pane.label, "mine");

    // Mobile switcher: neither the agent detail nor the tab list repeats the
    // workspace through the lone tab's automatic label.
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected.clone()));
    state.set_pane_surface(surface());
    state.mode = ClientShellMode::Navigate;
    let rows = frame_rows(&state.compose(44, 20).expect("mobile switcher"));
    let switcher = rows[2..].join("\n");
    assert!(!switcher.contains("@ herdr · opus"), "{switcher}");
    assert!(switcher.contains("tab 1"), "{switcher}");

    // A manual label on the lone tab is still shown.
    projected.tabs[0].label = "review".into();
    projected.tabs[0].custom_label = true;
    assert_eq!(agent_tab_tokens(&projected), vec!["review"]);
}

#[test]
fn tab_fallback_is_hidden_in_a_row_with_the_workspace_token() {
    let mut projected = labelled_snapshot();
    projected.tabs[0].agent_label = Some("opus".into());
    projected.agents.push(agent("tab_1", "opus"));

    // The workspace token already shows the label: `tab` stays empty.
    assert_eq!(
        agent_row_tokens_in(&projected, r#"rows = [["state_icon", "workspace", "tab"]]"#),
        vec![vec!["workspace:mine".to_string()]]
    );
    // The composition is checked per row, not across the agent's rows.
    assert_eq!(
        agent_row_tokens_in(&projected, r#"rows = [["workspace"], ["tab"]]"#),
        vec![
            vec!["workspace:mine".to_string()],
            vec!["tab:mine".to_string()]
        ]
    );
    // Without a workspace token in the row the fallback stays.
    assert_eq!(
        agent_row_tokens_in(&projected, r#"rows = [["state_icon", "tab"]]"#),
        vec![vec!["tab:mine".to_string()]]
    );

    // A manual tab label is shown beside the workspace token as before.
    projected.tabs[0].label = "review".into();
    projected.tabs[0].custom_label = true;
    assert_eq!(
        agent_row_tokens_in(&projected, r#"rows = [["state_icon", "workspace", "tab"]]"#),
        vec![vec!["workspace:mine".to_string(), "tab:review".to_string()]]
    );

    // So are several tabs.
    let mut projected = with_second_tab(labelled_snapshot(), false);
    projected.tabs[0].agent_label = Some("opus".into());
    projected.agents.push(agent("tab_1", "opus"));
    let rows = agent_row_tokens_in(&projected, r#"rows = [["state_icon", "workspace", "tab"]]"#);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0][0], "workspace:mine");
    assert!(
        rows[0].len() == 2 && rows[0][1].starts_with("tab:"),
        "{rows:?}"
    );
}

#[test]
fn snapshot_labels_index_matches_scanning_the_snapshot() {
    let mut projected = with_second_tab(labelled_snapshot(), true);
    let mut other = projected.workspaces[0].clone();
    other.workspace_id = "ws_2".into();
    other.active_tab_id = "tab_3".into();
    other.tokens = vec![("symbol".into(), "%".into())];
    projected.workspaces.push(other);
    let mut third = projected.tabs[0].clone();
    third.tab_id = "tab_3".into();
    third.workspace_id = "ws_2".into();
    third.agent_label = Some("opus".into());
    projected.tabs.push(third);
    let labels = super::super::labels::SnapshotLabels::new(&projected);
    let indexed = super::super::labels::LabeledSnapshot::new(&projected, Some(&labels));
    let scanned = super::super::labels::LabeledSnapshot::new(&projected, None);
    for workspace in 0..projected.workspaces.len() {
        assert_eq!(indexed.tab_count(workspace), scanned.tab_count(workspace));
        assert_eq!(
            indexed.space_row_identifier(workspace),
            scanned.space_row_identifier(workspace)
        );
        assert_eq!(
            indexed.space_workspace_label(workspace, "x"),
            scanned.space_workspace_label(workspace, "x")
        );
        assert_eq!(
            indexed.workspace_facts(workspace),
            scanned.workspace_facts(workspace)
        );
        assert_eq!(
            indexed.workspace_label(workspace, "x"),
            scanned.workspace_label(workspace, "x")
        );
    }
    for tab in 0..projected.tabs.len() {
        assert_eq!(indexed.tab_label(tab), scanned.tab_label(tab));
    }
    assert_eq!(indexed.space_row_identifier(0).as_deref(), None);
    assert_eq!(indexed.tab_label(1), "@ notes · htop");
    assert_eq!(indexed.workspace_label(1, "x"), "mine");
    assert_eq!(indexed.tab_label(2), "% herdr · opus");

    // Labels of another revision are not used.
    let mut next = projected.clone();
    next.revision += 1;
    next.tabs[1].foreground_process = Some("btop".into());
    assert_eq!(
        super::super::labels::LabeledSnapshot::new(&next, Some(&labels)).tab_label(1),
        "@ notes · btop"
    );
}

#[test]
fn server_without_label_facts_keeps_existing_labels() {
    // Single tab without facts keeps the workspace fallback verbatim.
    let mut single = snapshot();
    single.tabs[0].place = None;
    single.tabs[0].foreground_process = None;
    let config = Config::default();
    let (_, rows) = compose_text(&config, single);
    line_with(&rows, "client-shell");
    assert!(!rows.iter().any(|row| row.contains("└ ")));

    // Multiple tabs without facts on the active tab keep its verbatim label.
    let mut multi = with_second_tab(snapshot(), true);
    multi.tabs[1].place = None;
    multi.tabs[1].foreground_process = None;
    multi.tabs[1].label = "legacy-tab".into();
    let (state, rows) = compose_text(&config, multi);
    let block = state.hits.workspaces[0].rect;
    assert!(
        rows[usize::from(block.y)].contains("legacy-tab"),
        "{}",
        rows[usize::from(block.y)]
    );
    assert!(!rows.iter().any(|row| row.contains("└ ")));
}

#[test]
fn navigator_rows_follow_the_shared_rule() {
    let mut projected = with_second_tab(labelled_snapshot(), true);
    projected.panes.push(ClientShellPane {
        pane_id: "pane_2".into(),
        tab_id: "tab_2".into(),
        ..projected.panes[0].clone()
    });
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected.clone()));
    state.open_navigator_overlay();
    let rows = |state: &ClientShellState| {
        let Some(ClientShellOverlay::Navigator(navigator)) = state.overlay.as_ref() else {
            panic!("expected navigator");
        };
        render::client_navigator_rows(&state.endpoints, &state.active_endpoint_id, navigator)
    };
    let found = rows(&state);
    let workspace = found
        .iter()
        .find(|row| matches!(row.target, ClientNavigatorTarget::Workspace { .. }))
        .expect("workspace row");
    assert_eq!(workspace.label, "@ herdr · nvim");
    assert!(found
        .iter()
        .any(|row| row.detail.starts_with("@ herdr · nvim / @ notes · htop / ")));
    assert!(!found.iter().any(|row| row.label.contains("mine")));

    projected.tabs[0].agent_label = Some("opus".into());
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected));
    state.open_navigator_overlay();
    let found = rows(&state);
    assert!(found.iter().any(|row| row.label == "mine"));
}

/// Canonical `w7M` workspace with symbol `🦄` and label facts `herdr` / `pi`
/// in its first tab `w7M:t1` and pane `w7M:p1`.
fn wti_canonical_snapshot() -> ClientShellSnapshot {
    let mut projected = snapshot();
    let workspace = &mut projected.workspaces[0];
    workspace.workspace_id = "w7M".into();
    workspace.active_tab_id = "w7M:t1".into();
    workspace.label = "herdr".into();
    workspace.custom_label = false;
    workspace.tokens = vec![("symbol".into(), "🦄".into())];
    projected.focused_workspace_id = Some("w7M".into());
    let tab = &mut projected.tabs[0];
    tab.tab_id = "w7M:t1".into();
    tab.workspace_id = "w7M".into();
    tab.label = "1".into();
    tab.custom_label = false;
    tab.focused = true;
    tab.place = Some("herdr".into());
    tab.foreground_process = Some("pi".into());
    projected.focused_tab_id = Some("w7M:t1".into());
    let pane = &mut projected.panes[0];
    pane.pane_id = "w7M:p1".into();
    pane.workspace_id = "w7M".into();
    pane.tab_id = "w7M:t1".into();
    projected.focused_pane_id = Some("w7M:p1".into());
    projected
}

fn wti_canonical_tab(
    workspace_id: &str,
    tab_handle: &str,
    label: &str,
    place: &str,
    app: &str,
) -> ClientShellTab {
    let mut tab = snapshot().tabs[0].clone();
    tab.tab_id = format!("{workspace_id}:t{tab_handle}");
    tab.workspace_id = workspace_id.into();
    tab.label = label.into();
    tab.custom_label = false;
    tab.focused = false;
    tab.zoomed = false;
    tab.agent_label = None;
    tab.place = Some(place.into());
    tab.foreground_process = Some(app.into());
    tab
}

fn wti_canonical_pane(
    workspace_id: &str,
    tab_id: &str,
    pane_handle: &str,
    focused: bool,
) -> ClientShellPane {
    let mut pane = snapshot().panes[0].clone();
    pane.pane_id = format!("{workspace_id}:p{pane_handle}");
    pane.workspace_id = workspace_id.into();
    pane.tab_id = tab_id.into();
    pane.focused = focused;
    pane
}

fn wti_add_tab(
    projected: &mut ClientShellSnapshot,
    workspace_index: usize,
    tab_handle: &str,
    label: &str,
    place: &str,
    app: &str,
    active: bool,
) -> String {
    let workspace_id = projected.workspaces[workspace_index].workspace_id.clone();
    let mut tab = wti_canonical_tab(&workspace_id, tab_handle, label, place, app);
    let tab_id = tab.tab_id.clone();
    if active {
        for existing in &mut projected.tabs {
            if existing.workspace_id == workspace_id {
                existing.focused = false;
            }
        }
        tab.focused = true;
        projected.workspaces[workspace_index].active_tab_id = tab_id.clone();
        projected.focused_tab_id = Some(tab_id.clone());
    }
    projected.tabs.push(tab);
    tab_id
}

fn wti_canonical_agent(
    workspace_id: &str,
    tab_id: &str,
    pane_id: &str,
    display_agent: &str,
) -> ClientShellAgent {
    let mut entry = agent(tab_id, display_agent);
    entry.workspace_id = workspace_id.into();
    entry.pane_id = pane_id.into();
    entry
}

/// Frame rows keep the blank continuation cell of a wide symbol, so compare
/// rendered text with whitespace runs collapsed.
fn wti_row_normalized(row: &str) -> String {
    row.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn wti_contains(row: &str, needle: &str) -> bool {
    wti_row_normalized(row).contains(&wti_row_normalized(needle))
}

fn wti_line_with<'a>(rows: &'a [String], needle: &str) -> &'a str {
    rows.iter()
        .find(|row| wti_contains(row, needle))
        .unwrap_or_else(|| panic!("missing row with {needle}: {rows:#?}"))
}

fn wti_space_token_rows(
    projected: &ClientShellSnapshot,
    rows: &str,
    workspace_index: usize,
) -> Vec<Vec<(String, String)>> {
    let config: Config =
        toml::from_str(&format!("[ui.sidebar.spaces]\nrows = {rows}\n")).expect("config");
    let labeled = super::super::labels::LabeledSnapshot::new(projected, None);
    let resolved = super::super::sidebar::workspace_rows(
        labeled,
        workspace_index,
        AgentStatus::Idle,
        false,
        &config.ui.sidebar.spaces,
    );
    resolved
        .rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .filter_map(|token| match token.kind {
                    crate::ui::ResolvedTokenKind::Workspace(text) => {
                        Some(("workspace".into(), text))
                    }
                    crate::ui::ResolvedTokenKind::Custom(text) => Some(("custom".into(), text)),
                    crate::ui::ResolvedTokenKind::Agent(text) => Some(("agent".into(), text)),
                    crate::ui::ResolvedTokenKind::Branch(text) => Some(("branch".into(), text)),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

fn wti_workspace_texts(
    snapshot: &ClientShellSnapshot,
    labels: Option<&super::super::labels::SnapshotLabels>,
) -> Vec<String> {
    let config = ClientShellConfig::from_config(&Config::default());
    let labeled = super::super::labels::LabeledSnapshot::new(snapshot, labels);
    let resolved =
        super::super::sidebar::workspace_rows(labeled, 0, AgentStatus::Idle, false, &config.spaces);
    resolved
        .rows
        .into_iter()
        .flatten()
        .filter_map(|token| match token.kind {
            crate::ui::ResolvedTokenKind::Workspace(text)
            | crate::ui::ResolvedTokenKind::Custom(text)
            | crate::ui::ResolvedTokenKind::Agent(text)
            | crate::ui::ResolvedTokenKind::Branch(text) => Some(text),
            _ => None,
        })
        .collect()
}

fn wti_render_tab_bar_row(
    snapshot: &ClientShellSnapshot,
    labels: Option<&super::super::labels::SnapshotLabels>,
) -> String {
    let config = ClientShellConfig::from_config(&Config::default());
    let labeled = super::super::labels::LabeledSnapshot::new(snapshot, labels);
    let area = Rect::new(0, 0, 160, 1);
    let mut buffer = ratatui::buffer::Buffer::empty(area);
    let mut tab_scroll = 0usize;
    let mut reveal_focused_tab = true;
    let mut hits = super::super::state::ShellHitMap::default();
    super::super::render::render_tab_bar(
        &mut buffer,
        area,
        labeled,
        &config,
        &mut tab_scroll,
        &mut reveal_focused_tab,
        None,
        &mut hits,
    );
    (0..160).map(|x| buffer[(x, 0)].symbol()).collect()
}

#[test]
fn workspace_tab_ids_encoded_handles_round_trip_without_renumbering() {
    let mut projected = wti_canonical_snapshot();
    let workspace = &mut projected.workspaces[0];
    workspace.workspace_id = "w0".into();
    workspace.active_tab_id = "w0:tA".into();
    workspace.tokens = vec![("symbol".into(), "🦄".into())];
    projected.focused_workspace_id = Some("w0".into());
    let tab = &mut projected.tabs[0];
    tab.tab_id = "w0:tA".into();
    tab.workspace_id = "w0".into();
    tab.place = Some("herdr".into());
    tab.foreground_process = Some("pi".into());
    projected.focused_tab_id = Some("w0:tA".into());
    let pane = &mut projected.panes[0];
    pane.pane_id = "w0:p10".into();
    pane.workspace_id = "w0".into();
    pane.tab_id = "w0:tA".into();
    projected
        .panes
        .push(wti_canonical_pane("w0", "w0:tA", "11", false));
    projected.focused_pane_id = Some("w0:p10".into());

    let mut other = projected.workspaces[0].clone();
    other.workspace_id = "w11".into();
    other.active_tab_id = "w11:t11".into();
    other.label = "notes".into();
    other.tokens = vec![("symbol".into(), "%".into())];
    other.focused = false;
    projected.workspaces.push(other);
    projected
        .tabs
        .push(wti_canonical_tab("w11", "11", "2", "notes", "htop"));

    let config = Config::default();
    let (_, rows) = compose_text(&config, projected);
    wti_line_with(&rows, "🦄 0:A:10 herdr · pi");
    wti_line_with(&rows, "% 11 notes · htop");
    wti_line_with(&rows, "🦄 0:A:10 herdr · pi");
}

#[test]
fn workspace_tab_ids_noncanonical_and_mixed_ids_keep_legacy_labels() {
    let mut projected = wti_canonical_snapshot();
    let workspace = &mut projected.workspaces[0];
    workspace.workspace_id = "myws".into();
    workspace.active_tab_id = "myws:t1".into();
    workspace.label = "myws".into();
    workspace.tokens = vec![("symbol".into(), "🦄".into())];
    workspace.focused = true;
    projected.focused_workspace_id = Some("myws".into());
    let tab = &mut projected.tabs[0];
    tab.tab_id = "myws:t1".into();
    tab.workspace_id = "myws".into();
    tab.place = Some("notes".into());
    tab.foreground_process = Some("htop".into());
    projected.focused_tab_id = Some("myws:t1".into());
    let pane = &mut projected.panes[0];
    pane.workspace_id = "myws".into();
    pane.tab_id = "myws:t1".into();
    projected.focused_pane_id = Some("myws:p1".into());

    let mut canonical = projected.workspaces[0].clone();
    canonical.workspace_id = "w7M".into();
    canonical.active_tab_id = "w7M:t2".into();
    canonical.label = "herdr".into();
    canonical.tokens = vec![("symbol".into(), "%".into())];
    canonical.focused = false;
    projected.workspaces.push(canonical);
    let canonical_tab = wti_canonical_tab("w7M", "2", "2", "herdr", "pi");
    let canonical_tab_id = canonical_tab.tab_id.clone();
    projected.tabs.push(canonical_tab);
    projected
        .panes
        .push(wti_canonical_pane("w7M", &canonical_tab_id, "2", false));

    let mut legacy = projected.workspaces[0].clone();
    legacy.workspace_id = "ws_1".into();
    legacy.active_tab_id = "tab_2".into();
    legacy.label = "legacy".into();
    legacy.tokens = vec![("symbol".into(), "★".into())];
    legacy.focused = false;
    projected.workspaces.push(legacy);
    let mut legacy_tab = wti_canonical_tab("ws_1", "2", "2", "herdr", "nvim");
    legacy_tab.tab_id = "tab_2".into();
    legacy_tab.workspace_id = "ws_1".into();
    projected.tabs.push(legacy_tab);

    let config = Config::default();
    let (_, rows) = compose_text(&config, projected.clone());
    wti_line_with(&rows, "🦄 notes · htop");
    wti_line_with(&rows, "% 7M herdr · pi");
    wti_line_with(&rows, "★ herdr · nvim");
    assert!(wti_contains(&rows[0], "🦄 notes · htop"), "{}", rows[0]);
    assert!(!rows[0].contains(":1"), "{}", rows[0]);
    assert!(!rows.iter().any(|row| row.contains("🦄 :1")));

    let mut focused = projected;
    for workspace in &mut focused.workspaces {
        workspace.focused = workspace.workspace_id == "w7M";
    }
    for tab in &mut focused.tabs {
        tab.focused = tab.tab_id == "w7M:t2";
    }
    focused.focused_workspace_id = Some("w7M".into());
    focused.focused_tab_id = Some("w7M:t2".into());
    focused.focused_pane_id = None;
    let (_, rows) = compose_text(&config, focused);
    assert!(wti_contains(&rows[0], "% 7M:2 herdr · pi"), "{}", rows[0]);
}

#[test]
fn workspace_tab_ids_empty_and_invalid_tab_handles_have_no_pair() {
    let config = Config::default();
    for tab_id in ["w7M:t", "w7M:tI"] {
        let mut projected = wti_canonical_snapshot();
        projected.tabs[0].tab_id = tab_id.into();
        projected.workspaces[0].active_tab_id = tab_id.into();
        projected.focused_tab_id = Some(tab_id.into());
        projected.panes[0].tab_id = tab_id.into();
        let (_, rows) = compose_text(&config, projected);
        wti_line_with(&rows, "🦄 7M herdr · pi");
        assert!(
            wti_contains(&rows[0], "🦄 herdr · pi"),
            "{tab_id}: {}",
            rows[0]
        );
        assert!(!rows[0].contains("7M:"), "{tab_id}: {}", rows[0]);
    }

    let mut empty_workspace = wti_canonical_snapshot();
    let workspace = &mut empty_workspace.workspaces[0];
    workspace.workspace_id = "w".into();
    workspace.active_tab_id = "w:t1".into();
    workspace.tokens = vec![("symbol".into(), "★".into())];
    empty_workspace.focused_workspace_id = Some("w".into());
    let tab = &mut empty_workspace.tabs[0];
    tab.tab_id = "w:t1".into();
    tab.workspace_id = "w".into();
    tab.place = Some("notes".into());
    tab.foreground_process = Some("htop".into());
    empty_workspace.focused_tab_id = Some("w:t1".into());
    let pane = &mut empty_workspace.panes[0];
    pane.workspace_id = "w".into();
    pane.tab_id = "w:t1".into();
    let (_, rows) = compose_text(&config, empty_workspace);
    wti_line_with(&rows, "★ notes · htop");
    assert!(!rows.iter().any(|row| row.contains("★ w")), "{rows:#?}");
    assert!(!rows[0].contains("w:1"), "{}", rows[0]);
}

#[test]
fn workspace_tab_ids_spaces_auto_label_places_id_after_symbol() {
    let config = Config::default();
    let (_, rows) = compose_text(&config, wti_canonical_snapshot());
    wti_line_with(&rows, "🦄 7M herdr · pi");
    assert!(!rows.iter().any(|row| row.contains("w7M")));
}

#[test]
fn workspace_tab_ids_spaces_manual_label_puts_id_before_text() {
    let mut projected = wti_canonical_snapshot();
    let workspace = &mut projected.workspaces[0];
    workspace.label = "review".into();
    workspace.custom_label = true;
    projected.tabs[0].agent_label = Some("opus".into());
    projected
        .agents
        .push(wti_canonical_agent("w7M", "w7M:t1", "w7M:p1", "opus"));
    let config = Config::default();
    let (_, rows) = compose_text(&config, projected);
    wti_line_with(&rows, "7M review");
    assert!(!rows.iter().any(|row| row.contains("🦄 7M review")));
}

#[test]
fn workspace_tab_ids_spaces_auto_label_without_symbol_puts_id_first() {
    let mut projected = wti_canonical_snapshot();
    projected.workspaces[0].tokens.clear();
    let config = Config::default();
    let (_, rows) = compose_text(&config, projected);
    wti_line_with(&rows, "7M herdr · pi");
}

#[test]
fn workspace_tab_ids_spaces_separate_tokens_put_id_into_symbol() {
    let mut projected = wti_canonical_snapshot();

    let mut no_symbol = projected.workspaces[0].clone();
    no_symbol.workspace_id = "w8".into();
    no_symbol.active_tab_id = "w8:t1".into();
    no_symbol.label = "w8".into();
    no_symbol.tokens.clear();
    no_symbol.focused = false;
    projected.workspaces.push(no_symbol);
    let mut tab = wti_canonical_tab("w8", "1", "1", "notes", "htop");
    tab.tab_id = "w8:t1".into();
    tab.workspace_id = "w8".into();
    projected.tabs.push(tab);
    projected
        .panes
        .push(wti_canonical_pane("w8", "w8:t1", "1", false));

    let mut no_facts = projected.workspaces[0].clone();
    no_facts.workspace_id = "w9".into();
    no_facts.active_tab_id = "w9:t1".into();
    no_facts.label = "legacy".into();
    no_facts.tokens = vec![("symbol".into(), "★".into())];
    no_facts.focused = false;
    projected.workspaces.push(no_facts);
    let mut tab = wti_canonical_tab("w9", "1", "1", "herdr", "pi");
    tab.tab_id = "w9:t1".into();
    tab.workspace_id = "w9".into();
    tab.place = None;
    tab.foreground_process = None;
    projected.tabs.push(tab);
    projected
        .panes
        .push(wti_canonical_pane("w9", "w9:t1", "1", false));

    let tokens = |index| wti_space_token_rows(&projected, r#"[["symbol", "place", "app"]]"#, index);
    let values = |index| {
        tokens(index)
            .into_iter()
            .flatten()
            .map(|(_, value)| value)
            .collect::<Vec<_>>()
    };
    assert_eq!(values(0), vec!["🦄 7M", "herdr", "pi"]);
    assert_eq!(values(1), vec!["8", "notes", "htop"]);
    assert_eq!(values(2), vec!["★ 9"]);
}

#[test]
fn workspace_tab_ids_spaces_symbol_and_workspace_tokens_show_id_once() {
    let projected = wti_canonical_snapshot();
    let rows = wti_space_token_rows(&projected, r#"[["state_icon", "symbol", "workspace"]]"#, 0);
    let tokens = rows.into_iter().flatten().collect::<Vec<_>>();
    let custom = tokens
        .iter()
        .filter(|(kind, _)| kind == "custom")
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>();
    let workspace = tokens
        .iter()
        .filter(|(kind, _)| kind == "workspace")
        .map(|(_, value)| value.as_str())
        .collect::<Vec<_>>();
    assert_eq!(custom, vec!["🦄"]);
    assert_eq!(workspace, vec!["🦄 7M herdr · pi"]);
    assert_eq!(
        tokens
            .iter()
            .filter(|(_, value)| value.contains("7M"))
            .count(),
        1
    );
}

#[test]
fn workspace_tab_ids_spaces_active_tab_row_uses_active_tab_pair_and_pane() {
    let mut projected = wti_canonical_snapshot();
    let tab_id = wti_add_tab(&mut projected, 0, "2", "2", "notes", "htop", true);
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "3", true));
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "4", false));
    projected.focused_pane_id = Some("w7M:p3".into());
    let config = Config::default();
    let token_rows = wti_space_token_rows(&projected, r#"[["state_icon", "workspace"]]"#, 0);
    assert_eq!(token_rows[0].last().unwrap().1, "🦄 7M:2:3 notes · htop");
    let (state, rows) = compose_text(&config, projected.clone());
    let block = state.hits.workspaces[0].rect;
    assert_eq!(block.height, 2); // default 2 non-empty rows, no extra tab row
    assert!(wti_contains(&rows[usize::from(block.y)], "7M:2:3"));
    assert!(
        !rows.iter().any(|row| wti_contains(row, "🦄 7M herdr · pi")),
        "{rows:#?}"
    );

    // Without a known focused pane in the background workspace the row keeps `<ws>:<tab>`.
    let mut background = projected.clone();
    let mut other_ws = background.workspaces[0].clone();
    other_ws.workspace_id = "w1".into();
    other_ws.active_tab_id = "w1:t1".into();
    other_ws.focused = true;
    background.workspaces.push(other_ws);
    let mut other_tab = wti_canonical_tab("w1", "1", "1", "other", "zsh");
    other_tab.tab_id = "w1:t1".into();
    background.tabs.push(other_tab);
    background.workspaces[0].focused = false;
    background.focused_workspace_id = Some("w1".into());
    background.focused_tab_id = Some("w1:t1".into());
    background.focused_pane_id = Some("w1:p1".into());
    let (_, rows) = compose_text(&config, background);
    assert!(wti_line_with(&rows, "7M:2").contains("notes"), "{rows:#?}");
    assert!(
        !rows.iter().any(|row| wti_contains(row, "7M:2:3")),
        "{rows:#?}"
    );
}

#[test]
fn workspace_tab_ids_spaces_old_server_fallback_stays_verbatim() {
    let mut projected = wti_canonical_snapshot();
    projected.workspaces[0].label = "client-shell".into();
    projected.tabs[0].place = None;
    projected.tabs[0].foreground_process = None;
    projected.tabs[0].agent_label = None;
    let config = Config::default();
    let (_, rows) = compose_text(&config, projected);
    wti_line_with(&rows, "client-shell");
    assert!(!rows.iter().any(|row| row.contains("7M")), "{rows:#?}");
}

#[test]
fn workspace_tab_ids_tab_bar_auto_label_places_pair_after_symbol() {
    let mut projected = wti_canonical_snapshot();
    let tab_id = wti_add_tab(&mut projected, 0, "2", "2", "herdr", "pi", true);
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "2", true));
    projected.focused_pane_id = Some("w7M:p2".into());
    let config = Config::default();
    let (_, rows) = compose_text(&config, projected);
    assert!(wti_contains(&rows[0], "🦄 7M:2 herdr · pi"), "{}", rows[0]);
    assert!(!rows[0].contains("7M:2:"), "{}", rows[0]);
}

#[test]
fn workspace_tab_ids_tab_bar_auto_label_without_symbol_puts_pair_first() {
    let mut projected = wti_canonical_snapshot();
    projected.workspaces[0].tokens.clear();
    let tab_id = wti_add_tab(&mut projected, 0, "2", "2", "herdr", "pi", true);
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "2", true));
    projected.focused_pane_id = Some("w7M:p2".into());
    let config = Config::default();
    let (_, rows) = compose_text(&config, projected);
    assert!(wti_contains(&rows[0], "7M:2 herdr · pi"), "{}", rows[0]);
    assert!(!rows[0].contains("🦄 7M:2"), "{}", rows[0]);
}

#[test]
fn workspace_tab_ids_tab_bar_manual_label_zoom_keeps_pair_and_z() {
    let mut projected = wti_canonical_snapshot();
    let tab_id = wti_add_tab(&mut projected, 0, "A", "review", "herdr", "pi", true);
    let tab = projected
        .tabs
        .iter_mut()
        .find(|tab| tab.tab_id == tab_id)
        .expect("manual tab");
    tab.custom_label = true;
    tab.place = None;
    tab.foreground_process = None;
    tab.agent_label = Some("opus".into());
    tab.zoomed = true;
    let config = Config::default();
    let (_, rows) = compose_text(&config, projected);
    assert!(wti_contains(&rows[0], "7M:A review Z"), "{}", rows[0]);
    assert!(!rows[0].contains("🦄 7M:A"), "{}", rows[0]);
}

#[test]
fn workspace_tab_ids_tab_bar_pane_number_only_on_focused_multi_pane_tab() {
    let config = Config::default();
    let base = || {
        let mut projected = wti_canonical_snapshot();
        let tab_id = wti_add_tab(&mut projected, 0, "2", "2", "herdr", "pi", true);
        (projected, tab_id)
    };

    // Focused tab with two panes and a named focused pane: `:3` is shown only
    // on that tab, not on the non-current first tab.
    let (mut projected, tab_id) = base();
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "3", true));
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "4", false));
    projected.focused_pane_id = Some("w7M:p3".into());
    let (_, rows) = compose_text(&config, projected);
    assert!(
        wti_contains(&rows[0], "🦄 7M:2:3 herdr · pi"),
        "{}",
        rows[0]
    );
    assert!(!rows[0].contains("7M:1:1"), "{}", rows[0]);

    // Single pane in the focused tab: no pane component.
    let (mut projected, tab_id) = base();
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "3", true));
    projected.focused_pane_id = Some("w7M:p3".into());
    let (_, rows) = compose_text(&config, projected);
    assert!(wti_contains(&rows[0], "🦄 7M:2 herdr · pi"), "{}", rows[0]);
    assert!(!rows[0].contains("7M:2:3"), "{}", rows[0]);

    // Unknown focused pane for a multi-pane tab: no pane component.
    let (mut projected, tab_id) = base();
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "3", false));
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "4", false));
    projected.focused_pane_id = None;
    let (_, rows) = compose_text(&config, projected);
    assert!(wti_contains(&rows[0], "🦄 7M:2 herdr · pi"), "{}", rows[0]);
    assert!(!rows[0].contains("7M:2:3"), "{}", rows[0]);
}

#[test]
fn workspace_tab_ids_tab_bar_overflow_keeps_pair_and_reveals_focused() {
    let mut projected = wti_canonical_snapshot();
    projected.tabs.clear();
    for number in 1..=8 {
        let mut tab = wti_canonical_tab(
            "w7M",
            &number.to_string(),
            &number.to_string(),
            "herdr",
            "pi",
        );
        tab.number = number;
        tab.focused = number == 1;
        projected.tabs.push(tab);
    }
    projected.workspaces[0].active_tab_id = "w7M:t1".into();
    projected.focused_tab_id = Some("w7M:t1".into());
    projected.focused_pane_id = None;

    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected.clone()));
    state.set_pane_surface(surface());
    state.compose(80, 20).expect("overflow tab bar");
    assert!(state.hits.tab_scroll_right.width > 0);
    let first = state
        .hits
        .tabs
        .iter()
        .find(|(_, id)| id == "w7M:t1")
        .expect("first tab")
        .0;
    let frame = state.compose(80, 20).expect("overflow tab bar again");
    let text = (first.x..first.right())
        .map(|x| {
            frame.cells[(first.y * frame.width + x) as usize]
                .symbol
                .as_str()
        })
        .collect::<String>();
    assert!(text.contains("7M:1"), "{text:?}");

    let mut focus_last = projected;
    focus_last.workspaces[0].active_tab_id = "w7M:t8".into();
    focus_last.focused_tab_id = Some("w7M:t8".into());
    for tab in &mut focus_last.tabs {
        tab.focused = tab.tab_id == "w7M:t8";
    }
    state.set_snapshot(Box::new(focus_last));
    state.set_pane_surface(surface());
    let frame = state.compose(80, 20).expect("focused overflow tab");
    let last = state
        .hits
        .tabs
        .iter()
        .find(|(_, id)| id == "w7M:t8")
        .expect("focused tab")
        .0;
    let text = (last.x..last.right())
        .map(|x| {
            frame.cells[(last.y * frame.width + x) as usize]
                .symbol
                .as_str()
        })
        .collect::<String>();
    assert!(text.contains("7M:8"), "{text:?}");
}

#[test]
fn workspace_tab_ids_snapshot_cache_matches_scanning_and_invalidates() {
    let mut projected = wti_canonical_snapshot();
    let tab_id = wti_add_tab(&mut projected, 0, "2", "2", "notes", "htop", true);
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "2", true));
    projected.focused_pane_id = Some("w7M:p2".into());

    let labels = super::super::labels::SnapshotLabels::new(&projected);
    let indexed = wti_workspace_texts(&projected, Some(&labels));
    let scanned = wti_workspace_texts(&projected, None);
    assert_eq!(indexed, scanned);
    assert!(
        indexed.iter().any(|text| text == "🦄 7M:2 notes · htop"),
        "{indexed:?}"
    );
    assert!(
        !indexed.iter().any(|text| text == "🦄 7M herdr · pi"),
        "{indexed:?}"
    );

    let indexed_bar = wti_render_tab_bar_row(&projected, Some(&labels));
    let scanned_bar = wti_render_tab_bar_row(&projected, None);
    assert_eq!(indexed_bar, scanned_bar);
    assert!(
        wti_contains(&indexed_bar, "🦄 7M:2 notes · htop"),
        "{indexed_bar:?}"
    );

    let mut next = projected;
    next.revision += 1;
    let second = next
        .tabs
        .iter_mut()
        .find(|tab| tab.tab_id == "w7M:t2")
        .expect("second tab");
    second.foreground_process = Some("btop".into());
    let refresh = wti_workspace_texts(&next, Some(&labels));
    assert!(
        refresh.iter().any(|text| text == "🦄 7M:2 notes · btop"),
        "{refresh:?}"
    );
}

#[test]
fn workspace_tab_ids_agent_tokens_keep_legacy_labels() {
    let mut projected = wti_canonical_snapshot();
    wti_add_tab(&mut projected, 0, "2", "2", "notes", "htop", false);
    projected
        .agents
        .push(wti_canonical_agent("w7M", "w7M:t1", "w7M:p1", "opus"));
    let tab = agent_tab_tokens_in(&projected, r#"rows = [["state_icon", "tab"]]"#);
    let focused = agent_tab_tokens_in(&projected, r#"rows = [["state_icon", "focused_tab"]]"#);
    assert_eq!(tab, vec!["🦄 herdr · pi"]);
    assert_eq!(focused, vec!["🦄 herdr · pi"]);
    assert!(!tab.iter().chain(&focused).any(|label| label.contains("7M")));
}

#[test]
fn workspace_tab_ids_mobile_keeps_legacy_labels() {
    let mut projected = wti_canonical_snapshot();
    wti_add_tab(&mut projected, 0, "2", "2", "notes", "htop", false);
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected));
    state.set_pane_surface(surface());
    state.mode = ClientShellMode::Navigate;
    let frame = state.compose(44, 20).expect("mobile switcher");
    let text = frame_rows(&frame).join("\n");
    assert!(!text.contains("7M"), "{text}");
    assert!(text.contains("herdr"), "{text}");
}

#[test]
fn workspace_tab_ids_navigator_keeps_legacy_labels() {
    let mut projected = wti_canonical_snapshot();
    let tab_id = wti_add_tab(&mut projected, 0, "2", "2", "notes", "htop", true);
    projected
        .panes
        .push(wti_canonical_pane("w7M", &tab_id, "2", true));
    projected.focused_pane_id = Some("w7M:p2".into());
    let mut state = ClientShellState::new(ClientShellConfig::from_config(&Config::default()));
    state.set_snapshot(Box::new(projected));
    state.open_navigator_overlay();
    let Some(ClientShellOverlay::Navigator(navigator)) = state.overlay.as_ref() else {
        panic!("expected navigator");
    };
    let found =
        render::client_navigator_rows(&state.endpoints, &state.active_endpoint_id, navigator);
    assert!(found.iter().any(|row| row.label == "🦄 herdr · pi"));
    assert!(found.iter().all(|row| !row.label.contains("7M")));
    assert!(found
        .iter()
        .any(|row| row.detail.starts_with("🦄 herdr · pi / 🦄 notes · htop / ")));
}

fn wti_multi_tab_snapshot(active_handle: &str) -> ClientShellSnapshot {
    let mut projected = wti_canonical_snapshot();
    wti_add_tab(&mut projected, 0, "2", "2", "notes", "htop", false);
    wti_add_tab(&mut projected, 0, "A", "A", "docs", "bash", false);
    let active_id = format!("w7M:t{active_handle}");
    projected.workspaces[0].active_tab_id = active_id.clone();
    for tab in &mut projected.tabs {
        tab.focused = tab.tab_id == active_id;
    }
    projected.focused_tab_id = Some(active_id);
    projected
}

fn wti_workspace_row_texts(
    snapshot: &ClientShellSnapshot,
    labels: Option<&super::super::labels::SnapshotLabels>,
) -> Vec<Vec<String>> {
    let config = ClientShellConfig::from_config(&Config::default());
    let labeled = super::super::labels::LabeledSnapshot::new(snapshot, labels);
    let resolved =
        super::super::sidebar::workspace_rows(labeled, 0, AgentStatus::Idle, false, &config.spaces);
    assert!(resolved.rows.len() <= 2, "{:?}", resolved.rows);
    resolved
        .rows
        .into_iter()
        .map(|row| {
            row.into_iter()
                .filter_map(|token| match token.kind {
                    crate::ui::ResolvedTokenKind::Workspace(text)
                    | crate::ui::ResolvedTokenKind::Custom(text)
                    | crate::ui::ResolvedTokenKind::Agent(text)
                    | crate::ui::ResolvedTokenKind::Branch(text) => Some(text),
                    _ => None,
                })
                .collect()
        })
        .collect()
}

#[test]
fn space_row_multi_tab_active_first_second_and_switching() {
    let second_active = wti_multi_tab_snapshot("2");
    let rows = wti_space_token_rows(&second_active, r#"[["state_icon", "workspace"]]"#, 0);
    let first_row_text = rows[0]
        .iter()
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(
        wti_contains(&first_row_text, "🦄 7M:2 notes · htop"),
        "{first_row_text}"
    );
    assert_eq!(
        first_row_text.matches("7M:2").count(),
        1,
        "{first_row_text}"
    );
    assert!(!wti_contains(&first_row_text, "herdr · pi"));

    // Block height and following workspace position do not depend on tab count.
    let config = Config::default();
    let (one_state, _) = compose_text(&config, wti_canonical_snapshot());
    let (mut state, all_rows) = compose_text(&config, second_active.clone());
    let block = state.hits.workspaces[0].rect;
    assert_eq!(block.height, one_state.hits.workspaces[0].rect.height);
    assert!(wti_contains(
        &all_rows[usize::from(block.y)],
        "🦄 7M:2 notes · htop"
    ));

    // Switching active tab updates the same single row.
    let switched = wti_multi_tab_snapshot("1");
    let switched_rows = wti_space_token_rows(&switched, r#"[["state_icon", "workspace"]]"#, 0);
    let text = switched_rows[0]
        .iter()
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(wti_contains(&text, "🦄 7M:1 herdr · pi"), "{text}");
    assert!(!text.contains("7M:2"));

    // Encoded tab handle is preserved verbatim.
    let encoded = wti_multi_tab_snapshot("A");
    let encoded_rows = wti_space_token_rows(&encoded, r#"[["state_icon", "workspace"]]"#, 0);
    let text = encoded_rows[0]
        .iter()
        .map(|(_, v)| v.as_str())
        .collect::<Vec<_>>()
        .join(" ");
    assert!(wti_contains(&text, "🦄 7M:A docs · bash"), "{text}");
    let _ = &mut state;

    // Index cache and scanning path agree.
    let labels = super::super::labels::SnapshotLabels::new(&second_active);
    assert_eq!(
        wti_workspace_row_texts(&second_active, Some(&labels)),
        wti_workspace_row_texts(&second_active, None)
    );
}

#[test]
fn space_row_manual_labels_follow_active_tab_rules() {
    // Active tab manual label with live agent wins over workspace manual label.
    let mut projected = wti_multi_tab_snapshot("2");
    projected.workspaces[0].label = "main".into();
    projected.workspaces[0].custom_label = true;
    projected.tabs[0].agent_label = Some("pi".into());
    let tab2 = projected
        .tabs
        .iter_mut()
        .find(|t| t.tab_id == "w7M:t2")
        .unwrap();
    tab2.label = "review".into();
    tab2.custom_label = true;
    tab2.agent_label = Some("opus".into());
    let values = wti_space_token_rows(&projected, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "7M:2 review");

    // Active tab manual label without an agent falls back to its auto label.
    let mut no_agent = projected.clone();
    no_agent
        .tabs
        .iter_mut()
        .find(|t| t.tab_id == "w7M:t2")
        .unwrap()
        .agent_label = None;
    let values = wti_space_token_rows(&no_agent, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "🦄 7M:2 notes · htop");

    // One tab keeps the workspace manual label even when tab has another manual label.
    let mut single = wti_canonical_snapshot();
    single.workspaces[0].label = "wsname".into();
    single.workspaces[0].custom_label = true;
    single.tabs[0].label = "tabname".into();
    single.tabs[0].custom_label = true;
    single.tabs[0].agent_label = Some("pi".into());
    let values = wti_space_token_rows(&single, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "7M wsname");
}

#[test]
fn space_row_pane_identifier_and_background_rules() {
    // Two panes and known focused pane on single tab: <ws>:<tab>:<pane> with tab handle 1.
    let mut single = wti_canonical_snapshot();
    single
        .panes
        .push(wti_canonical_pane("w7M", "w7M:t1", "3", true));
    single.focused_pane_id = Some("w7M:p3".into());
    let values = wti_space_token_rows(&single, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "🦄 7M:1:3 herdr · pi");

    // Unknown focused pane on single tab keeps <ws>.
    single.focused_pane_id = None;
    let values = wti_space_token_rows(&single, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "🦄 7M herdr · pi");

    // Single pane on active tab does not add pane component.
    let mut two = wti_multi_tab_snapshot("2");
    two.focused_pane_id = Some("w7M:p1".into()); // pane belongs to t1, not t2
    let values = wti_space_token_rows(&two, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "🦄 7M:2 notes · htop");

    // Encoded pane handle is preserved without conversion.
    let tab2_pane = wti_canonical_pane("w7M", "w7M:t2", "A", true);
    two.panes.push(tab2_pane);
    two.panes
        .push(wti_canonical_pane("w7M", "w7M:t2", "B", false));
    two.focused_pane_id = Some("w7M:pA".into());
    let values = wti_space_token_rows(&two, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "🦄 7M:2:A notes · htop");

    // Non-canonical focused pane handle drops only pane component.
    let mut noncanon_pane = wti_multi_tab_snapshot("2");
    let mut p_extra = wti_canonical_pane("w7M", "w7M:t2", "B", false);
    p_extra.pane_id = "pane_x".into();
    noncanon_pane.panes.push(p_extra);
    let mut p_focus = wti_canonical_pane("w7M", "w7M:t2", "C", true);
    p_focus.pane_id = "pane_focus".into();
    noncanon_pane.panes.push(p_focus);
    noncanon_pane.focused_pane_id = Some("pane_focus".into());
    let values = wti_space_token_rows(&noncanon_pane, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "🦄 7M:2 notes · htop");
}

#[test]
fn space_row_noncanonical_and_old_server_fallbacks_use_active_tab() {
    // Non-canonical tab IDs under canonical workspace: active tab label without added ID.
    let mut projected = wti_multi_tab_snapshot("2");
    projected.tabs[1].tab_id = "tab_2".into();
    projected.workspaces[0].active_tab_id = "tab_2".into();
    let values = wti_space_token_rows(&projected, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "🦄 notes · htop");

    // Old server without facts on active tab: verbatim fallback label of active tab.
    let mut old = wti_multi_tab_snapshot("2");
    old.tabs[1].place = None;
    old.tabs[1].agent_label = None;
    old.tabs[1].foreground_process = None;
    old.tabs[1].label = "legacy-tab".into();
    let values = wti_space_token_rows(&old, r#"[["workspace"]]"#, 0);
    assert_eq!(values[0][0].1, "legacy-tab");
    let (state, rows) = compose_text(&Config::default(), old);
    let block = state.hits.workspaces[0].rect;
    assert!(rows[usize::from(block.y)].contains("legacy-tab"));
}

#[test]
fn space_row_tokens_symbol_place_app_auto_label_use_active_tab() {
    let projected = wti_multi_tab_snapshot("2");
    // Symbol alone on row carries pair; place/app come from active tab.
    let rows = wti_space_token_rows(
        &projected,
        r#"[["symbol", "place", "app"], ["auto_label"]]"#,
        0,
    );
    let flat: Vec<_> = rows.into_iter().flatten().map(|(_, v)| v).collect();
    assert_eq!(
        flat,
        vec!["🦄 7M:2", "notes", "htop", "🦄 7M:2 notes · htop"]
    );

    // Symbol does not repeat ID when workspace or auto_label already shows it.
    let rows = wti_space_token_rows(&projected, r#"[["symbol", "workspace"]]"#, 0);
    let flat: Vec<_> = rows.into_iter().flatten().map(|(_, v)| v).collect();
    assert_eq!(flat, vec!["🦄", "🦄 7M:2 notes · htop"]);
}
