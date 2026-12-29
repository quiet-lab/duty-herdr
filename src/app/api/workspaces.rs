use std::path::PathBuf;

use crate::api::schema::{
    EventData, EventEnvelope, EventKind, ResponseResult, WorkspaceCloseParams,
    WorkspaceCreateChildParams, WorkspaceCreateParams, WorkspaceMoveBlockParams,
    WorkspaceMoveParams, WorkspaceRenameParams, WorkspaceReportMetadataParams,
    WorkspaceSetParentParams, WorkspaceTarget,
};
use crate::app::App;

use super::super::api_helpers::{normalize_metadata_source, normalize_metadata_ttl};
use super::responses::{encode_error, encode_success};

impl App {
    pub(super) fn handle_workspace_list(&mut self, id: String) -> String {
        encode_success(
            id,
            ResponseResult::WorkspaceList {
                workspaces: self.workspace_list_info(),
            },
        )
    }

    pub(super) fn handle_workspace_get(&mut self, id: String, target: WorkspaceTarget) -> String {
        let Some(index) = self.parse_workspace_id(&target.workspace_id) else {
            return workspace_not_found(id, &target.workspace_id);
        };
        let Some(_) = self.state.workspaces.get(index) else {
            return workspace_not_found(id, &target.workspace_id);
        };

        encode_success(
            id,
            ResponseResult::WorkspaceInfo {
                workspace: self.workspace_info(index),
            },
        )
    }

    pub(super) fn handle_workspace_create(
        &mut self,
        id: String,
        params: WorkspaceCreateParams,
    ) -> String {
        self.create_workspace_with_parent(id, params, None)
    }

    pub(super) fn handle_workspace_create_child(
        &mut self,
        id: String,
        params: WorkspaceCreateChildParams,
    ) -> String {
        let Some(parent_index) = self.parse_workspace_id(&params.parent_workspace_id) else {
            return workspace_not_found(id, &params.parent_workspace_id);
        };
        if let Some((code, message)) = self.workspace_parent_error(None, parent_index) {
            return encode_error(id, code, message);
        }
        let parent_id = self.public_workspace_id(parent_index);
        self.create_workspace_with_parent(id, params.create, Some(parent_id))
    }

    pub(super) fn handle_workspace_set_parent(
        &mut self,
        id: String,
        params: WorkspaceSetParentParams,
    ) -> String {
        let Some(index) = self.parse_workspace_id(&params.workspace_id) else {
            return workspace_not_found(id, &params.workspace_id);
        };
        let parent_id = match params.parent_workspace_id.as_deref() {
            Some(requested) => {
                let Some(parent_index) = self.parse_workspace_id(requested) else {
                    return workspace_not_found(id, requested);
                };
                if let Some((code, message)) =
                    self.workspace_parent_error(Some(index), parent_index)
                {
                    return encode_error(id, code, message);
                }
                Some(self.public_workspace_id(parent_index))
            }
            None => None,
        };
        if self.state.workspaces[index].parent_workspace_id != parent_id {
            let parent_index = parent_id
                .as_deref()
                .and_then(|parent| self.parse_workspace_id(parent));
            self.state.workspaces[index].parent_workspace_id = parent_id;
            // A new parent gives a pair of its directory; a detach shows `main`.
            self.state.reparent_workspace_tokens(index, parent_index);
            self.state.mark_session_dirty();
            self.emit_workspace_updated(index);
        }
        encode_success(
            id,
            ResponseResult::WorkspaceInfo {
                workspace: self.workspace_info(index),
            },
        )
    }

    fn workspace_parent_error(
        &self,
        child: Option<usize>,
        parent: usize,
    ) -> Option<(&'static str, &'static str)> {
        let nodes = self
            .state
            .workspaces
            .iter()
            .map(crate::workspace::Workspace::tree_node)
            .collect::<Vec<_>>();
        crate::workspace_tree::parent_link_error(&nodes, child, parent)
    }

    fn create_workspace_with_parent(
        &mut self,
        id: String,
        params: WorkspaceCreateParams,
        parent_workspace_id: Option<String>,
    ) -> String {
        let source_workspace_index = if params.cwd.is_some() {
            None
        } else {
            match params.source_workspace_id.as_deref() {
                Some(workspace_id) => match self
                    .parse_workspace_id(workspace_id)
                    .filter(|index| self.state.workspaces.get(*index).is_some())
                {
                    Some(index) => Some(index),
                    None => return workspace_not_found(id, workspace_id),
                },
                None => self.workspace_creation_source(),
            }
        };
        let cwd = params.cwd.map(PathBuf::from).unwrap_or_else(|| {
            source_workspace_index.map_or_else(
                || self.resolve_new_terminal_cwd(None),
                |index| self.resolved_new_workspace_cwd_from(index),
            )
        });
        let extra_env = match super::env::normalize_launch_env(params.env) {
            Ok(env) => env,
            Err((code, message)) => return encode_error(id, &code, message),
        };
        match self.create_workspace_with_launch_env(cwd, params.focus, extra_env) {
            Ok(index) => {
                let parent_index = parent_workspace_id
                    .as_deref()
                    .and_then(|parent| self.parse_workspace_id(parent));
                if let Some(workspace) = self.state.workspaces.get_mut(index) {
                    workspace.parent_workspace_id = parent_workspace_id;
                    if let Some(label) = params.label {
                        workspace.set_custom_name(label);
                        crate::logging::workspace_renamed(&workspace.id);
                    }
                }
                if let Some(parent_index) = parent_index {
                    self.state
                        .assign_child_workspace_tokens(index, parent_index);
                }
                self.emit_workspace_open_events(index);
                encode_success(
                    id,
                    self.workspace_created_result(index)
                        .expect("new workspace should produce a complete create response"),
                )
            }
            Err(err) => encode_error(id, "workspace_create_failed", err.to_string()),
        }
    }

    pub(super) fn handle_workspace_focus(&mut self, id: String, target: WorkspaceTarget) -> String {
        let Some(index) = self.parse_workspace_id(&target.workspace_id) else {
            return workspace_not_found(id, &target.workspace_id);
        };
        if self.state.workspaces.get(index).is_none() {
            return workspace_not_found(id, &target.workspace_id);
        }
        self.state.switch_workspace(index);

        encode_success(
            id,
            ResponseResult::WorkspaceInfo {
                workspace: self.workspace_info(index),
            },
        )
    }

    pub(super) fn handle_workspace_rename(
        &mut self,
        id: String,
        params: WorkspaceRenameParams,
    ) -> String {
        let Some(index) = self.parse_workspace_id(&params.workspace_id) else {
            return workspace_not_found(id, &params.workspace_id);
        };
        let Some(ws) = self.state.workspaces.get_mut(index) else {
            return workspace_not_found(id, &params.workspace_id);
        };
        ws.set_custom_name(params.label.clone());
        crate::logging::workspace_renamed(&ws.id);
        self.schedule_session_save();
        self.emit_event(EventEnvelope {
            event: EventKind::WorkspaceRenamed,
            data: EventData::WorkspaceRenamed {
                workspace_id: self.public_workspace_id(index),
                label: params.label,
            },
        });

        encode_success(
            id,
            ResponseResult::WorkspaceInfo {
                workspace: self.workspace_info(index),
            },
        )
    }

    pub(super) fn handle_workspace_move(
        &mut self,
        id: String,
        params: WorkspaceMoveParams,
    ) -> String {
        let Some(index) = self.parse_workspace_id(&params.workspace_id) else {
            return workspace_not_found(id, &params.workspace_id);
        };
        if self.state.workspaces.get(index).is_none() {
            return workspace_not_found(id, &params.workspace_id);
        }
        if params.insert_index > self.state.workspaces.len() {
            return encode_error(
                id,
                "workspace_move_failed",
                format!("insert_index {} is out of bounds", params.insert_index),
            );
        }

        let workspace_id = self.public_workspace_id(index);
        let insert_index = params.insert_index;
        let moved = self.state.move_workspace(index, insert_index);
        let workspaces = self.workspace_list_info();
        if moved {
            self.emit_event(EventEnvelope {
                event: EventKind::WorkspaceMoved,
                data: EventData::WorkspaceMoved {
                    workspace_id,
                    insert_index,
                    workspaces: workspaces.clone(),
                },
            });
        }

        encode_success(id, ResponseResult::WorkspaceList { workspaces })
    }

    pub(super) fn handle_workspace_move_block(
        &mut self,
        id: String,
        params: WorkspaceMoveBlockParams,
    ) -> String {
        if params.workspace_ids.is_empty() {
            return encode_error(
                id,
                "workspace_move_block_failed",
                "workspace_ids must not be empty",
            );
        }

        let mut workspace_ids = Vec::with_capacity(params.workspace_ids.len());
        let mut seen_ids = std::collections::HashSet::new();
        for requested_id in &params.workspace_ids {
            let Some(index) = self.parse_workspace_id(requested_id) else {
                return workspace_not_found(id, requested_id);
            };
            let Some(workspace) = self.state.workspaces.get(index) else {
                return workspace_not_found(id, requested_id);
            };
            if !seen_ids.insert(workspace.id.clone()) {
                return encode_error(
                    id,
                    "workspace_move_block_failed",
                    format!("workspace {requested_id} appears more than once"),
                );
            }
            workspace_ids.push(workspace.id.clone());
        }

        let before_workspace_id = match params.before_workspace_id {
            Some(requested_id) => {
                let Some(index) = self.parse_workspace_id(&requested_id) else {
                    return workspace_not_found(id, &requested_id);
                };
                let Some(workspace) = self.state.workspaces.get(index) else {
                    return workspace_not_found(id, &requested_id);
                };
                if seen_ids.contains(&workspace.id) {
                    return encode_error(
                        id,
                        "workspace_move_block_failed",
                        "before_workspace_id must not be part of workspace_ids",
                    );
                }
                Some(workspace.id.clone())
            }
            None => None,
        };

        let moved = self
            .state
            .move_workspace_block(&workspace_ids, before_workspace_id.as_deref());
        let workspaces = self.workspace_list_info();
        if moved {
            self.emit_event(EventEnvelope {
                event: EventKind::WorkspaceReordered,
                data: EventData::WorkspaceReordered {
                    workspace_ids,
                    before_workspace_id,
                    workspaces: workspaces.clone(),
                },
            });
        }

        encode_success(id, ResponseResult::WorkspaceList { workspaces })
    }

    pub(super) fn handle_workspace_report_metadata(
        &mut self,
        id: String,
        params: WorkspaceReportMetadataParams,
    ) -> String {
        let Some(index) = self.parse_workspace_id(&params.workspace_id) else {
            return workspace_not_found(id, &params.workspace_id);
        };
        let source = match normalize_metadata_source(params.source) {
            Ok(source) => source,
            Err(message) => return encode_error(id, "invalid_metadata_source", message),
        };
        let ttl = match normalize_metadata_ttl(params.ttl_ms) {
            Ok(ttl) => ttl,
            Err(message) => return encode_error(id, "invalid_metadata_ttl", message),
        };
        let tokens = match super::super::api_helpers::normalize_metadata_tokens(params.tokens) {
            Ok(tokens) => tokens,
            Err(message) => return encode_error(id, "invalid_metadata_token", message),
        };
        let Some(workspace) = self.state.workspaces.get_mut(index) else {
            return workspace_not_found(id, &params.workspace_id);
        };
        if !crate::metadata_tokens::sequence_is_fresh(
            &workspace.metadata_token_sequences,
            &source,
            params.seq,
        ) {
            return encode_success(id, ResponseResult::Ok {});
        }
        if workspace.metadata_tokens.key_count_after_patch(&tokens)
            > super::super::api_helpers::MAX_METADATA_TOKEN_KEYS_PER_RESOURCE
        {
            return encode_error(
                id,
                "metadata_token_limit",
                format!(
                    "workspace metadata may contain at most {} tokens",
                    super::super::api_helpers::MAX_METADATA_TOKEN_KEYS_PER_RESOURCE
                ),
            );
        }
        match crate::metadata_tokens::accept_sequence(
            &mut workspace.metadata_token_sequences,
            &source,
            params.seq,
        ) {
            Ok(true) => {}
            Ok(false) => return encode_success(id, ResponseResult::Ok {}),
            Err(()) => {
                return encode_error(
                    id,
                    "metadata_sequence_source_limit",
                    format!(
                        "workspace metadata may track at most {} sequenced sources",
                        crate::metadata_tokens::MAX_SEQUENCE_SOURCES
                    ),
                );
            }
        }
        let changed = workspace
            .metadata_tokens
            .patch(tokens, ttl, std::time::Instant::now());
        if changed {
            self.sync_agent_metadata_deadline();
            self.state.mark_session_dirty();
            self.emit_workspace_token_updated(index);
        }
        encode_success(id, ResponseResult::Ok {})
    }

    pub(super) fn handle_workspace_close(
        &mut self,
        id: String,
        params: WorkspaceCloseParams,
    ) -> String {
        let Some(index) = self.parse_workspace_id(&params.workspace_id) else {
            return workspace_not_found(id, &params.workspace_id);
        };
        if self.state.workspaces.get(index).is_none() {
            return workspace_not_found(id, &params.workspace_id);
        }
        let close_indices = if params.close_group {
            self.state.workspace_group_close_indices(index)
        } else {
            self.state.workspace_close_indices(index)
        };
        if let Err(response) = self.require_restored_group_close_ready(&id, &close_indices) {
            return response;
        }
        if close_indices.len() >= 2 && !params.close_group {
            return encode_error(
                id,
                "workspace_group_close_required",
                "workspace has linked worktree workspaces; use --group (close_group=true in the API) to close the group",
            );
        }
        let closed_workspaces = close_indices
            .iter()
            .map(|index| {
                (
                    self.public_workspace_id(*index),
                    self.workspace_info(*index),
                )
            })
            .collect::<Vec<_>>();
        self.state.selected = index;
        self.state.close_workspaces(close_indices);
        self.shutdown_detached_terminal_runtimes();
        for (workspace_id, workspace) in closed_workspaces {
            self.emit_event(EventEnvelope {
                event: EventKind::WorkspaceClosed,
                data: EventData::WorkspaceClosed {
                    workspace_id,
                    workspace: Some(workspace),
                },
            });
        }

        encode_success(id, ResponseResult::Ok {})
    }

    fn workspace_list_info(&self) -> Vec<crate::api::schema::WorkspaceInfo> {
        self.state
            .workspaces
            .iter()
            .enumerate()
            .map(|(idx, _)| self.workspace_info(idx))
            .collect()
    }
}

fn workspace_not_found(id: String, workspace_id: &str) -> String {
    encode_error(
        id,
        "workspace_not_found",
        format!("workspace {workspace_id} not found"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        api::schema::{ErrorResponse, SuccessResponse},
        config::Config,
        workspace::Workspace,
    };

    // `new_cwd = follow` must anchor on the focused pane for every creation
    // surface. Splits and tabs already do; a new workspace must follow the
    // focused pane too, not the source workspace's first-tab root pane.
    #[tokio::test]
    async fn workspace_create_follows_focused_pane_cwd_not_first_tab_root() {
        use super::super::test_support::{exiting_test_command, shutdown_test_runtimes};
        use crate::config::ShellModeConfig;

        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.default_shell = exiting_test_command().into();
        app.state.shell_mode = ShellModeConfig::NonLogin;
        app.state.workspaces = vec![Workspace::test_new("spaces")];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.ensure_test_terminals();

        // Second tab becomes the focused pane, away from tab 1's root pane.
        let response = app.handle_tab_create(
            "tab".into(),
            crate::api::schema::TabCreateParams {
                workspace_id: None,
                cwd: None,
                focus: true,
                label: None,
                env: Default::default(),
            },
        );
        let _: SuccessResponse = serde_json::from_str(&response).unwrap();
        // Drop runtimes so cwd resolution deterministically uses cached state.
        shutdown_test_runtimes(&mut app);

        let focused_cwd = std::env::temp_dir().join(format!(
            "herdr-ws-follow-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&focused_cwd).unwrap();
        let ws = &app.state.workspaces[0];
        let root_cwd = ws.identity_cwd.clone();
        let focused_pane = ws.focused_pane_id().unwrap();
        assert_ne!(focused_pane, ws.tabs[0].root_pane);
        let terminal_id = ws.terminal_id(focused_pane).cloned().unwrap();
        app.state.terminals.get_mut(&terminal_id).unwrap().cwd = focused_cwd.clone();

        let response = app.handle_workspace_create(
            "req".into(),
            WorkspaceCreateParams {
                source_workspace_id: None,
                cwd: None,
                focus: false,
                label: None,
                env: Default::default(),
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert!(matches!(
            success.result,
            ResponseResult::WorkspaceCreated { .. }
        ));
        let created_cwd = &app.state.workspaces[1].identity_cwd;
        assert_eq!(
            crate::worktree::canonical_or_original(created_cwd),
            crate::worktree::canonical_or_original(&focused_cwd)
        );
        assert_ne!(
            crate::worktree::canonical_or_original(created_cwd),
            crate::worktree::canonical_or_original(&root_cwd)
        );
        shutdown_test_runtimes(&mut app);
        let _ = std::fs::remove_dir_all(&focused_cwd);
    }

    #[tokio::test]
    async fn workspace_create_uses_explicit_source_workspace() {
        use super::super::test_support::{exiting_test_command, shutdown_test_runtimes};
        use crate::config::ShellModeConfig;

        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.default_shell = exiting_test_command().into();
        app.state.shell_mode = ShellModeConfig::NonLogin;
        app.state.workspaces = vec![Workspace::test_new("first"), Workspace::test_new("source")];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.ensure_test_terminals();
        shutdown_test_runtimes(&mut app);

        let source_cwd =
            std::env::temp_dir().join(format!("herdr-ws-explicit-source-{}", std::process::id()));
        std::fs::create_dir_all(&source_cwd).unwrap();
        let pane_id = app.state.workspaces[1].focused_pane_id().unwrap();
        let terminal_id = app.state.workspaces[1]
            .terminal_id(pane_id)
            .cloned()
            .unwrap();
        app.state.terminals.get_mut(&terminal_id).unwrap().cwd = source_cwd.clone();
        let source_workspace_id = app.public_workspace_id(1);

        let response = app.handle_workspace_create(
            "req".into(),
            WorkspaceCreateParams {
                source_workspace_id: Some(source_workspace_id),
                cwd: None,
                focus: false,
                label: None,
                env: Default::default(),
            },
        );
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert!(matches!(
            success.result,
            ResponseResult::WorkspaceCreated { .. }
        ));
        assert_eq!(
            crate::worktree::canonical_or_original(&app.state.workspaces[2].identity_cwd),
            crate::worktree::canonical_or_original(&source_cwd)
        );

        let invalid = app.handle_workspace_create(
            "invalid".into(),
            WorkspaceCreateParams {
                source_workspace_id: Some("w_999".into()),
                cwd: None,
                focus: false,
                label: None,
                env: Default::default(),
            },
        );
        let error: ErrorResponse = serde_json::from_str(&invalid).unwrap();
        assert_eq!(error.error.code, "workspace_not_found");

        let captured = app.handle_workspace_create(
            "captured".into(),
            WorkspaceCreateParams {
                source_workspace_id: Some("w_999".into()),
                cwd: Some(source_cwd.display().to_string()),
                focus: false,
                label: None,
                env: Default::default(),
            },
        );
        let success: SuccessResponse = serde_json::from_str(&captured).unwrap();
        assert!(matches!(
            success.result,
            ResponseResult::WorkspaceCreated { .. }
        ));
        assert_eq!(
            crate::worktree::canonical_or_original(&app.state.workspaces[3].identity_cwd),
            crate::worktree::canonical_or_original(&source_cwd)
        );
        shutdown_test_runtimes(&mut app);
        let _ = std::fs::remove_dir_all(&source_cwd);
    }

    fn app_with_linked_worktree() -> App {
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.workspaces = vec![Workspace::test_new("issue")];
        app.state.workspaces[0].worktree_space = Some(crate::workspace::WorktreeSpaceMembership {
            key: "repo-key".into(),
            label: "herdr".into(),
            repo_root: "/repo/herdr".into(),
            checkout_path: "/repo/herdr-issue".into(),
            is_linked_worktree: true,
        });
        app
    }

    fn app_with_worktree_group() -> App {
        let mut app = app_with_linked_worktree();
        let mut parent = Workspace::test_new("parent");
        parent.worktree_space = Some(crate::workspace::WorktreeSpaceMembership {
            key: "repo-key".into(),
            label: "herdr".into(),
            repo_root: "/repo/herdr".into(),
            checkout_path: "/repo/herdr".into(),
            is_linked_worktree: false,
        });
        app.state.workspaces.insert(0, parent);
        app.state.active = Some(1);
        app.state.selected = 1;
        app.state.mode = crate::app::Mode::Terminal;
        app
    }

    #[test]
    fn restored_group_close_waits_for_every_membership_before_mutating_state() {
        for method in ["workspace.close", "pane.close", "tab.close", "group"] {
            for pending_index in [0, 2] {
                for valid in [false, true] {
                    let mut app = app_with_worktree_group();
                    let parent = app.state.workspaces.remove(0);
                    let linked = app.state.workspaces.remove(0);
                    app.state = crate::app::AppState::test_with_adversarial_identity_state();
                    app.state.workspaces.insert(0, parent);
                    app.state.workspaces.push(linked);
                    app.state.confirm_close = false;
                    app.state.ensure_test_terminals();
                    app.state.assert_invariants_for_test();
                    let expected = app.state.workspaces[pending_index]
                        .worktree_space
                        .clone()
                        .unwrap();
                    let pending_id = app.state.workspaces[pending_index].id.clone();
                    app.pending_restored_worktree_spaces
                        .push((pending_id.clone(), expected.clone()));
                    let parent_pane = app.state.workspaces[0].tabs[0].root_pane;
                    let request = serde_json::json!({
                        "id": "req",
                        "method": if method == "group" { "workspace.close" } else { method },
                        "params": match method {
                            "pane.close" => serde_json::json!({"pane_id": app.public_pane_id(0, parent_pane).unwrap()}),
                            "tab.close" => serde_json::json!({"tab_id": app.public_tab_id(0, 0).unwrap()}),
                            _ => serde_json::json!({"workspace_id": app.public_workspace_id(0), "close_group": method == "group"}),
                        }
                    });
                    let before = app.workspace_list_info();
                    let response =
                        app.handle_api_request(serde_json::from_value(request.clone()).unwrap());
                    let response: ErrorResponse = serde_json::from_str(&response).unwrap();
                    assert_eq!(response.error.code, "worktree_operation_in_progress");
                    assert_eq!(app.workspace_list_info(), before);
                    assert!(app.state.terminal_runtime_shutdowns.is_empty());
                    assert!(app.event_hub.events_after(0).is_empty());
                    app.state.assert_invariants_for_test();

                    app.handle_internal_event(
                        crate::events::AppEvent::RestoredWorktreeSpaceChecked {
                            workspace_id: pending_id,
                            expected,
                            valid,
                        },
                    );
                    let response = app.handle_api_request(serde_json::from_value(request).unwrap());
                    if valid && method == "workspace.close" {
                        let response: ErrorResponse = serde_json::from_str(&response).unwrap();
                        assert_eq!(response.error.code, "workspace_group_close_required");
                    } else {
                        let _: SuccessResponse = serde_json::from_str(&response).unwrap();
                        assert_eq!(app.state.workspaces.len(), if valid { 1 } else { 2 });
                    }
                    app.state.assert_invariants_for_test();
                }
            }
        }
    }

    #[test]
    fn restored_linked_workspace_can_close_while_its_validation_is_pending() {
        let mut app = app_with_worktree_group();
        let linked = &app.state.workspaces[1];
        app.pending_restored_worktree_spaces
            .push((linked.id.clone(), linked.worktree_space.clone().unwrap()));
        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: app.public_workspace_id(1),
                close_group: true,
            },
        );
        let _: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(app.state.workspaces.len(), 1);
        assert_eq!(app.state.workspaces[0].display_name(), "parent");
    }

    #[test]
    fn api_workspace_close_parent_group_requires_explicit_group_intent() {
        for confirm_close in [true, false] {
            let mut app = app_with_worktree_group();
            app.state.confirm_close = confirm_close;
            let parent_id = app.public_workspace_id(0);
            let workspace_ids = app
                .state
                .workspaces
                .iter()
                .map(|workspace| workspace.id.clone())
                .collect::<Vec<_>>();

            let request: crate::api::schema::Request = serde_json::from_value(serde_json::json!({
                "id": "req",
                "method": "workspace.close",
                "params": { "workspace_id": parent_id }
            }))
            .unwrap();
            let response = app.handle_api_request(request);

            let response: serde_json::Value = serde_json::from_str(&response).unwrap();
            assert_eq!(response["error"]["code"], "workspace_group_close_required");
            assert!(app.event_hub.events_after(0).is_empty());
            assert_eq!(app.state.mode, crate::app::Mode::Terminal);
            assert_eq!(app.state.active, Some(1));
            assert_eq!(app.state.selected, 1);
            assert_eq!(
                app.state
                    .workspaces
                    .iter()
                    .map(|workspace| workspace.id.clone())
                    .collect::<Vec<_>>(),
                workspace_ids
            );
        }
    }

    #[test]
    fn duplicate_repo_parents_close_independently_unless_group_is_explicit() {
        for method in ["workspace.close", "pane.close", "tab.close", "group"] {
            for target_index in [1, 3] {
                let mut app = app_with_worktree_group();
                let parent = app.state.workspaces.remove(0);
                let linked = app.state.workspaces.remove(0);
                let mut duplicate = Workspace::test_new("duplicate");
                duplicate.worktree_space = parent.worktree_space.clone();
                app.state = crate::app::state::AppState::test_with_adversarial_identity_state();
                let focused_id = app.state.workspaces[0].id.clone();
                app.state.workspaces.extend([parent, linked, duplicate]);
                app.state.ensure_test_terminals();
                app.state.assert_invariants_for_test();
                let target_id = app.public_workspace_id(target_index);
                let target_pane = app.state.workspaces[target_index].tabs[0].root_pane;
                let target_terminal = app
                    .state
                    .terminal_id_for_pane(target_index, target_pane)
                    .unwrap();
                let closed_indices = if method == "group" {
                    vec![1, 2, 3]
                } else {
                    vec![target_index]
                };
                let closed_ids = closed_indices
                    .iter()
                    .map(|index| app.public_workspace_id(*index))
                    .collect::<Vec<_>>();
                let surviving_ids = app
                    .state
                    .workspaces
                    .iter()
                    .enumerate()
                    .filter(|(index, _)| !closed_indices.contains(index))
                    .map(|(_, workspace)| workspace.id.clone())
                    .collect::<Vec<_>>();
                let request = serde_json::json!({
                    "id": "req",
                    "method": if method == "group" { "workspace.close" } else { method },
                    "params": match method {
                        "pane.close" => serde_json::json!({"pane_id": app.public_pane_id(target_index, target_pane).unwrap()}),
                        "tab.close" => serde_json::json!({"tab_id": app.public_tab_id(target_index, 0).unwrap()}),
                        _ => serde_json::json!({"workspace_id": target_id, "close_group": method == "group"}),
                    }
                });

                let response = app.handle_api_request(serde_json::from_value(request).unwrap());
                let _: SuccessResponse = serde_json::from_str(&response).unwrap();

                assert_eq!(
                    app.state
                        .workspaces
                        .iter()
                        .map(|workspace| workspace.id.clone())
                        .collect::<Vec<_>>(),
                    surviving_ids
                );
                assert_eq!(
                    app.state.workspaces[app.state.active.unwrap()].id,
                    focused_id
                );
                assert!(!app.state.terminals.contains_key(&target_terminal));
                app.state.assert_invariants_for_test();
                let closed_events = app
                    .event_hub
                    .events_after(0)
                    .into_iter()
                    .filter_map(|(_, event)| match event.data {
                        EventData::WorkspaceClosed { workspace_id, .. } => Some(workspace_id),
                        _ => None,
                    })
                    .collect::<Vec<_>>();
                assert_eq!(closed_events, closed_ids);
            }
        }
    }

    #[test]
    fn api_workspace_close_noncontiguous_group_preserves_adversarial_identity_state() {
        let mut app = app_with_worktree_group();
        let parent = app.state.workspaces.remove(0);
        let linked = app.state.workspaces.remove(0);
        app.state = crate::app::state::AppState::test_with_adversarial_identity_state();
        let survivor_id = app.state.workspaces[0].id.clone();
        app.state.workspaces.insert(0, parent);
        app.state.workspaces.push(linked);
        app.state.active = Some(1);
        app.state.selected = 1;
        app.state.mode = crate::app::Mode::Terminal;
        app.state.ensure_test_terminals();
        let closed_pane_ids = [0, 2].map(|index| app.state.workspaces[index].tabs[0].root_pane);
        let closed_terminal_ids = [0, 2].map(|index| {
            app.state
                .terminal_id_for_pane(index, app.state.workspaces[index].tabs[0].root_pane)
                .expect("closed workspace pane has a terminal")
        });
        for pane_id in closed_pane_ids {
            app.state.plugin_panes.insert(
                pane_id,
                crate::app::state::PluginPaneRecord {
                    plugin_id: "example.pane".into(),
                    entrypoint: "board".into(),
                },
            );
        }
        app.state.assert_invariants_for_test();

        let parent_id = app.public_workspace_id(0);
        let closed = [0, 2]
            .into_iter()
            .map(|index| (app.public_workspace_id(index), app.workspace_info(index)))
            .collect::<Vec<_>>();

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: parent_id,
                close_group: true,
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(success.id, "req");
        assert_eq!(app.state.workspaces.len(), 1);
        assert_eq!(app.state.workspaces[0].id, survivor_id);
        for terminal_id in closed_terminal_ids {
            assert!(!app.state.terminals.contains_key(&terminal_id));
        }
        for pane_id in closed_pane_ids {
            assert!(!app.state.plugin_panes.contains_key(&pane_id));
        }
        assert!(app.state.terminal_runtime_shutdowns.is_empty());
        app.state.assert_invariants_for_test();
        let events = app.event_hub.events_after(0);
        assert_eq!(events.len(), closed.len());
        for ((_, event), (workspace_id, workspace)) in events.iter().zip(closed) {
            assert!(matches!(event.event, EventKind::WorkspaceClosed));
            assert!(matches!(
                &event.data,
                EventData::WorkspaceClosed {
                    workspace_id: closed_id,
                    workspace: Some(closed_workspace),
                } if closed_id == &workspace_id && closed_workspace == &workspace
            ));
        }
    }

    #[test]
    fn api_workspace_close_closes_linked_worktree_workspace_only() {
        let mut app = app_with_worktree_group();
        let linked_id = app.public_workspace_id(1);

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: linked_id,
                close_group: true,
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(success.id, "req");
        assert_eq!(app.state.workspaces.len(), 1);
        assert_eq!(app.state.workspaces[0].display_name(), "parent");
    }

    #[test]
    fn api_workspace_close_event_includes_final_worktree_snapshot() {
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = app_with_linked_worktree().state.workspaces;
        let workspace_id = app.state.workspaces[0].id.clone();

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: workspace_id.clone(),
                close_group: false,
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(success.id, "req");
        let events = event_hub.events_after(0);
        assert!(events.iter().any(|(_, event)| {
            matches!(
                &event.data,
                EventData::WorkspaceClosed {
                    workspace_id: closed_id,
                    workspace: Some(workspace),
                } if closed_id == &workspace_id
                    && workspace
                        .worktree
                        .as_ref()
                        .is_some_and(|worktree| worktree.is_linked_worktree)
            )
        }));
    }

    #[test]
    fn workspace_metadata_tokens_patch_clear_and_emit_snapshot() {
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = vec![Workspace::test_new("one")];
        let workspace_id = app.public_workspace_id(0);

        for (tokens, expected) in [
            (
                std::collections::HashMap::from([
                    ("summary".into(), Some("reviewing auth".into())),
                    ("jj_status".into(), Some("2 changes".into())),
                ]),
                std::collections::HashMap::from([
                    ("symbol".into(), "📁".into()),
                    ("summary".into(), "reviewing auth".into()),
                    ("jj_status".into(), "2 changes".into()),
                ]),
            ),
            (
                std::collections::HashMap::from([
                    ("summary".into(), Some("done".into())),
                    ("jj_status".into(), None),
                ]),
                std::collections::HashMap::from([
                    ("symbol".into(), "📁".into()),
                    ("summary".into(), "done".into()),
                ]),
            ),
        ] {
            let response = app.handle_api_request(crate::api::schema::Request {
                id: "req".into(),
                method: crate::api::schema::Method::WorkspaceReportMetadata(
                    WorkspaceReportMetadataParams {
                        workspace_id: workspace_id.clone(),
                        source: "user:test".into(),
                        tokens,
                        seq: None,
                        ttl_ms: None,
                    },
                ),
            });
            let success: SuccessResponse = serde_json::from_str(&response).unwrap();
            assert_eq!(success.result, ResponseResult::Ok {});
            assert_eq!(app.workspace_info(0).tokens, expected);
        }

        assert!(event_hub.events_after(0).iter().any(|(_, event)| matches!(
            &event.data,
            EventData::WorkspaceMetadataUpdated { workspace }
                if workspace.tokens.get("summary").map(String::as_str) == Some("done")
                    && !workspace.tokens.contains_key("jj_status")
        )));
    }

    #[test]
    fn workspace_token_ttl_expires_through_runtime_and_emits_update() {
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = vec![Workspace::test_new("one")];
        let workspace_id = app.public_workspace_id(0);
        let response = app.handle_workspace_report_metadata(
            "req".into(),
            WorkspaceReportMetadataParams {
                workspace_id,
                source: "user:test".into(),
                tokens: std::collections::HashMap::from([(
                    "summary".into(),
                    Some("temporary".into()),
                )]),
                seq: None,
                ttl_ms: Some(1),
            },
        );
        let _: SuccessResponse = serde_json::from_str(&response).unwrap();
        let deadline = app.agent_metadata_deadline.expect("token deadline");

        app.expire_metadata_at(deadline, deadline);

        let tokens = app.workspace_info(0).tokens;
        assert_eq!(tokens.get("symbol").map(String::as_str), Some("📁"));
        assert!(!tokens.contains_key("summary"));
        assert!(event_hub.events_after(0).iter().any(|(_, event)| matches!(
            &event.data,
            EventData::WorkspaceMetadataUpdated { workspace }
                if workspace.tokens.get("symbol").map(String::as_str) == Some("📁")
                    && !workspace.tokens.contains_key("summary")
        )));
    }

    fn parent_test_app(names: &[&str]) -> (App, crate::api::EventHub) {
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = names.iter().map(|name| Workspace::test_new(name)).collect();
        app.state.active = Some(0);
        app.state.selected = 0;
        (app, event_hub)
    }

    fn symbol_test_app(dirs: &[&str]) -> App {
        let config: Config = toml::from_str(
            r##"
[[ui.workspace_symbols.dirs]]
path = "/work/duty"
main = "🦁"
tasks = ["🦄", "🦌"]
"##,
        )
        .unwrap();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &config,
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            crate::api::EventHub::default(),
        );
        app.state.workspaces = dirs
            .iter()
            .map(|dir| {
                let mut ws = Workspace::test_new("ws");
                ws.cached_identity_cwd = PathBuf::from(dir);
                ws.cached_git_space = None;
                ws
            })
            .collect();
        app.state.active = Some(0);
        app.state.selected = 0;
        app
    }

    fn report_workspace_token(app: &mut App, workspace: usize, key: &str, value: &str) {
        let workspace_id = app.public_workspace_id(workspace);
        let response = app.handle_workspace_report_metadata(
            "req".into(),
            WorkspaceReportMetadataParams {
                workspace_id,
                source: "duty".into(),
                tokens: std::collections::HashMap::from([(key.into(), Some(value.into()))]),
                seq: None,
                ttl_ms: None,
            },
        );
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        assert_eq!(success.result, ResponseResult::Ok {});
    }

    #[test]
    fn workspace_info_shows_herdr_symbols_under_reported_tokens() {
        let mut app = symbol_test_app(&["/work/duty", "/tmp"]);
        let response = set_parent(&mut app, 1, Some(0));
        assert!(serde_json::from_str::<SuccessResponse>(&response).is_ok());
        let token =
            |app: &App, ws: usize, key: &str| app.workspace_info(ws).tokens.get(key).cloned();
        assert_eq!(token(&app, 0, "symbol").as_deref(), Some("🦁"));
        assert_eq!(token(&app, 0, "color"), None);
        assert_eq!(token(&app, 1, "symbol").as_deref(), Some("🦄"));
        let color = token(&app, 1, "color").expect("child has a rule color");
        assert!(color.starts_with('#') && color.len() == 7, "{color}");

        report_workspace_token(&mut app, 0, "symbol", "🥑");
        report_workspace_token(&mut app, 1, "color", "#abcdef");
        assert_eq!(token(&app, 0, "symbol").as_deref(), Some("🥑"));
        assert_eq!(token(&app, 1, "symbol").as_deref(), Some("🦄"));
        assert_eq!(token(&app, 1, "color").as_deref(), Some("#abcdef"));

        // Clearing the reported token uncovers Herdr's own one again.
        let workspace_id = app.public_workspace_id(0);
        app.handle_workspace_report_metadata(
            "req".into(),
            WorkspaceReportMetadataParams {
                workspace_id,
                source: "duty".into(),
                tokens: std::collections::HashMap::from([("symbol".into(), None)]),
                seq: None,
                ttl_ms: None,
            },
        );
        assert_eq!(token(&app, 0, "symbol").as_deref(), Some("🦁"));
    }

    #[test]
    fn set_parent_pins_child_tokens_and_detach_restores_main() {
        let mut app = symbol_test_app(&["/work/duty", "/work/duty", "/tmp"]);
        report_workspace_token(&mut app, 2, "symbol", "🦄");
        set_parent(&mut app, 1, Some(0));
        let pinned = app.state.workspaces[1].assigned_tokens.clone().unwrap();
        assert_eq!(pinned.symbol.as_deref(), Some("🦌"));
        assert!(pinned.color.as_deref().is_some_and(|c| c.len() == 7));
        // The same parent again keeps the pinned pair.
        set_parent(&mut app, 1, Some(0));
        assert_eq!(app.state.workspaces[1].assigned_tokens, Some(pinned));
        assert_eq!(
            app.state.workspaces[1]
                .assigned_tokens
                .as_ref()
                .and_then(|tokens| tokens.symbol.as_deref()),
            Some("🦌")
        );
        // Another parent without a matching record gives the built-in pair.
        set_parent(&mut app, 1, Some(2));
        let reassigned = app.state.workspaces[1].assigned_tokens.clone().unwrap();
        assert_eq!(reassigned.symbol.as_deref(), Some("🧩"));
        assert!(reassigned.color.is_some());
        set_parent(&mut app, 1, None);
        assert_eq!(app.state.workspaces[1].assigned_tokens, None);
        assert_eq!(
            app.workspace_info(1)
                .tokens
                .get("symbol")
                .map(String::as_str),
            Some("🦁")
        );
    }

    fn set_parent(app: &mut App, workspace: usize, parent: Option<usize>) -> String {
        let workspace_id = app.public_workspace_id(workspace);
        let parent_workspace_id = parent.map(|parent| app.public_workspace_id(parent));
        app.handle_workspace_set_parent(
            "req".into(),
            WorkspaceSetParentParams {
                workspace_id,
                parent_workspace_id,
            },
        )
    }

    fn error_code(response: &str) -> String {
        serde_json::from_str::<ErrorResponse>(response)
            .unwrap()
            .error
            .code
    }

    fn worktree_membership(key: &str, linked: bool) -> crate::workspace::WorktreeSpaceMembership {
        crate::workspace::WorktreeSpaceMembership {
            key: key.into(),
            label: key.into(),
            repo_root: PathBuf::from("/repo"),
            checkout_path: PathBuf::from("/repo/checkout"),
            is_linked_worktree: linked,
        }
    }

    #[test]
    fn api_workspace_set_parent_sets_and_clears_with_events() {
        let (mut app, event_hub) = parent_test_app(&["parent", "child"]);
        let parent_id = app.public_workspace_id(0);
        let baseline = event_hub.events_after(0).last().map_or(0, |event| event.0);

        let response = set_parent(&mut app, 1, Some(0));
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::WorkspaceInfo { workspace } = success.result else {
            panic!("expected workspace info");
        };
        assert_eq!(workspace.parent_workspace_id.as_deref(), Some(&*parent_id));
        assert_eq!(
            serde_json::to_value(&workspace).unwrap()["parent_workspace_id"],
            serde_json::json!(parent_id)
        );

        set_parent(&mut app, 1, Some(0));
        set_parent(&mut app, 1, None);
        assert_eq!(app.state.workspaces[1].parent_workspace_id, None);
        assert!(serde_json::to_value(app.workspace_info(1))
            .unwrap()
            .get("parent_workspace_id")
            .is_none());

        let updates = event_hub
            .events_after(baseline)
            .into_iter()
            .filter(|(_, event)| matches!(event.event, EventKind::WorkspaceUpdated))
            .count();
        assert_eq!(updates, 2, "a repeated identical link emits nothing");
    }

    #[test]
    fn api_workspace_set_parent_refuses_self_cycle_and_worktree_shapes() {
        let (mut app, _) = parent_test_app(&["a", "b", "c", "group-root", "linked", "free"]);
        app.state.ensure_test_terminals();
        set_parent(&mut app, 1, Some(0));
        app.state.workspaces[3].worktree_space = Some(worktree_membership("repo", false));
        app.state.workspaces[4].worktree_space = Some(worktree_membership("repo", true));

        assert_eq!(
            error_code(&set_parent(&mut app, 0, Some(1))),
            "workspace_parent_cycle",
            "making an ancestor the child of its descendant closes a cycle"
        );
        // A nested parent is allowed: c becomes a grandchild of a.
        assert!(serde_json::from_str::<SuccessResponse>(&set_parent(&mut app, 2, Some(1))).is_ok());
        let b_pub = app.public_workspace_id(1);
        assert_eq!(
            app.state.workspaces[2].parent_workspace_id.as_deref(),
            Some(b_pub.as_str())
        );
        // Moving the root under its own grandchild closes a cycle.
        assert_eq!(
            error_code(&set_parent(&mut app, 0, Some(2))),
            "workspace_parent_cycle"
        );
        assert_eq!(
            error_code(&set_parent(&mut app, 5, Some(5))),
            "workspace_parent_self"
        );
        assert_eq!(
            error_code(&set_parent(&mut app, 4, Some(5))),
            "workspace_parent_worktree_child"
        );
        assert_eq!(
            error_code(&set_parent(&mut app, 5, Some(4))),
            "workspace_parent_worktree_child"
        );
        assert_eq!(
            error_code(&set_parent(&mut app, 3, Some(5))),
            "workspace_parent_worktree_group"
        );
        let missing = app.public_workspace_id(5);
        assert_eq!(
            error_code(&app.handle_workspace_set_parent(
                "req".into(),
                WorkspaceSetParentParams {
                    workspace_id: missing,
                    parent_workspace_id: Some("missing".into()),
                },
            )),
            "workspace_not_found"
        );
        assert_eq!(app.state.workspaces[5].parent_workspace_id, None);
        app.state.assert_invariants_for_test();
    }

    fn create_child(app: &mut App, parent: usize, label: &str) -> (String, usize) {
        let cwd =
            std::env::temp_dir().join(format!("herdr-create-child-{}-{label}", std::process::id()));
        std::fs::create_dir_all(&cwd).unwrap();
        let response = app.handle_workspace_create_child(
            "req".into(),
            WorkspaceCreateChildParams {
                parent_workspace_id: app.public_workspace_id(parent),
                create: WorkspaceCreateParams {
                    source_workspace_id: None,
                    cwd: Some(cwd.display().to_string()),
                    focus: false,
                    label: None,
                    env: Default::default(),
                },
            },
        );
        let _ = std::fs::remove_dir_all(&cwd);
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::WorkspaceCreated { workspace, .. } = success.result else {
            panic!("expected created workspace, got {response}");
        };
        let index = app.state.workspaces.len() - 1;
        (workspace.workspace_id, index)
    }

    #[tokio::test]
    async fn api_workspace_create_child_accepts_third_level_and_projects_links() {
        use super::super::test_support::{exiting_test_command, shutdown_test_runtimes};
        use crate::config::ShellModeConfig;

        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.default_shell = exiting_test_command().into();
        app.state.shell_mode = ShellModeConfig::NonLogin;
        app.state.workspaces = vec![Workspace::test_new("a")];
        app.state.active = Some(0);
        app.state.selected = 0;
        app.state.ensure_test_terminals();

        // a -> b -> c -> d: a chain of depth at least three.
        let (_, b) = create_child(&mut app, 0, "b");
        let (_, c) = create_child(&mut app, b, "c");
        let (d_id, d) = create_child(&mut app, c, "d");

        let workspaces = app.workspace_list_info();
        let links = |id: &str| {
            workspaces
                .iter()
                .find(|ws| ws.workspace_id == id)
                .and_then(|ws| ws.parent_workspace_id.clone())
        };
        assert_eq!(links(&app.public_workspace_id(0)), None);
        assert_eq!(
            links(&app.public_workspace_id(b)).as_deref(),
            Some(app.public_workspace_id(0).as_str())
        );
        assert_eq!(
            links(&app.public_workspace_id(c)).as_deref(),
            Some(app.public_workspace_id(b).as_str())
        );
        assert_eq!(
            links(&d_id).as_deref(),
            Some(app.public_workspace_id(c).as_str())
        );
        let c_pub = app.public_workspace_id(c);
        assert_eq!(
            app.state.workspaces[d].parent_workspace_id.as_deref(),
            Some(c_pub.as_str())
        );
        // The deep child's creation is visible to subscribers with the link.
        assert!(event_hub.events_after(0).iter().any(|(_, event)| {
            matches!(&event.data, EventData::WorkspaceCreated { workspace }
                if workspace.workspace_id == d_id
                    && workspace.parent_workspace_id.as_deref()
                        == Some(app.public_workspace_id(c).as_str()))
        }));
        app.state.assert_invariants_for_test();
        shutdown_test_runtimes(&mut app);
    }

    #[test]
    fn api_workspace_set_parent_moves_subtree_with_children_and_propagates_events() {
        let (mut app, event_hub) = parent_test_app(&["a", "b", "c", "p", "x"]);
        app.state.ensure_test_terminals();
        set_parent(&mut app, 1, Some(0));
        set_parent(&mut app, 2, Some(1));
        let p0 = app.public_workspace_id(0);
        let p1 = app.public_workspace_id(1);
        let p3 = app.public_workspace_id(3);
        assert_eq!(
            app.state.workspaces[1].parent_workspace_id.as_deref(),
            Some(p0.as_str())
        );
        assert_eq!(
            app.state.workspaces[2].parent_workspace_id.as_deref(),
            Some(p1.as_str())
        );

        let baseline = event_hub.events_after(0).last().map_or(0, |event| event.0);
        // p is outside the subtree rooted at b; move b (with child c) under p.
        let response = set_parent(&mut app, 1, Some(3));
        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::WorkspaceInfo { workspace } = success.result else {
            panic!("expected workspace info");
        };
        assert_eq!(workspace.parent_workspace_id.as_deref(), Some(p3.as_str()));
        assert_eq!(
            app.state.workspaces[1].parent_workspace_id.as_deref(),
            Some(p3.as_str())
        );
        // c keeps its immediate parent b.
        assert_eq!(
            app.state.workspaces[2].parent_workspace_id.as_deref(),
            Some(p1.as_str())
        );
        // Exactly one update for b with the new parent.
        let updates = event_hub
            .events_after(baseline)
            .into_iter()
            .filter(|(_, event)| matches!(event.event, EventKind::WorkspaceUpdated))
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 1);
        assert!(matches!(
            &updates[0].1.data,
            EventData::WorkspaceUpdated { workspace }
                if workspace.workspace_id == p1
                    && workspace.parent_workspace_id.as_deref() == Some(p3.as_str())
        ));
        app.state.assert_invariants_for_test();
    }

    #[test]
    fn api_workspace_close_of_parent_releases_children_without_group_flag() {
        let (mut app, event_hub) = parent_test_app(&["parent", "child", "other"]);
        set_parent(&mut app, 1, Some(0));
        let parent_id = app.public_workspace_id(0);
        let child_id = app.public_workspace_id(1);
        let baseline = event_hub.events_after(0).last().map_or(0, |event| event.0);

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: parent_id,
                close_group: false,
            },
        );
        assert!(serde_json::from_str::<SuccessResponse>(&response).is_ok());

        assert_eq!(app.state.workspaces.len(), 2);
        assert_eq!(app.state.workspaces[0].parent_workspace_id, None);
        assert!(app.state.released_workspace_ids.is_empty());
        let events = event_hub.events_after(baseline);
        assert!(events.iter().any(|(_, event)| matches!(
            &event.data,
            EventData::WorkspaceUpdated { workspace }
                if workspace.workspace_id == child_id
                    && workspace.parent_workspace_id.is_none()
        )));
    }

    #[test]
    fn api_workspace_close_root_releases_only_direct_children_once_each() {
        let (mut app, event_hub) = parent_test_app(&["a", "b", "c", "d", "e"]);
        app.state.ensure_test_terminals();
        set_parent(&mut app, 1, Some(0)); // b -> a
        set_parent(&mut app, 2, Some(1)); // c -> b (grandchild)
        set_parent(&mut app, 3, Some(0)); // d -> a
        set_parent(&mut app, 4, Some(3)); // e -> d (grandchild)
        let b_id = app.public_workspace_id(1);
        let c_id = app.public_workspace_id(2);
        let d_id = app.public_workspace_id(3);
        let baseline = event_hub.events_after(0).last().map_or(0, |event| event.0);

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: app.public_workspace_id(0),
                close_group: false,
            },
        );
        assert!(serde_json::from_str::<SuccessResponse>(&response).is_ok());

        // b and d become roots; c and e keep their parents and stay open.
        assert_eq!(app.state.workspaces.len(), 4);
        assert_eq!(app.state.workspaces[0].parent_workspace_id, None);
        assert_eq!(app.state.workspaces[0].id, b_id);
        assert_eq!(app.state.workspaces[1].id, c_id);
        assert_eq!(
            app.state.workspaces[1].parent_workspace_id.as_deref(),
            Some(b_id.as_str())
        );
        assert_eq!(app.state.workspaces[2].id, d_id);
        assert_eq!(app.state.workspaces[2].parent_workspace_id, None);
        // e retains d as its parent.
        assert!(app.state.workspaces[3].parent_workspace_id.as_deref() == Some(d_id.as_str()));

        let updates = event_hub
            .events_after(baseline)
            .into_iter()
            .filter(|(_, event)| matches!(event.event, EventKind::WorkspaceUpdated))
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 2, "only direct children are updated");
        let mut updated_ids = updates
            .iter()
            .filter_map(|(_, event)| match &event.data {
                EventData::WorkspaceUpdated { workspace } => Some(workspace.workspace_id.clone()),
                _ => None,
            })
            .collect::<Vec<_>>();
        updated_ids.sort();
        let mut expected = vec![b_id, d_id];
        expected.sort();
        assert_eq!(updated_ids, expected);
        app.state.assert_invariants_for_test();
    }

    #[test]
    fn api_workspace_close_intermediate_node_promotes_grandchild_to_root() {
        let (mut app, event_hub) = parent_test_app(&["a", "b", "c"]);
        app.state.ensure_test_terminals();
        set_parent(&mut app, 1, Some(0)); // b -> a
        set_parent(&mut app, 2, Some(1)); // c -> b
        let a_id = app.public_workspace_id(0);
        let c_id = app.public_workspace_id(2);
        let baseline = event_hub.events_after(0).last().map_or(0, |event| event.0);

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: app.public_workspace_id(1),
                close_group: false,
            },
        );
        assert!(serde_json::from_str::<SuccessResponse>(&response).is_ok());

        assert_eq!(app.state.workspaces.len(), 2);
        assert_eq!(app.state.workspaces[0].id, a_id);
        assert_eq!(app.state.workspaces[1].id, c_id);
        assert_eq!(
            app.state.workspaces[1].parent_workspace_id, None,
            "c becomes a root, not a child of a"
        );
        let updates = event_hub
            .events_after(baseline)
            .into_iter()
            .filter(|(_, event)| matches!(event.event, EventKind::WorkspaceUpdated))
            .collect::<Vec<_>>();
        assert_eq!(updates.len(), 1);
        assert!(matches!(
            &updates[0].1.data,
            EventData::WorkspaceUpdated { workspace }
                if workspace.workspace_id == c_id && workspace.parent_workspace_id.is_none()
        ));
        app.state.assert_invariants_for_test();
    }

    #[test]
    fn joining_worktree_group_releases_explicit_parent() {
        let (mut app, _) = parent_test_app(&["parent", "child", "linked"]);
        set_parent(&mut app, 1, Some(0));
        app.set_worktree_membership(1, worktree_membership("repo", false), false);
        assert_eq!(
            app.state.workspaces[1].parent_workspace_id.as_deref(),
            Some(&*app.public_workspace_id(0)),
            "a lone worktree root may stay a child"
        );
        app.set_worktree_membership(2, worktree_membership("repo", true), false);
        assert_eq!(app.state.workspaces[1].parent_workspace_id, None);
    }

    #[test]
    fn api_workspace_move_reorders_workspaces() {
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = vec![
            Workspace::test_new("one"),
            Workspace::test_new("two"),
            Workspace::test_new("three"),
        ];
        app.state.active = Some(0);
        app.state.selected = 0;
        let moved_id = app.public_workspace_id(0);

        let response = app.handle_workspace_move(
            "req".into(),
            WorkspaceMoveParams {
                workspace_id: moved_id.clone(),
                insert_index: 3,
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::WorkspaceList { workspaces } = success.result else {
            panic!("expected workspace list");
        };
        assert_eq!(workspaces[2].workspace_id, moved_id);
        assert_eq!(app.state.workspaces[2].display_name(), "one");
        let events = event_hub.events_after(0);
        assert!(events.iter().any(|(_, event)| {
            matches!(
                &event.data,
                EventData::WorkspaceMoved {
                    workspace_id,
                    insert_index: 3,
                    workspaces,
                } if workspace_id == &moved_id
                    && workspaces[2].workspace_id == moved_id
            )
        }));
    }

    #[test]
    fn api_workspace_move_block_reorders_atomically() {
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = vec![
            Workspace::test_new("child"),
            Workspace::test_new("normal"),
            Workspace::test_new("parent"),
            Workspace::test_new("tail"),
        ];
        let parent_id = app.public_workspace_id(2);
        let child_id = app.public_workspace_id(0);
        let tail_id = app.public_workspace_id(3);

        let response = app.handle_workspace_move_block(
            "req".into(),
            WorkspaceMoveBlockParams {
                workspace_ids: vec![parent_id.clone(), child_id.clone()],
                before_workspace_id: Some(tail_id.clone()),
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::WorkspaceList { workspaces } = success.result else {
            panic!("expected workspace list");
        };
        assert_eq!(
            app.state
                .workspaces
                .iter()
                .map(|workspace| workspace.display_name())
                .collect::<Vec<_>>(),
            ["normal", "parent", "child", "tail"]
        );
        assert_eq!(workspaces[1].workspace_id, parent_id);
        assert_eq!(workspaces[2].workspace_id, child_id);
        let events = event_hub.events_after(0);
        assert_eq!(events.len(), 1);
        assert!(matches!(
            &events[0].1.data,
            EventData::WorkspaceReordered {
                workspace_ids,
                before_workspace_id,
                workspaces,
            } if workspace_ids.first() == Some(&parent_id)
                && workspace_ids.get(1) == Some(&child_id)
                && workspace_ids.len() == 2
                && before_workspace_id.as_deref() == Some(tail_id.as_str())
                && workspaces[1].workspace_id == parent_id
        ));
    }

    #[test]
    fn api_workspace_move_noop_does_not_emit_event() {
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &Config::default(),
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = vec![Workspace::test_new("one"), Workspace::test_new("two")];
        let moved_id = app.public_workspace_id(0);

        let response = app.handle_workspace_move(
            "req".into(),
            WorkspaceMoveParams {
                workspace_id: moved_id.clone(),
                insert_index: 1,
            },
        );

        let success: SuccessResponse = serde_json::from_str(&response).unwrap();
        let ResponseResult::WorkspaceList { workspaces } = success.result else {
            panic!("expected workspace list");
        };
        assert_eq!(workspaces[0].workspace_id, moved_id);
        assert!(event_hub.events_after(0).is_empty());
    }

    // ── token lifecycle tests (3.1 external check & 3.2 persistence) ──

    fn extended_symbol_rules_toml() -> &'static str {
        r##"
[[ui.workspace_symbols.dirs]]
path = "/work/duty"
main = "🦁"
tasks = ["🦄", "🦌", "🦊"]

[[ui.workspace_symbols.dirs]]
path = "/other"
main = "⭐"
tasks = ["a", "b"]

[ui.workspace_symbols.outside]
main = "🏠"
tasks = ["o"]
"##
    }

    fn token_test_app(dirs: &[&str]) -> (App, crate::api::EventHub) {
        let config: Config = toml::from_str(extended_symbol_rules_toml()).unwrap();
        let event_hub = crate::api::EventHub::default();
        let (_api_tx, api_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut app = App::new(
            &config,
            crate::app::AppPolicy::TEST,
            None,
            api_rx,
            event_hub.clone(),
        );
        app.state.workspaces = dirs
            .iter()
            .map(|dir| {
                let mut ws = Workspace::test_new("ws");
                ws.cached_identity_cwd = PathBuf::from(dir);
                ws.cached_git_space = None;
                ws
            })
            .collect();
        app.state.active = Some(0);
        app.state.selected = 0;
        (app, event_hub)
    }

    fn token_symbol(app: &App, ws: usize) -> Option<String> {
        app.workspace_info(ws).tokens.get("symbol").cloned()
    }

    /// 3.1.1: child gets free symbol of the nearest parent's directory.
    #[test]
    fn token_child_uses_nearest_parent_directory() {
        // Parent in /work/duty, parent of parent in /outside
        let dirs = ["/work/duty", "/outside"];
        let (mut app, _) = token_test_app(&dirs);
        set_parent(&mut app, 1, Some(0));
        // Child of /work/duty gets 🦄 from duty's tasks.
        assert_eq!(token_symbol(&app, 1).as_deref(), Some("🦄"));
    }

    /// 3.1.2: child of a workspace outside dirs falls back to outside.
    #[test]
    fn token_child_outside_uses_outside_rules() {
        // Parent in /outside, which is not in any dirs entry.
        let dirs = ["/work/duty", "/outside"];
        let (mut app, _) = token_test_app(&dirs);
        set_parent(&mut app, 0, Some(1));
        // Child of outside parent gets o from outside.tasks.
        assert_eq!(token_symbol(&app, 0).as_deref(), Some("o"));
    }

    /// 3.1.3: first free symbol skips symbols already in use.
    #[test]
    fn token_skips_used_symbols() {
        let dirs = ["/work/duty", "/work/duty", "/work/duty"];
        let (mut app, _) = token_test_app(&dirs);
        // First child gets 🦄.
        set_parent(&mut app, 1, Some(0));
        assert_eq!(token_symbol(&app, 1).as_deref(), Some("🦄"));
        // Second child skips 🦄 and gets 🦌.
        set_parent(&mut app, 2, Some(0));
        assert_eq!(token_symbol(&app, 2).as_deref(), Some("🦌"));
    }

    /// 3.1.4: symbols exhausted → no symbol, but color still assigned.
    #[test]
    fn token_exhausted_symbols_give_no_symbol_but_color() {
        let dirs = [
            "/work/duty",
            "/work/duty",
            "/work/duty",
            "/work/duty",
            "/work/duty",
        ];
        let (mut app, _) = token_test_app(&dirs);
        for child in 1..=4 {
            set_parent(&mut app, child, Some(0));
        }
        let color3 = app.workspace_info(3).tokens.get("color").cloned();
        let color4 = app.workspace_info(4).tokens.get("color").cloned();
        assert_eq!(token_symbol(&app, 3).as_deref(), Some("🦊"));
        // 4th child has no symbol left, but has a color.
        assert_eq!(token_symbol(&app, 4), None);
        assert!(color3.is_some());
        assert!(color4.is_some());
    }

    /// 3.1.5: external symbol occupies a slot.
    #[test]
    fn token_external_symbol_skipped() {
        let dirs = ["/work/duty", "/work/duty", "/work/duty"];
        let (mut app, _) = token_test_app(&dirs);
        // Report external symbol 🦄 on workspace 2, which will be the second child.
        report_workspace_token(&mut app, 2, "symbol", "🦄");
        // First child: 🦄 is already taken by workspace 2's external token → gets 🦌.
        set_parent(&mut app, 1, Some(0));
        assert_eq!(token_symbol(&app, 1).as_deref(), Some("🦌"));
        // Second child gets 🦄 (first free, own external excluded from used set)
        // and gains a pinned color; its parent link is now set.
        set_parent(&mut app, 2, Some(0));
        assert_eq!(token_symbol(&app, 2).as_deref(), Some("🦄"));
        let info = app.workspace_info(2);
        assert!(info.tokens.contains_key("color"));
        assert!(info.parent_workspace_id.is_some());
    }

    /// 3.1.6: same parent again → tokens unchanged, no event.
    #[test]
    fn token_same_parent_keeps_pair_and_emits_no_event() {
        let (mut app, event_hub) = token_test_app(&["/work/duty", "/work/duty"]);
        set_parent(&mut app, 1, Some(0));
        let symbol = token_symbol(&app, 1);
        let color = app.workspace_info(1).tokens.get("color").cloned();
        let baseline = event_hub.events_after(0).last().map_or(0, |e| e.0);

        set_parent(&mut app, 1, Some(0));
        assert_eq!(token_symbol(&app, 1), symbol);
        assert_eq!(app.workspace_info(1).tokens.get("color").cloned(), color);
        let new_events = event_hub
            .events_after(baseline)
            .into_iter()
            .filter(|(_, e)| matches!(e.event, EventKind::WorkspaceUpdated))
            .count();
        assert_eq!(new_events, 0);
    }

    /// 3.1.7: --clear returns the workspace to a root using `main`.
    #[test]
    fn token_clear_restores_main() {
        let (mut app, _) = token_test_app(&["/work/duty", "/work/duty"]);
        set_parent(&mut app, 1, Some(0));
        assert_eq!(token_symbol(&app, 1).as_deref(), Some("🦄"));
        assert!(app.workspace_info(1).tokens.contains_key("color"));

        set_parent(&mut app, 1, None);
        assert_eq!(token_symbol(&app, 1).as_deref(), Some("🦁"));
        assert!(!app.workspace_info(1).tokens.contains_key("color"));
    }

    /// 3.2.1: children keep their pairs when parent is moved.
    #[test]
    fn token_children_keep_pairs_when_parent_moves() {
        let dirs = ["/work/duty", "/work/duty", "/work/duty", "/other"];
        let (mut app, _) = token_test_app(&dirs);
        set_parent(&mut app, 1, Some(0)); // B → A, B gets 🦄
        set_parent(&mut app, 2, Some(1)); // C → B, C gets 🦌
        let c_symbol = token_symbol(&app, 2);
        let c_color = app.workspace_info(2).tokens.get("color").cloned();

        // Move B to another parent in a different directory: B is reassigned
        // from the new parent's rules, while C keeps its parent and pair.
        set_parent(&mut app, 1, Some(3));
        assert_eq!(token_symbol(&app, 1).as_deref(), Some("a"));
        let b_id = app.workspace_info(1).workspace_id.clone();
        assert_eq!(
            app.workspace_info(2).parent_workspace_id.as_deref(),
            Some(b_id.as_str())
        );
        assert_eq!(token_symbol(&app, 2), c_symbol);
        assert_eq!(app.workspace_info(2).tokens.get("color").cloned(), c_color);
    }

    /// 3.2.2: close parent → direct child becomes root (main), loses assigned tokens.
    #[test]
    fn token_close_parent_child_becomes_root_with_main() {
        let (mut app, _) = token_test_app(&["/work/duty", "/work/duty", "/work/duty"]);
        app.state.ensure_test_terminals();
        set_parent(&mut app, 1, Some(0)); // B → A
        set_parent(&mut app, 2, Some(1)); // C → B
        let parent_id = app.public_workspace_id(0);
        let child_id = app.public_workspace_id(1);
        let grandchild_id = app.public_workspace_id(2);
        let c_symbol = token_symbol(&app, 2);
        let c_color = app.workspace_info(2).tokens.get("color").cloned();

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: parent_id,
                close_group: false,
            },
        );
        assert!(serde_json::from_str::<SuccessResponse>(&response).is_ok());

        // B is now a root: shows main, no color, no parent link.
        let b_idx = app.parse_workspace_id(&child_id).unwrap();
        let info_b = app.workspace_info(b_idx);
        assert_eq!(info_b.parent_workspace_id, None);
        assert_eq!(info_b.tokens.get("symbol").map(String::as_str), Some("🦁"));
        assert!(!info_b.tokens.contains_key("color"));

        // C (grandchild) keeps its parent B and its pair.
        let c_idx = app.parse_workspace_id(&grandchild_id).unwrap();
        let info_c = app.workspace_info(c_idx);
        assert_eq!(
            info_c.parent_workspace_id.as_deref(),
            Some(child_id.as_str())
        );
        assert_eq!(info_c.tokens.get("symbol").cloned(), c_symbol);
        assert_eq!(info_c.tokens.get("color").cloned(), c_color);
    }

    /// 3.2.3: close intermediate node → grandchild becomes root with main.
    #[test]
    fn token_close_intermediate_node_grandchild_becomes_root() {
        let (mut app, _) = token_test_app(&["/work/duty", "/work/duty", "/work/duty"]);
        app.state.ensure_test_terminals();
        set_parent(&mut app, 1, Some(0)); // B → A
        set_parent(&mut app, 2, Some(1)); // C → B
        let mid_id = app.public_workspace_id(1);
        let grandchild_id = app.public_workspace_id(2);

        let response = app.handle_workspace_close(
            "req".into(),
            WorkspaceCloseParams {
                workspace_id: mid_id,
                close_group: false,
            },
        );
        assert!(serde_json::from_str::<SuccessResponse>(&response).is_ok());

        // C becomes a root: shows main, no color, no parent link.
        let c_idx = app.parse_workspace_id(&grandchild_id).unwrap();
        let info = app.workspace_info(c_idx);
        assert_eq!(info.parent_workspace_id, None);
        assert_eq!(info.tokens.get("symbol").map(String::as_str), Some("🦁"));
        assert!(!info.tokens.contains_key("color"));
    }
}
