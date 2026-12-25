use super::*;
use ratatui::{
    text::Line,
    widgets::{Paragraph, Widget},
};

fn workspace_selection_background(palette: &Palette) -> ratatui::style::Color {
    if palette.selection_bg == ratatui::style::Color::Reset {
        palette.active_row_bg
    } else {
        palette.selection_bg
    }
}

pub(in crate::client::shell) fn workspace_active_background(
    palette: &Palette,
    navigating: bool,
) -> ratatui::style::Color {
    // The fallback cursor shares the active-row color; only fill the cursor while navigating.
    if navigating && palette.selection_bg == ratatui::style::Color::Reset {
        palette.sidebar_bg
    } else {
        palette.active_row_bg
    }
}

pub(in crate::client::shell) fn collapsed_sidebar_sections(
    area: Rect,
) -> (Rect, Option<u16>, Rect) {
    let content = Rect::new(area.x, area.y, area.width.saturating_sub(1), area.height);
    if content.is_empty() {
        return (Rect::default(), None, Rect::default());
    }
    if content.height < 7 {
        return (content, None, Rect::default());
    }
    let workspace_height = content.height.div_ceil(2);
    let divider_y = content.y + workspace_height;
    let detail_height = content.height.saturating_sub(workspace_height + 1);
    (
        Rect::new(content.x, content.y, content.width, workspace_height),
        Some(divider_y),
        Rect::new(content.x, divider_y + 1, content.width, detail_height),
    )
}

pub(crate) fn render_collapsed_sidebar(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: &ClientShellSnapshot,
    config: &ClientShellConfig,
    selected_workspace_id: Option<&str>,
    hits: &mut ShellHitMap,
) {
    let palette = &config.palette;
    let selection_background = workspace_selection_background(palette);
    let active_background = workspace_active_background(palette, selected_workspace_id.is_some());
    render_sidebar_background(buffer, area, palette);
    let (workspace_area, divider_y, detail_area) = collapsed_sidebar_sections(area);
    for (index, workspace) in snapshot
        .workspaces
        .iter()
        .take(workspace_area.height as usize)
        .enumerate()
    {
        let rect = Rect::new(
            workspace_area.x,
            workspace_area.y + index as u16,
            workspace_area.width,
            1,
        );
        let selected = selected_workspace_id == Some(workspace.workspace_id.as_str());
        if selected {
            buffer.set_style(rect, Style::default().bg(selection_background));
        } else if workspace.focused {
            buffer.set_style(rect, Style::default().bg(active_background));
        }
        let number_style = if selected {
            Style::default()
                .fg(palette.overlay1)
                .bg(selection_background)
        } else if workspace.focused {
            Style::default().fg(palette.text).bg(active_background)
        } else {
            Style::default().fg(palette.overlay0)
        };
        put_text(
            buffer,
            rect.x,
            rect.y,
            rect.width.min(2),
            &format!("{:<2}", index + 1),
            number_style,
        );
        let status = workspace.agent_status;
        put_text(
            buffer,
            rect.x.saturating_add(2),
            rect.y,
            rect.width.saturating_sub(2),
            status_icon(
                status,
                config.status_indicators,
                &config.status_icons,
                super::status_frames::row_phase("", &workspace.workspace_id),
            ),
            Style::default().fg(status_color(status, palette)),
        );
        hits.workspaces.push(WorkspaceHit {
            rect,
            endpoint_id: ClientEndpointId::Local,
            workspace_id: workspace.workspace_id.clone(),
            indented: false,
            group_toggle: None,
        });
    }

    if let Some(divider_y) = divider_y {
        put_text(
            buffer,
            workspace_area.x,
            divider_y,
            workspace_area.width,
            &"─".repeat(workspace_area.width as usize),
            Style::default().fg(palette.surface_dim),
        );
    }

    let detail_content = Rect::new(
        detail_area.x,
        detail_area.y,
        detail_area.width,
        detail_area.height.saturating_sub(1),
    );
    for (index, pane_id) in super::ordered_agent_pane_ids(snapshot, config.agent_panel_sort)
        .into_iter()
        .take(detail_content.height as usize)
        .enumerate()
    {
        let Some(agent) = snapshot
            .agents
            .iter()
            .find(|agent| agent.pane_id == pane_id)
        else {
            continue;
        };
        let rect = Rect::new(
            detail_content.x,
            detail_content.y + index as u16,
            detail_content.width,
            1,
        );
        if agent.focused {
            buffer.set_style(rect, Style::default().bg(palette.active_row_bg));
        }
        put_text(
            buffer,
            rect.x,
            rect.y,
            rect.width.min(2),
            &format!("{:<2}", index + 1),
            Style::default().fg(if agent.focused {
                palette.text
            } else {
                palette.overlay0
            }),
        );
        put_text(
            buffer,
            rect.x.saturating_add(2),
            rect.y,
            rect.width.saturating_sub(2),
            status_icon(
                agent.agent_status,
                config.status_indicators,
                &config.status_icons,
                super::status_frames::row_phase("", &agent.pane_id),
            ),
            Style::default().fg(status_color(agent.agent_status, palette)),
        );
        hits.agents.push((rect, pane_id));
    }
    hits.sidebar_toggle = if area.is_empty() || workspace_area.width == 0 {
        Rect::default()
    } else {
        Rect::new(
            workspace_area.x + workspace_area.width / 2,
            area.bottom().saturating_sub(1),
            1,
            1,
        )
    };
    put_text(
        buffer,
        hits.sidebar_toggle.x,
        hits.sidebar_toggle.y,
        hits.sidebar_toggle.width,
        "»",
        if super::super::global_menu::global_menu_attention(snapshot) {
            Style::default()
                .fg(palette.accent)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().fg(palette.overlay0)
        },
    );
}

pub(crate) fn render_sidebar(
    buffer: &mut Buffer,
    area: Rect,
    snapshot: &ClientShellSnapshot,
    config: &ClientShellConfig,
    state: &mut ShellRenderState<'_>,
    hits: &mut ShellHitMap,
) {
    let palette = &config.palette;
    render_sidebar_background(buffer, area, palette);
    hits.sidebar_divider = if area.is_empty() {
        Rect::default()
    } else {
        Rect::new(area.right().saturating_sub(1), area.y, 1, area.height)
    };
    let (workspace_area, detail_area) =
        crate::ui::expanded_sidebar_sections(area, state.sidebar_section_split);
    hits.sidebar_section_divider =
        crate::ui::sidebar_section_divider_rect(area, state.sidebar_section_split);
    put_text(
        buffer,
        workspace_area.x,
        workspace_area.y,
        workspace_area.width,
        " spaces",
        Style::default()
            .fg(palette.overlay0)
            .add_modifier(Modifier::BOLD),
    );

    let entries = workspace_entries(snapshot, state.collapsed_groups);
    let labeled = super::labels::LabeledSnapshot::of_endpoint(
        snapshot,
        state.endpoints,
        state.active_endpoint_id,
    );
    let body = Rect::new(
        workspace_area.x,
        workspace_area.y.saturating_add(WORKSPACE_HEADER_ROWS),
        workspace_area.width,
        workspace_area
            .height
            .saturating_sub(WORKSPACE_HEADER_ROWS + 1),
    );
    hits.workspace_body = body;
    let row_heights = entries
        .iter()
        .map(|entry| {
            snapshot
                .workspaces
                .get(entry.index)
                .map(|_| {
                    workspace_rows(
                        labeled,
                        entry.index,
                        entry.status,
                        entry.depth > 0,
                        &config.spaces,
                    )
                    .height()
                })
                .unwrap_or(1)
        })
        .collect::<Vec<_>>();
    let gaps = entries
        .iter()
        .enumerate()
        .map(|(index, _)| {
            entries
                .get(index + 1)
                .map_or(0, |next| u16::from(next.depth == 0) * config.spaces.row_gap)
        })
        .collect::<Vec<_>>();
    let mut metrics = super::scroll::list_scroll_metrics(
        &row_heights,
        &gaps,
        body.height,
        *state.workspace_scroll,
    );
    if !body.is_empty() && std::mem::take(state.reveal_focused_workspace) {
        if let Some(target) = entries
            .iter()
            .position(|entry| snapshot.workspaces[entry.index].focused)
        {
            *state.workspace_scroll = super::scroll::list_scroll_start_to_reveal(
                &row_heights,
                &gaps,
                body.height,
                *state.workspace_scroll,
                target,
            );
            metrics = super::scroll::list_scroll_metrics(
                &row_heights,
                &gaps,
                body.height,
                *state.workspace_scroll,
            );
        }
    }
    hits.workspace_max_scroll = metrics.max_offset_from_bottom;
    hits.workspace_scroll_metrics = Some(metrics);
    *state.workspace_scroll = metrics
        .max_offset_from_bottom
        .saturating_sub(metrics.offset_from_bottom);
    let show_scrollbar = metrics.max_offset_from_bottom > 0 && body.width > 1;
    let content_width = body.width.saturating_sub(u16::from(show_scrollbar));
    let mut y = body.y;
    for (entry_position, entry) in entries.iter().enumerate().skip(*state.workspace_scroll) {
        let Some(workspace) = snapshot.workspaces.get(entry.index) else {
            continue;
        };
        let status = entry.status;
        let rows = workspace_rows(
            labeled,
            entry.index,
            status,
            entry.depth > 0,
            &config.spaces,
        );
        let row_height = rows.height().min(body.height);
        if y.saturating_add(row_height) > body.bottom() {
            break;
        }
        let rect = Rect::new(body.x, y, content_width, row_height);
        let selected = state.selected_workspace_id.is_some_and(|target| {
            target.matches(state.active_endpoint_id, &workspace.workspace_id)
        });
        let dragged = state.dragged_workspace_id == Some(workspace.workspace_id.as_str());
        if selected {
            buffer.set_style(rect, Style::default().bg(palette.selection_bg));
        } else if dragged {
            buffer.set_style(rect, Style::default().bg(palette.surface1));
        } else if workspace.focused {
            buffer.set_style(rect, Style::default().bg(palette.active_row_bg));
        }
        render_workspace_rows(
            buffer,
            rect,
            status,
            status_icon(
                status,
                config.status_indicators,
                &config.status_icons,
                super::status_frames::row_phase("", &workspace.workspace_id),
            ),
            entry,
            rows,
            workspace.focused,
            selected,
            state.selected_workspace_id.is_some(),
            dragged,
            config,
        );
        let group_toggle = render_parent_group_toggle(
            buffer,
            rect,
            snapshot,
            entry.index,
            state.collapsed_groups,
            palette,
        );
        hits.workspaces.push(WorkspaceHit {
            rect,
            endpoint_id: ClientEndpointId::Local,
            workspace_id: workspace.workspace_id.clone(),
            indented: entry.depth > 0,
            group_toggle,
        });
        let gap = entries
            .get(entry_position + 1)
            .map_or(0, |next| u16::from(next.depth == 0) * config.spaces.row_gap);
        y = y.saturating_add(row_height + gap);
    }

    if show_scrollbar {
        let track = Rect::new(body.right().saturating_sub(1), body.y, 1, body.height);
        hits.workspace_scrollbar = track;
        super::scroll::render_list_scrollbar(buffer, track, metrics, palette);
    }

    if let Some(row) = state.workspace_drop_indicator_row.filter(|row| {
        *row >= workspace_area.y.saturating_add(1)
            && *row < workspace_area.bottom().saturating_sub(1)
    }) {
        put_text(
            buffer,
            body.x,
            row,
            body.width,
            &"─".repeat(body.width as usize),
            Style::default().fg(palette.accent),
        );
    }

    let footer_y = workspace_area.bottom().saturating_sub(1);
    if config.mouse_capture {
        hits.new_workspace = Rect::new(
            workspace_area.x,
            footer_y,
            5.min(workspace_area.width),
            u16::from(workspace_area.height > 0),
        );
        put_text(
            buffer,
            workspace_area.x,
            footer_y,
            workspace_area.width,
            " new",
            Style::default().fg(palette.overlay0),
        );
        let attention = super::super::global_menu::global_menu_attention(snapshot);
        let launcher_width = if attention { 8 } else { 6 }.min(workspace_area.width);
        hits.global_launcher = Rect::new(
            workspace_area.right().saturating_sub(launcher_width),
            footer_y,
            launcher_width,
            1,
        );
        if attention {
            let start_x = workspace_area.right().saturating_sub(6);
            put_text(
                buffer,
                start_x,
                footer_y,
                2,
                "● ",
                Style::default()
                    .fg(palette.accent)
                    .add_modifier(Modifier::BOLD),
            );
            put_text(
                buffer,
                start_x.saturating_add(2),
                footer_y,
                4,
                "menu",
                Style::default().fg(palette.overlay0),
            );
        } else {
            put_right_text(
                buffer,
                workspace_area,
                footer_y,
                "menu",
                Style::default().fg(palette.overlay0),
            );
        }
    }

    super::render_agent_panel(
        buffer,
        detail_area,
        labeled,
        config,
        state.agent_scroll,
        hits,
    );

    hits.sidebar_toggle = Rect::new(
        area.right().saturating_sub(2),
        area.bottom().saturating_sub(1),
        u16::from(area.width > 1),
        u16::from(area.height > 0),
    );
    put_text(
        buffer,
        hits.sidebar_toggle.x,
        hits.sidebar_toggle.y,
        hits.sidebar_toggle.width,
        "«",
        Style::default().fg(palette.overlay0),
    );
}

pub(crate) fn workspace_tree_nodes(
    snapshot: &ClientShellSnapshot,
) -> Vec<crate::workspace_tree::WorkspaceNode<'_>> {
    snapshot
        .workspaces
        .iter()
        .map(|workspace| crate::workspace_tree::WorkspaceNode {
            id: &workspace.workspace_id,
            worktree_key: workspace
                .worktree
                .as_ref()
                .map(|worktree| worktree.key.as_str()),
            is_linked_worktree: workspace
                .worktree
                .as_ref()
                .is_some_and(|worktree| worktree.is_linked_worktree),
            parent_id: workspace.parent_workspace_id.as_deref(),
        })
        .collect()
}

/// Per-projection facts computed once from the snapshot, reused by every row.
struct Projection {
    /// Explicit parent index for each workspace, or `None` for roots and linked members.
    parent_of: Vec<Option<usize>>,
    /// Absolute depth: 0 for roots and group roots, 1 for their direct display children.
    depth: Vec<usize>,
    /// Status aggregated over each node and its whole subtree.
    aggregated: Vec<crate::api::schema::AgentStatus>,
    focused_index: Option<usize>,
}

impl Projection {
    /// Index of the focused workspace when it is an explicit descendant of `index`.
    fn focused_descendant(&self, index: usize) -> Option<usize> {
        let focused = self.focused_index?;
        if focused == index {
            return None;
        }
        let mut current = focused;
        while let Some(parent) = self.parent_of[current] {
            if parent == index {
                return Some(focused);
            }
            current = parent;
        }
        None
    }
}

/// Maps each explicit parent to its children and computes depths, so that a
/// single projection feeds every row without per-row tree work.
fn project_tree(
    nodes: &[crate::workspace_tree::WorkspaceNode<'_>],
    grouped: &HashSet<&str>,
    explicit: &HashMap<usize, Vec<usize>>,
) -> Projection {
    let n = nodes.len();
    let explicit_child = explicit
        .values()
        .flatten()
        .copied()
        .collect::<HashSet<usize>>();
    let mut parent_of = vec![None; n];
    for (parent, kids) in explicit {
        for kid in kids {
            parent_of[*kid] = Some(*parent);
        }
    }

    let mut depth = vec![0usize; n];
    // BFS over explicit links from all display roots. Linked worktrees hang at
    // depth 1 under their group root and are never explicit children.
    let mut queue = Vec::<usize>::new();
    let mut cursor = 0;
    let mut seen_keys = HashSet::<&str>::new();
    for (index, node) in nodes.iter().enumerate() {
        if explicit_child.contains(&index) || node.is_linked_worktree {
            continue;
        }
        let key = node.worktree_key.filter(|key| grouped.contains(key));
        if key.is_some_and(|key| !seen_keys.insert(key)) {
            continue;
        }
        match key {
            Some(key) => {
                for (member, member_node) in nodes.iter().enumerate() {
                    if !member_node.is_linked_worktree && member_node.worktree_key == Some(key) {
                        depth[member] = 0;
                        queue.push(member);
                    }
                }
            }
            None => {
                depth[index] = 0;
                queue.push(index);
            }
        }
    }
    for (index, node) in nodes.iter().enumerate() {
        if node.is_linked_worktree {
            depth[index] = 1;
        }
    }
    while cursor < queue.len() {
        let parent = queue[cursor];
        cursor += 1;
        if let Some(kids) = explicit.get(&parent) {
            for kid in kids {
                depth[*kid] = depth[parent] + 1;
                queue.push(*kid);
            }
        }
    }

    Projection {
        parent_of,
        depth,
        aggregated: Vec::new(),
        focused_index: None,
    }
}

fn max_status(
    a: crate::api::schema::AgentStatus,
    b: crate::api::schema::AgentStatus,
) -> crate::api::schema::AgentStatus {
    if status_priority(b) > status_priority(a) {
        b
    } else {
        a
    }
}

/// Postorder status aggregation: a node shows the priority maximum of itself,
/// every explicit descendant, and (for a group root) its linked worktrees.
fn aggregate_statuses(
    snapshot: &ClientShellSnapshot,
    nodes: &[crate::workspace_tree::WorkspaceNode<'_>],
    grouped: &HashSet<&str>,
    explicit: &HashMap<usize, Vec<usize>>,
    depth: &[usize],
) -> Vec<crate::api::schema::AgentStatus> {
    let n = nodes.len();
    let mut aggregated = snapshot
        .workspaces
        .iter()
        .map(|workspace| workspace.agent_status)
        .collect::<Vec<_>>();
    let mut linked = HashMap::<&str, Vec<usize>>::new();
    for (index, node) in nodes.iter().enumerate() {
        if node.is_linked_worktree {
            if let Some(key) = node.worktree_key {
                linked.entry(key).or_default().push(index);
            }
        }
    }
    // Children have greater depth than their parent, so descending depth gives
    // a postorder where every child is aggregated before its parent.
    let mut order = (0..n).collect::<Vec<_>>();
    order.sort_by_key(|index| std::cmp::Reverse(depth[*index]));
    for index in order {
        let mut best = snapshot.workspaces[index].agent_status;
        if let Some(kids) = explicit.get(&index) {
            for kid in kids {
                best = max_status(best, aggregated[*kid]);
            }
        }
        if !nodes[index].is_linked_worktree {
            if let Some(key) = nodes[index]
                .worktree_key
                .filter(|key| grouped.contains(key))
            {
                if let Some(members) = linked.get(key) {
                    for member in members {
                        best = max_status(best, snapshot.workspaces[*member].agent_status);
                    }
                }
            }
        }
        aggregated[index] = best;
    }
    aggregated
}

/// Whether the node at `index` is collapsed: it has explicit children and its
/// collapse key is present. Linked worktrees and leaves never collapse.
fn node_is_collapsed(
    snapshot: &ClientShellSnapshot,
    explicit: &HashMap<usize, Vec<usize>>,
    collapsed_groups: &HashSet<String>,
    index: usize,
) -> bool {
    if explicit.get(&index).is_none() {
        return false;
    }
    let Some(workspace) = snapshot.workspaces.get(index) else {
        return false;
    };
    collapsed_groups.contains(&explicit_group_key(&workspace.workspace_id))
}

/// Appends `children` (display siblings) at `depth` and, recursively, their
/// subtrees. The walk is iterative; a collapsed node hides every descendant
/// except the focused one, which is emitted directly at its absolute depth.
fn walk_children(
    snapshot: &ClientShellSnapshot,
    projection: &Projection,
    explicit: &HashMap<usize, Vec<usize>>,
    collapsed_groups: &HashSet<String>,
    children: Vec<usize>,
    depth: usize,
    entries: &mut Vec<WorkspaceEntry>,
) {
    struct Frame {
        members: Vec<usize>,
        depth: usize,
        next: usize,
    }
    let mut stack = vec![Frame {
        members: children,
        depth,
        next: 0,
    }];
    while let Some(frame) = stack.last_mut() {
        if frame.next >= frame.members.len() {
            stack.pop();
            continue;
        }
        let index = frame.members[frame.next];
        let depth = frame.depth;
        frame.next += 1;
        let last_child = frame.next >= frame.members.len();
        entries.push(WorkspaceEntry {
            index,
            depth,
            last_child,
            status: projection.aggregated[index],
        });
        if node_is_collapsed(snapshot, explicit, collapsed_groups, index) {
            if let Some(focused) = projection.focused_descendant(index) {
                entries.push(WorkspaceEntry {
                    index: focused,
                    depth: projection.depth[focused],
                    last_child: true,
                    status: projection.aggregated[focused],
                });
            }
            continue;
        }
        let kids = explicit.get(&index).cloned().unwrap_or_default();
        if !kids.is_empty() {
            stack.push(Frame {
                members: kids,
                depth: depth + 1,
                next: 0,
            });
        }
    }
}

pub(crate) fn workspace_entries(
    snapshot: &ClientShellSnapshot,
    collapsed_groups: &HashSet<String>,
) -> Vec<WorkspaceEntry> {
    let nodes = workspace_tree_nodes(snapshot);
    let grouped = crate::workspace_tree::grouped_worktree_keys(&nodes);
    let explicit = crate::workspace_tree::explicit_children(&nodes);
    let mut projection = project_tree(&nodes, &grouped, &explicit);
    projection.focused_index = snapshot
        .workspaces
        .iter()
        .position(|workspace| workspace.focused);
    projection.aggregated =
        aggregate_statuses(snapshot, &nodes, &grouped, &explicit, &projection.depth);

    let explicit_child = explicit
        .values()
        .flatten()
        .copied()
        .collect::<HashSet<usize>>();
    let mut members = HashMap::<&str, Vec<usize>>::new();
    for (index, workspace) in snapshot.workspaces.iter().enumerate() {
        if let Some(worktree) = &workspace.worktree {
            members.entry(&worktree.key).or_default().push(index);
        }
    }

    let mut entries = Vec::new();
    let mut emitted = HashSet::<&str>::new();
    for (index, workspace) in snapshot.workspaces.iter().enumerate() {
        if explicit_child.contains(&index) {
            continue;
        }
        let Some(worktree) = workspace
            .worktree
            .as_ref()
            .filter(|worktree| grouped.contains(worktree.key.as_str()))
        else {
            entries.push(WorkspaceEntry {
                index,
                depth: 0,
                last_child: false,
                status: projection.aggregated[index],
            });
            if node_is_collapsed(snapshot, &explicit, collapsed_groups, index) {
                if let Some(focused) = projection.focused_descendant(index) {
                    entries.push(WorkspaceEntry {
                        index: focused,
                        depth: projection.depth[focused],
                        last_child: true,
                        status: projection.aggregated[focused],
                    });
                }
                continue;
            }
            let children = explicit.get(&index).cloned().unwrap_or_default();
            walk_children(
                snapshot,
                &projection,
                &explicit,
                collapsed_groups,
                children,
                1,
                &mut entries,
            );
            continue;
        };
        if !emitted.insert(&worktree.key) {
            continue;
        }
        let Some(group_members) = members.get(worktree.key.as_str()) else {
            continue;
        };
        let is_linked = |member: usize| {
            snapshot.workspaces[member]
                .worktree
                .as_ref()
                .is_some_and(|worktree| worktree.is_linked_worktree)
        };
        let roots = group_members
            .iter()
            .copied()
            .filter(|member| !is_linked(*member))
            .collect::<Vec<_>>();
        for parent in &roots {
            entries.push(WorkspaceEntry {
                index: *parent,
                depth: 0,
                last_child: false,
                status: projection.aggregated[*parent],
            });
        }
        if collapsed_groups.contains(worktree.key.as_str()) {
            if let Some(focused) = projection.focused_index {
                let in_group = snapshot.workspaces[focused]
                    .worktree
                    .as_ref()
                    .is_some_and(|member| member.is_linked_worktree && member.key == worktree.key)
                    || roots
                        .iter()
                        .any(|root| projection.focused_descendant(*root) == Some(focused));
                let is_root = roots.contains(&focused);
                if in_group && !is_root {
                    entries.push(WorkspaceEntry {
                        index: focused,
                        depth: projection.depth[focused],
                        last_child: true,
                        status: projection.aggregated[focused],
                    });
                }
            }
            continue;
        }
        let children = group_members
            .iter()
            .copied()
            .filter(|member| is_linked(*member))
            .chain(
                roots
                    .iter()
                    .filter_map(|root| explicit.get(root))
                    .flatten()
                    .copied(),
            )
            .collect::<Vec<_>>();
        walk_children(
            snapshot,
            &projection,
            &explicit,
            collapsed_groups,
            children,
            1,
            &mut entries,
        );
    }
    entries
}

const EXPLICIT_GROUP_PREFIX: &str = "workspace-parent:";

/// Collapse key of a parent whose only children are explicit ones.
pub(in crate::client::shell) fn explicit_group_key(workspace_id: &str) -> String {
    format!("{EXPLICIT_GROUP_PREFIX}{workspace_id}")
}

/// Workspace ids can return after a restart, so a closed parent must not leave
/// its collapse key behind for a new workspace to inherit.
pub(in crate::client::shell) fn prune_explicit_group_keys(
    groups: &mut HashSet<String>,
    snapshot: &ClientShellSnapshot,
) {
    groups.retain(|key| {
        key.strip_prefix(EXPLICIT_GROUP_PREFIX).is_none_or(|id| {
            snapshot
                .workspaces
                .iter()
                .any(|workspace| workspace.workspace_id == id)
        })
    });
}

pub(in crate::client::shell) fn has_explicit_children(
    snapshot: &ClientShellSnapshot,
    workspace: &ClientShellWorkspace,
) -> bool {
    snapshot.workspaces.iter().any(|candidate| {
        candidate.parent_workspace_id.as_deref() == Some(workspace.workspace_id.as_str())
    }) && !workspace
        .worktree
        .as_ref()
        .is_some_and(|worktree| worktree.is_linked_worktree)
}

pub(in crate::client::shell) fn parent_group_key(
    snapshot: &ClientShellSnapshot,
    index: usize,
) -> Option<String> {
    let workspace = snapshot.workspaces.get(index)?;
    let worktree_key = workspace
        .worktree
        .as_ref()
        .filter(|worktree| !worktree.is_linked_worktree)
        .filter(|worktree| {
            snapshot.workspaces.iter().any(|candidate| {
                candidate.worktree.as_ref().is_some_and(|candidate| {
                    candidate.key == worktree.key && candidate.is_linked_worktree
                })
            })
        })
        .map(|worktree| worktree.key.clone());
    worktree_key.or_else(|| {
        has_explicit_children(snapshot, workspace)
            .then(|| explicit_group_key(&workspace.workspace_id))
    })
}

pub(in crate::client::shell) fn workspace_close_is_group(
    snapshot: &ClientShellSnapshot,
    workspace: &ClientShellWorkspace,
) -> bool {
    let Some(worktree) = workspace
        .worktree
        .as_ref()
        .filter(|worktree| !worktree.is_linked_worktree)
    else {
        return false;
    };
    let mut has_child = false;
    for member in &snapshot.workspaces {
        if member.workspace_id == workspace.workspace_id {
            continue;
        }
        if let Some(candidate) = member
            .worktree
            .as_ref()
            .filter(|candidate| candidate.key == worktree.key)
        {
            if !candidate.is_linked_worktree {
                return false;
            }
            has_child = true;
        }
    }
    has_child
}

pub(in crate::client::shell) fn render_parent_group_toggle(
    buffer: &mut Buffer,
    workspace_rect: Rect,
    snapshot: &ClientShellSnapshot,
    workspace_index: usize,
    collapsed_groups: &HashSet<String>,
    palette: &Palette,
) -> Option<(Rect, String)> {
    let key = parent_group_key(snapshot, workspace_index)?;
    let toggle = Rect::new(
        workspace_rect.right().saturating_sub(1),
        workspace_rect.y,
        1,
        1,
    );
    put_text(
        buffer,
        toggle.x,
        toggle.y,
        toggle.width,
        if collapsed_groups.contains(&key) {
            "▸"
        } else {
            "▾"
        },
        Style::default().fg(palette.accent),
    );
    Some((toggle, key))
}

/// Resolved rows of one workspace block in the spaces panel.
pub(in crate::client::shell) struct WorkspaceRows {
    pub(in crate::client::shell) rows: Vec<Vec<crate::ui::ResolvedToken>>,
    /// Row of the active tab when it is not the first tab; drawn with a tree
    /// branch like an explicit child workspace.
    pub(in crate::client::shell) tab_row: Option<usize>,
}

impl WorkspaceRows {
    /// Height of the block, counted the same way for layout, drawing, and hits.
    pub(in crate::client::shell) fn height(&self) -> u16 {
        self.rows.len().max(1).min(u16::MAX as usize) as u16
    }
}

/// Two-space indent plus the branch connector of a first line at `depth` (≥ 1).
fn tree_first_prefix(depth: usize, last_child: bool) -> String {
    let mut prefix = "  ".repeat(depth - 1);
    prefix.push_str(if last_child { "└ " } else { "├ " });
    prefix
}

/// Continuation line: the connector is replaced by two spaces, leaving `2 × depth` spaces.
fn tree_continuation_prefix(depth: usize) -> String {
    "  ".repeat(depth)
}

/// The active non-first tab is drawn as a leaf child one level below the block.
fn tree_tab_prefix(depth: usize) -> String {
    format!("{}└ ", "  ".repeat(depth))
}

pub(in crate::client::shell) fn workspace_rows(
    labeled: super::labels::LabeledSnapshot<'_>,
    workspace_index: usize,
    status: crate::api::schema::AgentStatus,
    nested: bool,
    config: &SpacesSidebarConfig,
) -> WorkspaceRows {
    let Some(workspace) = labeled.snapshot.workspaces.get(workspace_index) else {
        return WorkspaceRows {
            rows: Vec::new(),
            tab_row: None,
        };
    };
    let fallback = if nested && !workspace.custom_label {
        workspace
            .branch
            .as_deref()
            .and_then(|branch| branch.strip_prefix("worktree/").or(Some(branch)))
            .unwrap_or(&workspace.label)
    } else {
        &workspace.label
    };
    let facts = labeled.workspace_facts(workspace_index);
    let auto_label = labeled.workspace_auto_label(workspace_index);
    let token_values = workspace.tokens.iter().cloned().collect::<HashMap<_, _>>();
    let mut rows = crate::ui::sidebar_space_rows(
        config,
        crate::ui::SpaceTokenContext {
            workspace: &labeled.workspace_label(workspace_index, fallback),
            branch: workspace.branch.as_deref(),
            state_text: status_text(status),
            ahead_behind: workspace.git_ahead_behind,
            tokens: &token_values,
            suppress_git_details: nested,
            symbol: facts.symbol,
            place: facts.place,
            app: facts.app,
            auto_label: auto_label.as_deref(),
            first_tab_active: labeled.active_later_tab(workspace_index).is_none(),
        },
    );
    let tab_row = labeled
        .active_later_tab(workspace_index)
        .filter(|&tab_index| super::labels::tab_has_facts(&labeled.snapshot.tabs[tab_index]))
        .and_then(|tab_index| {
            let text = labeled.tab_label(tab_index).into_owned();
            let style = crate::ui::sidebar_space_tab_row_style(config, &text, &token_values)?;
            let index = rows.len().min(1);
            rows.insert(
                index,
                vec![crate::ui::ResolvedToken {
                    kind: crate::ui::ResolvedTokenKind::Workspace(text),
                    style,
                }],
            );
            Some(index)
        });
    WorkspaceRows { rows, tab_row }
}

pub(in crate::client::shell) fn render_workspace_rows(
    buffer: &mut Buffer,
    area: Rect,
    status: crate::api::schema::AgentStatus,
    state_icon: &str,
    entry: &WorkspaceEntry,
    rows: WorkspaceRows,
    focused: bool,
    selected: bool,
    navigating: bool,
    dragged: bool,
    config: &ClientShellConfig,
) {
    let palette = &config.palette;
    let panel_text = config.sidebar_panel_text();
    let WorkspaceRows { rows, tab_row } = rows;
    // The navigation cursor and a dragged block keep their background over token fills.
    let cursor = selected || dragged;
    let mut filled = Vec::new();
    for (row_index, row) in rows.iter().enumerate() {
        let y = area.y + row_index as u16;
        if y >= area.bottom() {
            break;
        }
        let fill = crate::ui::sidebar_row_fill(row).filter(|_| !cursor);
        if let Some(fill) = fill {
            buffer.set_style(
                Rect::new(area.x, y, area.width, 1),
                Style::default().bg(fill),
            );
            filled.push(y);
        }
        let mut x = area.x;
        if tab_row == Some(row_index) {
            x = put_segment(
                buffer,
                x,
                y,
                area.right(),
                &tree_tab_prefix(entry.depth),
                Style::default().fg(palette.overlay0),
            );
        } else if entry.depth > 0 {
            let prefix = if row_index == 0 {
                tree_first_prefix(entry.depth, entry.last_child)
            } else {
                tree_continuation_prefix(entry.depth)
            };
            x = put_segment(
                buffer,
                x,
                y,
                area.right(),
                &prefix,
                Style::default().fg(palette.overlay0),
            );
        } else if row_index == 0 {
            x = x.saturating_add(1);
        } else {
            x = x.saturating_add(3);
        }
        let highlighted = focused || dragged;
        let workspace_style = Style::default()
            .fg(if highlighted {
                palette.text
            } else {
                palette.subtext0
            })
            .add_modifier(if highlighted {
                Modifier::BOLD
            } else {
                Modifier::empty()
            });
        let secondary_style = Style::default().fg(if focused {
            palette.mauve
        } else {
            palette.overlay0
        });
        let spans = crate::ui::resolved_token_spans(
            row,
            (
                state_icon,
                Style::default().fg(status_color(status, palette)),
            ),
            Style::default().fg(status_color(status, palette)),
            workspace_style,
            secondary_style,
            Style::default().fg(palette.overlay1),
            palette,
            area.right().saturating_sub(2).saturating_sub(x) as usize,
            crate::ui::SidebarTokenPaint {
                panel_text,
                cursor,
                fill,
            },
        );
        Paragraph::new(Line::from(spans)).render(
            Rect::new(x, y, area.right().saturating_sub(2).saturating_sub(x), 1),
            buffer,
        );
    }

    let background = if selected {
        Some(workspace_selection_background(palette))
    } else if dragged {
        Some(palette.surface1)
    } else if focused {
        Some(workspace_active_background(palette, navigating))
    } else {
        None
    };
    if let Some(background) = background {
        for y in (area.y..area.bottom()).filter(|y| !filled.contains(y)) {
            for x in area.x..area.right() {
                buffer[(x, y)].set_bg(background);
            }
        }
    }
}
