use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptDeliveryStatus {
    Queued,
    Inflight,
    InMemory,
    Persisted,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentPromptStatusParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delivery_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentPromptConsumerRegisterParams {
    pub pane_id: String,
    pub consumer_id: String,
    pub pid: u32,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_session_file: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentPromptNextParams {
    pub pane_id: String,
    pub consumer_id: String,
    pub session_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentPromptAckParams {
    pub pane_id: String,
    pub delivery_id: String,
    pub body_hash: String,
    #[serde(default = "super::common::default_true")]
    pub persisted: bool,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_file: Option<String>,
    pub entry_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub consumer_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lease_generation: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentPromptNackParams {
    pub pane_id: String,
    pub delivery_id: String,
    pub consumer_id: String,
    pub reason: String,
    pub release_reservation: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentPromptWaitParams {
    pub pane_id: String,
    pub after_version: u64,
    pub timeout_ms: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PromptOutboxCounts {
    pub queued: u32,
    pub inflight: u32,
    pub in_memory: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PromptStatusEntry {
    pub delivery_id: String,
    pub status: PromptDeliveryStatus,
    pub queue_seq: u64,
    pub attempts: u64,
    pub body_hash: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct PromptOutboxDelivery {
    pub delivery_id: String,
    pub text: String,
    pub body_hash: String,
    pub queue_seq: u64,
    pub lease_generation: u64,
    pub previous_session_files: Vec<String>,
    pub known_session_files: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptEnqueueResult {
    pub delivery_id: String,
    pub queue_status: PromptDeliveryStatus,
    pub queue_seq: u64,
    pub state_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptStatusResult {
    pub supported: bool,
    pub state_version: u64,
    pub structured_consumer: bool,
    pub counts: PromptOutboxCounts,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub entry: Option<PromptStatusEntry>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptNextResult {
    pub state_version: u64,
    pub item: Option<PromptOutboxDelivery>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptAckResult {
    pub ok: bool,
    pub status: PromptDeliveryStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub already_acknowledged: Option<bool>,
    pub state_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptNackResult {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ignored: Option<bool>,
    pub state_version: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentPromptWaitResult {
    pub changed: bool,
    pub guard_active: bool,
    pub state_version: u64,
}

/// Internal enqueue arguments. The public wire shape remains `AgentPromptParams`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PromptEnqueue {
    pub pane_id: String,
    pub delivery_id: String,
    pub text: String,
    pub metadata: BTreeMap<String, String>,
}
