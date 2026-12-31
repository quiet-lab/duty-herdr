use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use crate::api::schema::{InputGuardState, PromptDeliveryStatus};

pub(crate) const MAX_RELEASED_TOMBSTONES: usize = 2000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ReleasedTombstone {
    pub question_id: String,
    pub guard_id: String,
    pub owner_pid: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_token: Option<String>,
    pub released_at_ms: u64,
}

/// Durable structured-consumer registration used by the prompt outbox RPC.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ActiveConsumer {
    pub consumer_id: String,
    pub pid: u32,
    pub process_start_time: u64,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_file: Option<String>,
    pub terminal_id: String,
}

/// Compact terminal outbox receipt retained independently of per-item bodies.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct PersistedTombstone {
    pub body_hash: String,
    pub status: PromptDeliveryStatus,
    pub entry_id: String,
    pub session_id: String,
    pub session_file: String,
    pub persisted_at: u64,
    #[serde(default)]
    pub queue_seq: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GuardRecord {
    pub pane_id: String,
    pub terminal_id: String,
    pub scope_key: String,
    pub guard_id: String,
    pub epoch: u64,
    pub owner_pid: u32,
    pub owner_start_time: u64,
    pub active_questions: std::collections::BTreeSet<String>,
    pub question_tokens: BTreeMap<String, String>,
    pub state: InputGuardState,
    pub released_tombstones: Vec<ReleasedTombstone>,
    pub last_detach: Option<u64>,
    pub next_epoch: u64,
    pub saved_state_version: u64,
    pub active_consumer: Option<ActiveConsumer>,
    pub known_session_files: Vec<String>,
    pub next_queue_seq: u64,
    pub persisted: BTreeMap<String, PersistedTombstone>,
}

impl Default for GuardRecord {
    fn default() -> Self {
        Self {
            pane_id: String::new(),
            terminal_id: String::new(),
            scope_key: String::new(),
            guard_id: String::new(),
            epoch: 0,
            owner_pid: 0,
            owner_start_time: 0,
            active_questions: Default::default(),
            question_tokens: Default::default(),
            state: InputGuardState::Released,
            released_tombstones: Vec::new(),
            last_detach: None,
            next_epoch: 1,
            saved_state_version: 0,
            active_consumer: None,
            known_session_files: Vec::new(),
            next_queue_seq: 1,
            persisted: BTreeMap::new(),
        }
    }
}

impl GuardRecord {
    pub(crate) fn normalize(&mut self) {
        self.question_tokens
            .retain(|question_id, _| self.active_questions.contains(question_id));
        if self.known_session_files.len() > 16 {
            let drain = self.known_session_files.len() - 16;
            self.known_session_files.drain(..drain);
        }
        trim_tombstones(&mut self.released_tombstones);
        trim_persisted(&mut self.persisted);
    }

    pub(crate) fn tombstone(&self, question_id: &str) -> Option<&ReleasedTombstone> {
        self.released_tombstones
            .iter()
            .rev()
            .find(|tombstone| tombstone.question_id == question_id)
    }
}

pub(crate) fn trim_tombstones(tombstones: &mut Vec<ReleasedTombstone>) {
    if tombstones.len() > MAX_RELEASED_TOMBSTONES {
        let drain = tombstones.len() - MAX_RELEASED_TOMBSTONES;
        tombstones.drain(..drain);
    }
}

pub(crate) const MAX_PERSISTED_TOMBSTONES: usize = 5000;

pub(crate) fn trim_persisted(tombstones: &mut BTreeMap<String, PersistedTombstone>) {
    while tombstones.len() > MAX_PERSISTED_TOMBSTONES {
        let Some(oldest) = tombstones
            .iter()
            .min_by_key(|(delivery_id, tombstone)| (tombstone.persisted_at, *delivery_id))
            .map(|(delivery_id, _)| delivery_id.clone())
        else {
            break;
        };
        tombstones.remove(&oldest);
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct GuardStoreInner {
    pub panes: BTreeMap<String, GuardRecord>,
}

pub(crate) struct GuardStore {
    pub(crate) path: PathBuf,
}

impl GuardStore {
    pub(crate) fn at_session_data_dir() -> Self {
        Self::new(
            crate::session::data_dir()
                .join("input-guard-state-v1")
                .join("guards.json"),
        )
    }

    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub(crate) fn load(&self) -> GuardStoreInner {
        match read_store(&self.path) {
            Ok(mut store) => {
                for record in store.panes.values_mut() {
                    record.normalize();
                }
                store
            }
            Err(error) => {
                if error.kind() != io::ErrorKind::NotFound {
                    tracing::warn!(path = %self.path.display(), %error, "failed to read input guard state; starting empty");
                }
                GuardStoreInner::default()
            }
        }
    }

    /// Atomically commits a candidate. Callers install it in memory only after
    /// this succeeds, so disk failures cannot partially move a gate.
    pub(crate) fn commit(&self, candidate: &GuardStoreInner) -> io::Result<()> {
        let parent = self
            .path
            .parent()
            .ok_or_else(|| io::Error::other("input guard state path has no parent"))?;
        std::fs::create_dir_all(parent)?;
        let bytes = serde_json::to_vec_pretty(candidate).map_err(io::Error::other)?;
        let temporary = parent.join(format!(".guards.json.{}.tmp", std::process::id()));
        let mut file = OpenOptions::new()
            .create(true)
            .truncate(true)
            .write(true)
            .open(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        drop(file);
        crate::platform::replace_file(&temporary, &self.path)?;
        sync_parent_directory(parent);
        Ok(())
    }
}

fn read_store(path: &Path) -> io::Result<GuardStoreInner> {
    let file = File::open(path)?;
    serde_json::from_reader(file).map_err(io::Error::other)
}

#[cfg(unix)]
fn sync_parent_directory(path: &Path) {
    if let Ok(directory) = File::open(path) {
        let _ = directory.sync_all();
    }
}

#[cfg(not(unix))]
fn sync_parent_directory(_path: &Path) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_records_accept_new_outbox_fields_as_defaults() {
        let mut record: GuardRecord = serde_json::from_value(serde_json::json!({
            "pane_id": "p_1", "terminal_id": "t", "scope_key": "s",
            "guard_id": "g", "epoch": 1, "owner_pid": 2,
            "owner_start_time": 3, "state": "active"
        }))
        .unwrap();
        record.active_questions.insert("q".into());
        record.question_tokens.insert("q".into(), "token".into());
        record
            .question_tokens
            .insert("stale".into(), "token".into());
        record.normalize();
        assert_eq!(record.next_queue_seq, 1);
        assert!(record.active_consumer.is_none());
        assert_eq!(record.question_tokens.len(), 1);
    }

    #[test]
    fn persisted_receipts_are_bounded_to_five_thousand_newest() {
        let mut record = GuardRecord::default();
        for sequence in 0..=MAX_PERSISTED_TOMBSTONES as u64 {
            record.persisted.insert(
                format!("delivery-{sequence}"),
                PersistedTombstone {
                    body_hash: "hash".into(),
                    status: PromptDeliveryStatus::Persisted,
                    entry_id: "entry".into(),
                    session_id: "session".into(),
                    session_file: "session.jsonl".into(),
                    persisted_at: sequence,
                    queue_seq: sequence,
                },
            );
        }
        record.normalize();
        assert_eq!(record.persisted.len(), MAX_PERSISTED_TOMBSTONES);
        assert!(!record.persisted.contains_key("delivery-0"));
        assert!(record
            .persisted
            .contains_key(&format!("delivery-{MAX_PERSISTED_TOMBSTONES}")));
    }

    #[test]
    fn commit_survives_rehydrate() {
        let directory = super::super::TestDirectory::new("store");
        let store = GuardStore::new(directory.path().join("guards.json"));
        let mut value = GuardStoreInner::default();
        value.panes.insert(
            "p_1".into(),
            GuardRecord {
                pane_id: "p_1".into(),
                guard_id: "g".into(),
                ..GuardRecord::default()
            },
        );
        store.commit(&value).unwrap();
        assert_eq!(store.load(), value);
    }
}
