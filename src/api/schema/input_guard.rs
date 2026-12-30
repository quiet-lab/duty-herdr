use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneInputGuardStatusParams {
    pub pane_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneInputGuardAcquireParams {
    pub pane_id: String,
    pub scope_key: String,
    pub question_id: String,
    pub guard_id: String,
    pub owner_pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_token: Option<String>,
}

pub type PaneInputGuardAdoptParams = PaneInputGuardAcquireParams;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneInputGuardReleaseParams {
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_id: Option<String>,
    pub owner_pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reconcile_stale: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_token: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputGuardDetachReason {
    SessionTeardown,
    ProcessExit,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneInputGuardDetachParams {
    pub pane_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_id: Option<String>,
    pub reason: InputGuardDetachReason,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pid: Option<u32>,
}

/// Operator-only guard clear. This is deliberately separate from the five
/// package-facing guard methods and never accepts a `force` release flag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PaneInputGuardClearParams {
    pub pane_id: String,
    pub audit_reason: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum InputGuardState {
    Active,
    SuspendedDeadOwner,
    Released,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InputGuardSummary {
    pub guard_id: String,
    pub epoch: u64,
    pub scope_key: String,
    pub active_questions: Vec<String>,
    pub active_question_count: usize,
    pub state: InputGuardState,
    pub owner_pid: u32,
    pub owner_start_time: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InputGuardStatus {
    pub supported: bool,
    pub state_version: u64,
    pub guard: Option<InputGuardSummary>,
    pub outbox_queued_count: u32,
    pub structured_consumer: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InputGuardAcquireResult {
    pub guard_id: String,
    pub epoch: u64,
    pub state: InputGuardState,
    pub already_released: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adopted: Option<bool>,
    pub barrier_confirmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InputGuardReleaseResult {
    pub released: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_still_active: Option<bool>,
    pub state: InputGuardState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_released: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct InputGuardDetachResult {
    pub state: InputGuardState,
    pub closed_gate: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::schema::{ErrorBody, ResponseResult};

    #[test]
    fn error_body_has_only_code_and_message_for_guard_codes() {
        for code in [
            "input_guard_active",
            "input_guard_stale",
            "input_guard_owner_alive",
            "input_guard_conflict",
            "input_guard_owner_mismatch",
            "input_guard_persistence_error",
            "input_guard_owner_not_pane_process",
            "input_guard_dead_owner",
            "input_guard_capability_unavailable",
        ] {
            let value = serde_json::to_value(ErrorBody {
                code: code.into(),
                message: "guard error".into(),
            })
            .unwrap();
            assert_eq!(value.as_object().unwrap().len(), 2);
            assert_eq!(value["code"], code);
            assert_eq!(value["message"], "guard error");
        }
    }

    #[test]
    fn old_client_can_ignore_new_result_fields() {
        #[derive(serde::Deserialize)]
        struct OldAcquireClient {
            guard_id: String,
            epoch: u64,
            state: InputGuardState,
            already_released: bool,
        }
        let response = ResponseResult::InputGuardAcquired {
            guard_id: "g".into(),
            epoch: 1,
            state: InputGuardState::Active,
            already_released: false,
            adopted: Some(true),
            barrier_confirmed: true,
            question_token: Some("token".into()),
        };
        let value = serde_json::to_value(response).unwrap();
        assert_eq!(value["type"], "input_guard_acquired");
        let old: OldAcquireClient = serde_json::from_value(value).unwrap();
        assert_eq!(old.guard_id, "g");
        assert_eq!(old.epoch, 1);
        assert_eq!(old.state, InputGuardState::Active);
        assert!(!old.already_released);
    }

    #[test]
    fn protocol_version_remains_22() {
        assert_eq!(crate::protocol::PROTOCOL_VERSION, 22);
    }
}
