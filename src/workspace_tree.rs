//! Pure workspace tree logic: the explicit parent/child link on top of the
//! `state.workspaces` order and worktree group membership.
//!
//! The module knows neither the server nor the client: the server checks its
//! invariants here, the sidebar builds entries, keys and the CLI plan moves.

use std::collections::{HashMap, HashSet};

use crate::api::schema::{Method, WorkspaceMoveBlockParams, WorkspaceMoveParams};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct WorkspaceNode<'a> {
    pub id: &'a str,
    pub worktree_key: Option<&'a str>,
    pub is_linked_worktree: bool,
    pub parent_id: Option<&'a str>,
}

/// Keys of worktree groups that have both a root and a linked child.
pub(crate) fn grouped_worktree_keys<'a>(nodes: &[WorkspaceNode<'a>]) -> HashSet<&'a str> {
    let linked = nodes
        .iter()
        .filter(|node| node.is_linked_worktree)
        .filter_map(|node| node.worktree_key)
        .collect::<HashSet<_>>();
    nodes
        .iter()
        .filter(|node| !node.is_linked_worktree)
        .filter_map(|node| node.worktree_key)
        .filter(|key| linked.contains(key))
        .collect()
}

/// Index of the effective explicit parent. A link that breaks the tree
/// invariants has no effect: a missing or self reference, a linked worktree
/// parent, or a child inside a worktree group. A parent may itself have a
/// parent at any depth.
pub(crate) fn effective_parent_index(
    nodes: &[WorkspaceNode<'_>],
    grouped: &HashSet<&str>,
    index: usize,
) -> Option<usize> {
    let node = nodes.get(index)?;
    let parent_id = node.parent_id?;
    if node.is_linked_worktree || node.worktree_key.is_some_and(|key| grouped.contains(key)) {
        return None;
    }
    let parent_index = nodes
        .iter()
        .position(|candidate| candidate.id == parent_id)?;
    let parent = &nodes[parent_index];
    (parent_index != index && !parent.is_linked_worktree).then_some(parent_index)
}

/// Explicit children of each parent, in `state.workspaces` order.
pub(crate) fn explicit_children(nodes: &[WorkspaceNode<'_>]) -> HashMap<usize, Vec<usize>> {
    let mut children = HashMap::<usize, Vec<usize>>::new();
    if nodes.iter().all(|node| node.parent_id.is_none()) {
        return children;
    }
    let grouped = grouped_worktree_keys(nodes);
    for index in 0..nodes.len() {
        if let Some(parent) = effective_parent_index(nodes, &grouped, index) {
            children.entry(parent).or_default().push(index);
        }
    }
    children
}

/// Indices whose link has no effect and must be cleared: missing or self
/// parent, a linked worktree in child or parent role, or a worktree group root
/// kept as a child. Cycles are resolved instead during restore.
pub(crate) fn invalid_parent_links(nodes: &[WorkspaceNode<'_>]) -> Vec<usize> {
    let grouped = grouped_worktree_keys(nodes);
    (0..nodes.len())
        .filter(|index| {
            nodes[*index].parent_id.is_some()
                && effective_parent_index(nodes, &grouped, *index).is_none()
        })
        .collect()
}

/// Indices to detach while restoring a snapshot. Hard-invalid links are cleared
/// first; otherwise the link is considered in `state.workspaces` order and kept
/// unless it would close a cycle among already-accepted links. The result is a
/// deterministic acyclic forest, so restoring damaged snapshots never loops.
pub(crate) fn invalid_parent_links_for_restore(nodes: &[WorkspaceNode<'_>]) -> Vec<usize> {
    let grouped = grouped_worktree_keys(nodes);
    let parent_index_by_id = nodes
        .iter()
        .enumerate()
        .map(|(index, node)| (node.id, index))
        .collect::<HashMap<_, _>>();
    let mut accepted = HashMap::<usize, usize>::new();
    let mut detached = Vec::new();
    for index in 0..nodes.len() {
        let node = &nodes[index];
        let Some(parent_id) = node.parent_id else {
            continue;
        };
        if node.is_linked_worktree || node.worktree_key.is_some_and(|key| grouped.contains(key)) {
            detached.push(index);
            continue;
        }
        let Some(&parent_index) = parent_index_by_id.get(parent_id) else {
            detached.push(index);
            continue;
        };
        if parent_index == index || nodes[parent_index].is_linked_worktree {
            detached.push(index);
            continue;
        }
        let mut current = Some(parent_index);
        let mut seen = HashSet::new();
        let mut closes_cycle = false;
        while let Some(ancestor) = current {
            if ancestor == index {
                closes_cycle = true;
                break;
            }
            if !seen.insert(ancestor) {
                closes_cycle = true;
                break;
            }
            current = accepted.get(&ancestor).copied();
        }
        if closes_cycle {
            detached.push(index);
            continue;
        }
        accepted.insert(index, parent_index);
    }
    detached
}

/// Whether assigning `parent` as the parent of `child` (or of the new node
/// when `child` is `None`) would close a cycle. The walk is iterative and
/// guards against pre-existing cycles in corrupted data: reaching the moved
/// node or a repeated other id both refuse the link.
fn would_create_cycle(nodes: &[WorkspaceNode<'_>], child: Option<usize>, parent: usize) -> bool {
    let mut visited = HashSet::new();
    let mut current = Some(parent);
    while let Some(index) = current {
        if child == Some(index) {
            return true;
        }
        if !visited.insert(index) {
            return true;
        }
        current = nodes[index]
            .parent_id
            .and_then(|parent_id| nodes.iter().position(|node| node.id == parent_id));
    }
    false
}

/// Why a parent link is refused: the API error code and message.
pub(crate) fn parent_link_error(
    nodes: &[WorkspaceNode<'_>],
    child: Option<usize>,
    parent: usize,
) -> Option<(&'static str, &'static str)> {
    let parent_node = nodes.get(parent)?;
    if child == Some(parent) {
        return Some((
            "workspace_parent_self",
            "a workspace cannot be its own parent",
        ));
    }
    if would_create_cycle(nodes, child, parent) {
        return Some((
            "workspace_parent_cycle",
            "assigning this parent would create a cycle",
        ));
    }
    if parent_node.is_linked_worktree {
        return Some((
            "workspace_parent_worktree_child",
            "a linked worktree workspace cannot be a parent",
        ));
    }
    let child_node = nodes.get(child?)?;
    if child_node.is_linked_worktree {
        return Some((
            "workspace_parent_worktree_child",
            "a linked worktree workspace stays in its worktree group",
        ));
    }
    if child_node
        .worktree_key
        .is_some_and(|key| grouped_worktree_keys(nodes).contains(key))
    {
        return Some((
            "workspace_parent_worktree_group",
            "the root of a worktree group cannot have a parent",
        ));
    }
    None
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum WorkspaceMovePlacement {
    Before(String),
    After(String),
    Index(usize),
    Up,
    Down,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct WorkspaceMoveError(pub String);

/// A top-level sidebar entry: a root with all of its children.
struct RootUnit {
    /// First member ignoring explicit children: the sidebar positions the entry by it.
    anchor: usize,
    /// All block members in `state.workspaces` order.
    members: Vec<usize>,
}

/// Source and all of its explicit descendants (any depth) in
/// `state.workspaces` order. The walk is iterative.
pub(crate) fn subtree_indexes(children: &HashMap<usize, Vec<usize>>, source: usize) -> Vec<usize> {
    let mut members = vec![source];
    let mut cursor = 0;
    while cursor < members.len() {
        if let Some(kids) = children.get(&members[cursor]) {
            members.extend(kids.iter().copied());
        }
        cursor += 1;
    }
    members.sort_unstable();
    members.dedup();
    members
}

fn root_units(
    nodes: &[WorkspaceNode<'_>],
    grouped: &HashSet<&str>,
    children: &HashMap<usize, Vec<usize>>,
) -> Vec<RootUnit> {
    let mut seen_keys = HashSet::new();
    let is_child = children
        .values()
        .flatten()
        .copied()
        .collect::<HashSet<usize>>();
    let mut units = Vec::new();
    for (index, node) in nodes.iter().enumerate() {
        if is_child.contains(&index) {
            continue;
        }
        let key = node.worktree_key.filter(|key| grouped.contains(key));
        if key.is_some_and(|key| !seen_keys.insert(key)) {
            continue;
        }
        let anchors = match key {
            Some(key) => nodes
                .iter()
                .enumerate()
                .filter(|(_, member)| member.worktree_key == Some(key))
                .map(|(member, _)| member)
                .collect::<Vec<_>>(),
            None => vec![index],
        };
        let mut members = Vec::new();
        for anchor in &anchors {
            members.extend(subtree_indexes(children, *anchor));
        }
        members.sort_unstable();
        members.dedup();
        units.push(RootUnit {
            anchor: index,
            members,
        });
    }
    units
}

/// Insert position among the remaining entries of the same level.
fn destination(
    placement: &WorkspaceMovePlacement,
    position: usize,
    count: usize,
    position_of: impl Fn(&str) -> Result<usize, WorkspaceMoveError>,
) -> Result<Option<usize>, WorkspaceMoveError> {
    let dest = match placement {
        WorkspaceMovePlacement::Before(target) => position_of(target)?,
        WorkspaceMovePlacement::After(target) => position_of(target)? + 1,
        WorkspaceMovePlacement::Index(index) => {
            if *index >= count {
                return Err(WorkspaceMoveError(format!(
                    "index {index} is out of bounds for {count} positions"
                )));
            }
            *index
        }
        WorkspaceMovePlacement::Up => match position.checked_sub(1) {
            Some(dest) => dest,
            None => return Ok(None),
        },
        WorkspaceMovePlacement::Down => {
            if position + 1 >= count {
                return Ok(None);
            }
            position + 1
        }
    };
    Ok((dest != position).then_some(dest))
}

/// The API method that moves a workspace. `Ok(None)` means it is already there.
pub(crate) fn plan_workspace_move(
    nodes: &[WorkspaceNode<'_>],
    source: &str,
    placement: &WorkspaceMovePlacement,
) -> Result<Option<Method>, WorkspaceMoveError> {
    let source_index = nodes
        .iter()
        .position(|node| node.id == source)
        .ok_or_else(|| WorkspaceMoveError(format!("workspace {source} not found")))?;
    let grouped = grouped_worktree_keys(nodes);
    let children = explicit_children(nodes);
    let source_node = &nodes[source_index];
    let siblings = if let Some(parent) = effective_parent_index(nodes, &grouped, source_index) {
        children.get(&parent).cloned()
    } else {
        source_node
            .worktree_key
            .filter(|key| source_node.is_linked_worktree && grouped.contains(key))
            .map(|key| {
                nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, node)| node.is_linked_worktree && node.worktree_key == Some(key))
                    .map(|(index, _)| index)
                    .collect()
            })
    };
    if let Some(siblings) = siblings {
        return plan_child_move(nodes, &children, source_index, &siblings, placement);
    }
    plan_root_move(nodes, source_index, &grouped, &children, placement)
}

fn plan_child_move(
    nodes: &[WorkspaceNode<'_>],
    children: &HashMap<usize, Vec<usize>>,
    source_index: usize,
    siblings: &[usize],
    placement: &WorkspaceMovePlacement,
) -> Result<Option<Method>, WorkspaceMoveError> {
    let source = nodes[source_index].id;
    let Some(position) = siblings.iter().position(|index| *index == source_index) else {
        return Ok(None);
    };
    let remaining = siblings
        .iter()
        .copied()
        .filter(|index| *index != source_index)
        .collect::<Vec<_>>();
    let block = subtree_indexes(children, source_index);
    let dest = destination(placement, position, siblings.len(), |target| {
        if target != source && block.iter().any(|index| nodes[*index].id == target) {
            return Err(WorkspaceMoveError(format!(
                "workspace {target} moves together with workspace {source}"
            )));
        }
        remaining
            .iter()
            .position(|index| nodes[*index].id == target)
            .ok_or_else(|| {
                WorkspaceMoveError(format!(
                    "workspace {target} is not a sibling of child workspace {source}"
                ))
            })
    })?;
    let Some(dest) = dest else {
        return Ok(None);
    };
    if block.len() == 1 {
        let insert_index = match remaining.get(dest) {
            Some(next) => *next,
            None => remaining.last().map_or(source_index, |last| *last + 1),
        };
        return Ok(Some(Method::WorkspaceMove(WorkspaceMoveParams {
            workspace_id: source.to_owned(),
            insert_index,
        })));
    }
    let before_workspace_id = remaining.get(dest).map(|index| nodes[*index].id.to_owned());
    Ok(Some(Method::WorkspaceMoveBlock(WorkspaceMoveBlockParams {
        workspace_ids: block
            .iter()
            .map(|index| nodes[*index].id.to_owned())
            .collect(),
        before_workspace_id,
    })))
}

fn plan_root_move(
    nodes: &[WorkspaceNode<'_>],
    source_index: usize,
    grouped: &HashSet<&str>,
    children: &HashMap<usize, Vec<usize>>,
    placement: &WorkspaceMovePlacement,
) -> Result<Option<Method>, WorkspaceMoveError> {
    let source = nodes[source_index].id;
    let units = root_units(nodes, grouped, children);
    let Some(position) = units
        .iter()
        .position(|unit| unit.members.contains(&source_index))
    else {
        return Ok(None);
    };
    let remaining = units
        .iter()
        .enumerate()
        .filter(|(index, _)| *index != position)
        .map(|(_, unit)| unit)
        .collect::<Vec<_>>();
    let dest = destination(placement, position, units.len(), |target| {
        if units[position]
            .members
            .iter()
            .any(|member| nodes[*member].id == target)
        {
            return Err(WorkspaceMoveError(format!(
                "workspace {target} moves together with workspace {source}"
            )));
        }
        remaining
            .iter()
            .position(|unit| unit.anchor_or_root_matches(nodes, target))
            .ok_or_else(|| {
                WorkspaceMoveError(format!(
                    "workspace {target} is not a top-level workspace; move relative to its parent"
                ))
            })
    })?;
    let Some(dest) = dest else {
        return Ok(None);
    };
    let before = remaining.get(dest).map(|unit| unit.anchor);
    let members = &units[position].members;
    if members.len() == 1 {
        return Ok(Some(Method::WorkspaceMove(WorkspaceMoveParams {
            workspace_id: source.to_owned(),
            insert_index: before.unwrap_or(nodes.len()),
        })));
    }
    Ok(Some(Method::WorkspaceMoveBlock(WorkspaceMoveBlockParams {
        workspace_ids: members
            .iter()
            .map(|member| nodes[*member].id.to_owned())
            .collect(),
        before_workspace_id: before.map(|index| nodes[index].id.to_owned()),
    })))
}

impl RootUnit {
    /// A move target must be a root of the entry: the anchor or a non-linked group member.
    fn anchor_or_root_matches(&self, nodes: &[WorkspaceNode<'_>], target: &str) -> bool {
        nodes[self.anchor].id == target
            || self.members.iter().any(|member| {
                let node = &nodes[*member];
                node.id == target && node.worktree_key.is_some() && !node.is_linked_worktree
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn root(id: &str) -> WorkspaceNode<'_> {
        WorkspaceNode {
            id,
            worktree_key: None,
            is_linked_worktree: false,
            parent_id: None,
        }
    }

    fn child<'a>(id: &'a str, parent: &'a str) -> WorkspaceNode<'a> {
        WorkspaceNode {
            parent_id: Some(parent),
            ..root(id)
        }
    }

    fn wt<'a>(id: &'a str, key: &'a str, linked: bool) -> WorkspaceNode<'a> {
        WorkspaceNode {
            worktree_key: Some(key),
            is_linked_worktree: linked,
            ..root(id)
        }
    }

    /// Applies a plan to an order the way move_workspace and move_workspace_block do.
    fn apply(order: &[&str], method: Option<Method>) -> Vec<String> {
        let mut order = order.iter().map(|id| (*id).to_owned()).collect::<Vec<_>>();
        match method {
            None => {}
            Some(Method::WorkspaceMove(params)) => {
                let source = order
                    .iter()
                    .position(|id| *id == params.workspace_id)
                    .unwrap();
                let target = if source < params.insert_index {
                    params.insert_index - 1
                } else {
                    params.insert_index
                };
                let moved = order.remove(source);
                order.insert(target, moved);
            }
            Some(Method::WorkspaceMoveBlock(params)) => {
                order.retain(|id| !params.workspace_ids.contains(id));
                let at = params
                    .before_workspace_id
                    .as_ref()
                    .and_then(|before| order.iter().position(|id| id == before))
                    .unwrap_or(order.len());
                order.splice(at..at, params.workspace_ids);
            }
            Some(other) => panic!("unexpected method {other:?}"),
        }
        order
    }

    fn moved(
        nodes: &[WorkspaceNode<'_>],
        source: &str,
        placement: WorkspaceMovePlacement,
    ) -> Vec<String> {
        let order = nodes.iter().map(|node| node.id).collect::<Vec<_>>();
        apply(
            &order,
            plan_workspace_move(nodes, source, &placement).unwrap(),
        )
    }

    #[test]
    fn explicit_children_keep_workspace_order_and_ignore_invalid_links() {
        let nodes = [
            child("c2", "p"),
            root("p"),
            child("c1", "p"),
            child("missing", "gone"),
            child("self", "self"),
            child("grand", "c1"),
        ];
        let children = explicit_children(&nodes);
        assert_eq!(children.len(), 2);
        assert_eq!(children[&1], vec![0, 2]);
        assert_eq!(children[&2], vec![5]);
        assert_eq!(invalid_parent_links(&nodes), vec![3, 4]);
    }

    #[test]
    fn effective_parent_allows_arbitrary_depth() {
        let nodes = [root("a"), child("b", "a"), child("c", "b"), child("d", "c")];
        let grouped = HashSet::new();
        assert_eq!(effective_parent_index(&nodes, &grouped, 1), Some(0));
        assert_eq!(effective_parent_index(&nodes, &grouped, 2), Some(1));
        assert_eq!(effective_parent_index(&nodes, &grouped, 3), Some(2));
        assert_eq!(explicit_children(&nodes)[&0], vec![1]);
        assert_eq!(explicit_children(&nodes)[&1], vec![2]);
        assert_eq!(explicit_children(&nodes)[&2], vec![3]);
        assert!(invalid_parent_links(&nodes).is_empty());
    }

    #[test]
    fn worktree_group_members_do_not_become_explicit_children() {
        let nodes = [
            root("p"),
            WorkspaceNode {
                parent_id: Some("p"),
                ..wt("group-root", "repo", false)
            },
            WorkspaceNode {
                parent_id: Some("p"),
                ..wt("linked", "repo", true)
            },
            WorkspaceNode {
                parent_id: Some("p"),
                ..wt("alone", "other", false)
            },
        ];
        assert_eq!(explicit_children(&nodes)[&0], vec![3]);
        assert_eq!(invalid_parent_links(&nodes), vec![1, 2]);
    }

    #[test]
    fn parent_link_errors_name_each_refused_shape() {
        let nodes = [
            root("a"),
            child("b", "a"),
            wt("group-root", "repo", false),
            wt("linked", "repo", true),
            root("free"),
        ];
        let code = |child: Option<usize>, parent: usize| {
            parent_link_error(&nodes, child, parent).map(|(code, _)| code)
        };
        assert_eq!(code(Some(4), 4), Some("workspace_parent_self"));
        assert_eq!(code(Some(4), 3), Some("workspace_parent_worktree_child"));
        assert_eq!(code(Some(3), 4), Some("workspace_parent_worktree_child"));
        assert_eq!(code(Some(2), 4), Some("workspace_parent_worktree_group"));
        assert_eq!(code(Some(4), 0), None);
        assert_eq!(code(Some(4), 2), None);
        assert_eq!(
            code(Some(4), 1),
            None,
            "a parent with its own parent is allowed"
        );
        assert_eq!(code(Some(0), 1), Some("workspace_parent_cycle"));
        assert_eq!(code(None, 0), None);
        assert_eq!(code(None, 1), None);
    }

    #[test]
    fn parent_link_errors_refuse_cycles_at_any_depth() {
        let nodes = [root("a"), child("b", "a"), child("c", "b"), child("d", "c")];
        let code = |child: Option<usize>, parent: usize| {
            parent_link_error(&nodes, child, parent).map(|(code, _)| code)
        };
        // Assigning a to its own descendant closes a cycle.
        assert_eq!(code(Some(0), 3), Some("workspace_parent_cycle"));
        assert_eq!(code(Some(1), 3), Some("workspace_parent_cycle"));
        // Deep nesting without a cycle is allowed.
        assert_eq!(code(Some(3), 2), None);
        assert_eq!(code(Some(3), 1), None);
    }

    #[test]
    fn restore_detaches_cycles_deterministically_in_workspace_order() {
        // A <-> B with order A, B: A->B accepted first, B->A closes a cycle.
        let nodes = [child("a", "b"), child("b", "a")];
        assert_eq!(invalid_parent_links_for_restore(&nodes), vec![1]);
        // A -> B -> C -> A with order A, B, C: C->A is dropped.
        let nodes = [child("a", "b"), child("b", "c"), child("c", "a")];
        assert_eq!(invalid_parent_links_for_restore(&nodes), vec![2]);
    }

    #[test]
    fn root_without_children_moves_alone_among_roots() {
        let nodes = [root("a"), root("b"), root("c")];
        assert_eq!(
            moved(&nodes, "c", WorkspaceMovePlacement::Up),
            ["a", "c", "b"]
        );
        assert_eq!(
            moved(&nodes, "a", WorkspaceMovePlacement::Down),
            ["b", "a", "c"]
        );
        assert_eq!(
            moved(&nodes, "a", WorkspaceMovePlacement::After("c".into())),
            ["b", "c", "a"]
        );
        assert_eq!(
            moved(&nodes, "c", WorkspaceMovePlacement::Before("a".into())),
            ["c", "a", "b"]
        );
        assert_eq!(
            moved(&nodes, "a", WorkspaceMovePlacement::Index(2)),
            ["b", "c", "a"]
        );
        assert!(
            plan_workspace_move(&nodes, "a", &WorkspaceMovePlacement::Up)
                .unwrap()
                .is_none()
        );
        assert!(
            plan_workspace_move(&nodes, "c", &WorkspaceMovePlacement::Down)
                .unwrap()
                .is_none()
        );
        assert!(
            plan_workspace_move(&nodes, "a", &WorkspaceMovePlacement::Index(3)).is_err(),
            "index past the last position is refused"
        );
    }

    #[test]
    fn root_sharing_a_key_with_a_child_of_another_parent_moves_alone() {
        let nodes = [
            wt("r", "key", false),
            root("p"),
            WorkspaceNode {
                parent_id: Some("p"),
                ..wt("c", "key", false)
            },
        ];
        let order = moved(&nodes, "r", WorkspaceMovePlacement::Index(1));
        assert_eq!(order, ["p", "c", "r"]);
    }

    #[test]
    fn parent_moves_with_explicit_children_as_one_block() {
        let nodes = [
            root("a"),
            root("p"),
            child("c1", "p"),
            root("z"),
            child("c2", "p"),
        ];
        let method = plan_workspace_move(&nodes, "p", &WorkspaceMovePlacement::Down)
            .unwrap()
            .unwrap();
        let Method::WorkspaceMoveBlock(params) = &method else {
            panic!("expected a block move, got {method:?}");
        };
        assert_eq!(params.workspace_ids, ["p", "c1", "c2"]);
        assert_eq!(params.before_workspace_id, None);
        assert_eq!(
            moved(&nodes, "p", WorkspaceMovePlacement::Up),
            ["p", "c1", "c2", "a", "z"]
        );
    }

    #[test]
    fn worktree_root_moves_with_linked_and_explicit_children() {
        let nodes = [
            root("a"),
            wt("repo", "key", false),
            child("explicit", "repo"),
            wt("linked", "key", true),
        ];
        assert_eq!(
            moved(&nodes, "repo", WorkspaceMovePlacement::Before("a".into())),
            ["repo", "explicit", "linked", "a"]
        );
    }

    #[test]
    fn root_move_targets_must_be_top_level() {
        let nodes = [root("a"), root("p"), child("c", "p")];
        assert!(
            plan_workspace_move(&nodes, "a", &WorkspaceMovePlacement::Before("c".into())).is_err()
        );
        assert!(
            plan_workspace_move(&nodes, "p", &WorkspaceMovePlacement::Before("c".into())).is_err()
        );
        assert!(
            plan_workspace_move(&nodes, "a", &WorkspaceMovePlacement::Before("gone".into()))
                .is_err()
        );
    }

    #[test]
    fn child_moves_only_among_siblings() {
        let nodes = [
            root("p"),
            child("c1", "p"),
            root("q"),
            child("c2", "p"),
            child("c3", "p"),
            child("other", "q"),
        ];
        assert_eq!(
            moved(&nodes, "c2", WorkspaceMovePlacement::Up),
            ["p", "c2", "c1", "q", "c3", "other"]
        );
        assert_eq!(
            moved(&nodes, "c2", WorkspaceMovePlacement::Down),
            ["p", "c1", "q", "c3", "c2", "other"]
        );
        assert_eq!(
            moved(&nodes, "c3", WorkspaceMovePlacement::Before("c1".into())),
            ["p", "c3", "c1", "q", "c2", "other"]
        );
        assert_eq!(
            moved(&nodes, "c1", WorkspaceMovePlacement::Index(2)),
            ["p", "q", "c2", "c3", "c1", "other"]
        );
        assert!(
            plan_workspace_move(&nodes, "c1", &WorkspaceMovePlacement::Up)
                .unwrap()
                .is_none()
        );
        assert!(plan_workspace_move(
            &nodes,
            "c1",
            &WorkspaceMovePlacement::Before("other".into())
        )
        .is_err());
    }

    #[test]
    fn linked_worktree_child_moves_among_linked_siblings() {
        let nodes = [
            wt("repo", "key", false),
            wt("one", "key", true),
            wt("two", "key", true),
        ];
        assert_eq!(
            moved(&nodes, "two", WorkspaceMovePlacement::Up),
            ["repo", "two", "one"]
        );
    }

    #[test]
    fn root_with_deep_subtree_moves_as_one_block() {
        let nodes = [root("a"), child("b", "a"), child("c", "b"), root("x")];
        assert_eq!(
            moved(&nodes, "a", WorkspaceMovePlacement::After("x".into())),
            ["x", "a", "b", "c"]
        );
        assert_eq!(
            moved(&nodes, "x", WorkspaceMovePlacement::Before("a".into())),
            ["x", "a", "b", "c"]
        );
        let method = plan_workspace_move(&nodes, "a", &WorkspaceMovePlacement::After("x".into()))
            .unwrap()
            .unwrap();
        let Method::WorkspaceMoveBlock(params) = &method else {
            panic!("expected a block move, got {method:?}");
        };
        assert_eq!(params.workspace_ids, ["a", "b", "c"]);
        assert_eq!(params.before_workspace_id, None);
    }

    #[test]
    fn nested_child_moves_with_its_subtree_as_one_block() {
        let nodes = [root("p"), child("b", "p"), child("c", "b"), child("e", "p")];
        assert_eq!(
            moved(&nodes, "b", WorkspaceMovePlacement::After("e".into())),
            ["p", "e", "b", "c"]
        );
        let method = plan_workspace_move(&nodes, "b", &WorkspaceMovePlacement::Down)
            .unwrap()
            .unwrap();
        let Method::WorkspaceMoveBlock(params) = &method else {
            panic!("expected a block move, got {method:?}");
        };
        assert_eq!(params.workspace_ids, ["b", "c"]);
        assert_eq!(params.before_workspace_id, None);
    }

    #[test]
    fn nested_child_move_rejects_targets_inside_the_block_and_other_levels() {
        let nodes = [
            root("p"),
            child("b", "p"),
            child("c", "b"),
            child("e", "p"),
            root("q"),
            child("other", "q"),
        ];
        assert!(
            plan_workspace_move(&nodes, "b", &WorkspaceMovePlacement::After("c".into())).is_err()
        );
        assert!(
            plan_workspace_move(&nodes, "b", &WorkspaceMovePlacement::Before("b".into())).is_err()
        );
        assert!(
            plan_workspace_move(&nodes, "b", &WorkspaceMovePlacement::Before("other".into()))
                .is_err()
        );
        assert!(
            plan_workspace_move(&nodes, "e", &WorkspaceMovePlacement::After("other".into()))
                .is_err()
        );
    }
}
