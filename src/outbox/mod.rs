mod item;
mod persist;

use std::{
    collections::{BTreeMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{Condvar, Mutex, MutexGuard},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use crate::{api::schema::PromptDeliveryStatus, input_guard::store::PersistedTombstone};

pub(crate) use item::{body_hash, push_recent, OutboxItem};
#[cfg(test)]
pub(crate) use persist::path as item_path;
pub(crate) use persist::{remove as remove_item, write as write_item};

pub(crate) const LEASE_MS: u64 = 20_000;
pub(crate) const MAX_ITEMS: usize = 1000;
pub(crate) const MAX_TEXT_BYTES: usize = 32 * 1024 * 1024;
pub(crate) const MAX_PROMPT_BYTES: usize = 1024 * 1024;

/// Live per-pane queue. Item bodies and leases live here; `guards.json` contains
/// only consumer metadata, the next sequence and terminal persisted receipts.
pub(crate) struct OutboxState {
    inner: Mutex<OutboxStateInner>,
    changed: Condvar,
}

#[derive(Debug)]
pub(crate) struct OutboxStateInner {
    pub state_version: u64,
    pub guard_active: bool,
    pub orphaned: bool,
    pub next_queue_seq: u64,
    pub items: BTreeMap<u64, OutboxItem>,
    pub directory: PathBuf,
}

impl OutboxState {
    pub(crate) fn empty(
        saved_state_version: u64,
        guard_active: bool,
        next_queue_seq: u64,
        directory: PathBuf,
    ) -> Self {
        Self {
            inner: Mutex::new(OutboxStateInner {
                state_version: saved_state_version.max(unix_now_ms()),
                guard_active,
                orphaned: false,
                next_queue_seq: next_queue_seq.max(1),
                items: BTreeMap::new(),
                directory,
            }),
            changed: Condvar::new(),
        }
    }

    /// Loads and rehydrates one pane. Terminal tombstones win over files left
    /// between the guards.json commit and per-item deletion.
    pub(crate) fn load(
        pane_id: &str,
        saved_state_version: u64,
        guard_active: bool,
        saved_next_queue_seq: u64,
        persisted: &BTreeMap<String, PersistedTombstone>,
        outbox_root: &Path,
        orphaned: bool,
    ) -> Self {
        let directory = outbox_root.join(pane_id);
        let mut items = BTreeMap::new();
        let mut seen_delivery_ids = HashSet::new();
        let mut maximum_seq = 0;
        match std::fs::read_dir(&directory) {
            Ok(entries) => {
                for entry in entries {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            tracing::warn!(pane_id, %error, "failed to enumerate prompt outbox entry");
                            continue;
                        }
                    };
                    let path = entry.path();
                    if path.extension().and_then(|value| value.to_str()) != Some("json") {
                        continue;
                    }
                    let item = match std::fs::File::open(&path)
                        .map_err(io::Error::other)
                        .and_then(|file| {
                            serde_json::from_reader::<_, OutboxItem>(file).map_err(io::Error::other)
                        }) {
                        Ok(item) => item,
                        Err(error) => {
                            tracing::warn!(pane_id, path = %path.display(), %error, "ignoring malformed prompt outbox item");
                            continue;
                        }
                    };
                    if item.target_pane_id != pane_id || item.queue_seq == 0 {
                        tracing::warn!(pane_id, path = %path.display(), "ignoring prompt outbox item with invalid identity");
                        continue;
                    }
                    maximum_seq = maximum_seq.max(item.queue_seq);
                    if persisted.contains_key(&item.delivery_id) {
                        if let Err(error) = std::fs::remove_file(&path) {
                            if error.kind() != io::ErrorKind::NotFound {
                                tracing::warn!(pane_id, path = %path.display(), %error, "failed to remove persisted prompt outbox item");
                            }
                        }
                        continue;
                    }
                    if !seen_delivery_ids.insert(item.delivery_id.clone()) {
                        tracing::warn!(pane_id, delivery_id = item.delivery_id, path = %path.display(), "removing duplicate prompt outbox item");
                        if let Err(error) = std::fs::remove_file(&path) {
                            tracing::warn!(pane_id, path = %path.display(), %error, "failed to remove duplicate prompt outbox item");
                        }
                        continue;
                    }
                    let mut item = item;
                    if matches!(
                        item.status,
                        PromptDeliveryStatus::Inflight | PromptDeliveryStatus::InMemory
                    ) {
                        let original = item.clone();
                        item.reset_for_redelivery();
                        if let Err(error) = write_item(&directory, &item) {
                            tracing::warn!(pane_id, delivery_id = item.delivery_id, %error, "failed to rehydrate prompt outbox item; preserving its previous state");
                            item = original;
                        }
                    }
                    items.insert(item.queue_seq, item);
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => {
                tracing::warn!(pane_id, path = %directory.display(), %error, "failed to read prompt outbox directory");
            }
        }
        let state = Self::empty(
            saved_state_version,
            guard_active,
            saved_next_queue_seq.max(maximum_seq.saturating_add(1)),
            directory,
        );
        {
            let mut inner = state.lock();
            inner.orphaned = orphaned;
            inner.items = items;
        }
        state
    }

    pub(crate) fn lock(&self) -> MutexGuard<'_, OutboxStateInner> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub(crate) fn snapshot(&self) -> (u64, bool) {
        let inner = self.lock();
        (inner.state_version, inner.guard_active)
    }

    pub(crate) fn guard_changed(&self, guard_active: bool) {
        let mut inner = self.lock();
        inner.guard_active = guard_active;
        self.bump_locked(&mut inner);
    }

    pub(crate) fn set_guard_active(&self, guard_active: bool) {
        self.lock().guard_active = guard_active;
    }

    pub(crate) fn set_orphaned(&self, orphaned: bool) {
        self.lock().orphaned = orphaned;
    }

    pub(crate) fn bump_locked(&self, inner: &mut OutboxStateInner) {
        inner.state_version = inner.state_version.saturating_add(1);
        self.changed.notify_all();
    }

    pub(crate) fn expire_due_leases_locked(
        &self,
        inner: &mut OutboxStateInner,
        now_ms: u64,
    ) -> io::Result<bool> {
        let expired: Vec<u64> = inner
            .items
            .values()
            .filter(|item| {
                item.status == PromptDeliveryStatus::Inflight
                    && item.reservation_expires_at <= now_ms
            })
            .map(|item| item.queue_seq)
            .collect();
        let changed = reset_items_locked(inner, expired)?;
        if changed > 0 {
            self.bump_locked(inner);
        }
        Ok(changed > 0)
    }

    pub(crate) fn reset_in_memory_locked(&self, inner: &mut OutboxStateInner) -> io::Result<usize> {
        let queue_seqs: Vec<u64> = inner
            .items
            .values()
            .filter(|item| item.status == PromptDeliveryStatus::InMemory)
            .map(|item| item.queue_seq)
            .collect();
        reset_items_locked(inner, queue_seqs)
    }

    /// Edge-triggered wait: queued availability and elapsed backoff never wake
    /// a waiter by themselves, and only lease cleanup can change the version here.
    pub(crate) fn wait(
        &self,
        after_version: u64,
        timeout_ms: u32,
    ) -> io::Result<(bool, bool, u64)> {
        let mut inner = self.lock();
        let mut now = unix_now_ms();
        self.expire_due_leases_locked(&mut inner, now)?;
        if inner.state_version > after_version {
            return Ok((true, inner.guard_active, inner.state_version));
        }
        let nearest_deadline = inner
            .items
            .values()
            .filter_map(|item| match item.status {
                PromptDeliveryStatus::Inflight if item.reservation_expires_at > now => {
                    Some(item.reservation_expires_at)
                }
                PromptDeliveryStatus::Queued if item.eligible_after_ms > now => {
                    Some(item.eligible_after_ms)
                }
                _ => None,
            })
            .min();
        let deadline_wait = nearest_deadline
            .map(|deadline| deadline.saturating_sub(now).max(1))
            .unwrap_or(u64::from(timeout_ms));
        let wait_ms = u64::from(timeout_ms).min(deadline_wait);
        let (mut inner, _) = self
            .changed
            .wait_timeout_while(inner, Duration::from_millis(wait_ms), |inner| {
                inner.state_version <= after_version
            })
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        now = unix_now_ms();
        self.expire_due_leases_locked(&mut inner, now)?;
        Ok((
            inner.state_version > after_version,
            inner.guard_active,
            inner.state_version,
        ))
    }
}

/// Writes a batch of redelivery transitions before publishing any of them in
/// memory. A failed batch restores the files already replaced in this pass.
fn reset_items_locked(inner: &mut OutboxStateInner, queue_seqs: Vec<u64>) -> io::Result<usize> {
    let mut transitions = Vec::new();
    for queue_seq in queue_seqs {
        let Some(original) = inner.items.get(&queue_seq).cloned() else {
            continue;
        };
        let mut replacement = original.clone();
        replacement.reset_for_redelivery();
        transitions.push((queue_seq, original, replacement));
    }

    let mut written = 0;
    for (_, _, replacement) in &transitions {
        if let Err(error) = write_item(&inner.directory, replacement) {
            for (_, original, _) in transitions.iter().take(written) {
                if let Err(rollback_error) = write_item(&inner.directory, original) {
                    tracing::warn!(delivery_id = original.delivery_id, %rollback_error, "failed to roll back prompt outbox redelivery file");
                }
            }
            return Err(error);
        }
        written += 1;
    }
    let changed = transitions.len();
    for (queue_seq, _, replacement) in transitions {
        inner.items.insert(queue_seq, replacement);
    }
    Ok(changed)
}

pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(queue_seq: u64, status: PromptDeliveryStatus) -> OutboxItem {
        OutboxItem {
            delivery_id: format!("d{queue_seq}"),
            text: "hello".into(),
            body_hash: body_hash("hello"),
            target_pane_id: "p_1".into(),
            queue_seq,
            status,
            reservation_expires_at: 1,
            ..OutboxItem::default()
        }
    }

    #[test]
    fn expired_lease_is_cleaned_exactly_once() {
        let directory = crate::input_guard::TestDirectory::new("outbox-lease");
        let state = OutboxState::empty(0, true, 1, directory.path().to_owned());
        state
            .lock()
            .items
            .insert(1, item(1, PromptDeliveryStatus::Inflight));
        let mut inner = state.lock();
        assert!(state.expire_due_leases_locked(&mut inner, 2).unwrap());
        let version = inner.state_version;
        assert!(!state.expire_due_leases_locked(&mut inner, 3).unwrap());
        assert_eq!(inner.state_version, version);
        assert_eq!(inner.items[&1].status, PromptDeliveryStatus::Queued);
        assert_eq!(inner.items[&1].reservation_expires_at, 0);
    }

    #[test]
    fn wait_does_not_observe_free_queued_item_as_an_edge() {
        let directory = crate::input_guard::TestDirectory::new("outbox-wait");
        let state = OutboxState::empty(0, false, 1, directory.path().to_owned());
        let version = state.snapshot().0;
        state
            .lock()
            .items
            .insert(1, item(1, PromptDeliveryStatus::Queued));
        let started = std::time::Instant::now();
        let (changed, _, current) = state.wait(version, 30).unwrap();
        assert!(!changed);
        assert_eq!(current, version);
        assert!(started.elapsed() >= Duration::from_millis(20));
    }

    #[test]
    fn rehydrate_resets_inflight_and_in_memory_and_tombstone_wins() {
        let directory = crate::input_guard::TestDirectory::new("outbox-rehydrate");
        let root = directory.path().join("outbox");
        let pane_directory = root.join("p_1");
        let mut first = item(1, PromptDeliveryStatus::Inflight);
        first.session_file = Some("old.jsonl".into());
        let mut second = item(2, PromptDeliveryStatus::InMemory);
        second.consecutive_unobserved = 3;
        second.eligible_after_ms = 123_456;
        let third = item(3, PromptDeliveryStatus::Queued);
        write_item(&pane_directory, &first).unwrap();
        write_item(&pane_directory, &second).unwrap();
        write_item(&pane_directory, &third).unwrap();
        for saved in [&first, &second, &third] {
            let encoded = std::fs::read_to_string(item_path(&pane_directory, saved)).unwrap();
            serde_json::from_str::<OutboxItem>(&encoded).unwrap();
        }
        let persisted = BTreeMap::from([(
            third.delivery_id.clone(),
            PersistedTombstone {
                body_hash: third.body_hash.clone(),
                status: PromptDeliveryStatus::Persisted,
                entry_id: "e".into(),
                session_id: "s".into(),
                session_file: "s.jsonl".into(),
                persisted_at: 1,
                queue_seq: 3,
            },
        )]);
        let state = OutboxState::load("p_1", 0, false, 1, &persisted, &root, false);
        let inner = state.lock();
        assert_eq!(inner.items.len(), 2);
        assert_eq!(inner.items[&1].status, PromptDeliveryStatus::Queued);
        assert_eq!(inner.items[&2].status, PromptDeliveryStatus::Queued);
        assert_eq!(inner.items[&2].consecutive_unobserved, 3);
        assert_eq!(inner.items[&2].eligible_after_ms, 123_456);
        assert_eq!(inner.items[&1].previous_session_files, ["old.jsonl"]);
        assert_eq!(inner.next_queue_seq, 4);
        assert!(!item_path(&pane_directory, &third).exists());
    }
}
