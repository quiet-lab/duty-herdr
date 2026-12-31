use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use crate::api::schema::PromptDeliveryStatus;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct OutboxItem {
    pub delivery_id: String,
    pub text: String,
    pub body_hash: String,
    pub target_pane_id: String,
    pub queue_seq: u64,
    pub status: PromptDeliveryStatus,
    pub metadata: BTreeMap<String, String>,
    pub session_id: Option<String>,
    pub session_file: Option<String>,
    pub entry_id: Option<String>,
    pub previous_session_files: Vec<String>,
    pub consumer_id: Option<String>,
    pub lease_generation: u64,
    pub inflight_since: u64,
    pub reservation_expires_at: u64,
    pub attempts: u64,
    pub consecutive_unobserved: u32,
    pub eligible_after_ms: u64,
    pub created_at: u64,
    pub persisted_at: u64,
}

impl Default for OutboxItem {
    fn default() -> Self {
        Self {
            delivery_id: String::new(),
            text: String::new(),
            body_hash: String::new(),
            target_pane_id: String::new(),
            queue_seq: 0,
            status: PromptDeliveryStatus::Queued,
            metadata: BTreeMap::new(),
            session_id: None,
            session_file: None,
            entry_id: None,
            previous_session_files: Vec::new(),
            consumer_id: None,
            lease_generation: 0,
            inflight_since: 0,
            reservation_expires_at: 0,
            attempts: 0,
            consecutive_unobserved: 0,
            eligible_after_ms: 0,
            created_at: 0,
            persisted_at: 0,
        }
    }
}

impl OutboxItem {
    pub(crate) fn remember_previous_session(&mut self) {
        if let Some(session_file) = self.session_file.clone() {
            push_recent(&mut self.previous_session_files, session_file, 16);
        }
    }

    pub(crate) fn reset_for_redelivery(&mut self) {
        self.remember_previous_session();
        self.status = PromptDeliveryStatus::Queued;
        self.consumer_id = None;
        self.inflight_since = 0;
        self.reservation_expires_at = 0;
    }

    pub(crate) fn file_stem(&self) -> String {
        let prefix = self.body_hash.get(..16).unwrap_or(&self.body_hash);
        format!("{}-{prefix}", self.queue_seq)
    }
}

pub(crate) fn body_hash(text: &str) -> String {
    format!("{:x}", Sha256::digest(text.as_bytes()))
}

pub(crate) fn push_recent(values: &mut Vec<String>, value: String, limit: usize) {
    if value.is_empty() {
        return;
    }
    values.retain(|existing| existing != &value);
    values.push(value);
    if values.len() > limit {
        let drain = values.len() - limit;
        values.drain(..drain);
    }
}
