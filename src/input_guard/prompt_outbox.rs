use super::{
    store::{ActiveConsumer, PersistedTombstone},
    GuardError, GuardRecord, InputGuardHub, PaneGuardEntry,
};
use crate::{
    api::schema::{
        AgentPromptAckParams, AgentPromptAckResult, AgentPromptConsumerRegisterParams,
        AgentPromptEnqueueResult, AgentPromptNackParams, AgentPromptNackResult,
        AgentPromptNextParams, AgentPromptNextResult, AgentPromptStatusParams,
        AgentPromptStatusResult, AgentPromptWaitParams, AgentPromptWaitResult, InputGuardState,
        PromptDeliveryStatus, PromptOutboxCounts, PromptOutboxDelivery, PromptStatusEntry,
    },
    outbox::{
        body_hash, push_recent, remove_item, unix_now_ms, write_item, OutboxItem, OutboxStateInner,
        LEASE_MS, MAX_ITEMS, MAX_PROMPT_BYTES, MAX_TEXT_BYTES,
    },
};

impl InputGuardHub {
    pub(crate) fn prompt_enqueue(
        &self,
        params: crate::api::schema::PromptEnqueue,
    ) -> Result<AgentPromptEnqueueResult, GuardError> {
        if params.delivery_id.is_empty() || params.delivery_id.chars().count() > 256 {
            return Err(GuardError::invalid(
                "delivery_id must contain between 1 and 256 characters",
            ));
        }
        if params.text.is_empty() || params.text.len() > MAX_PROMPT_BYTES {
            return Err(GuardError::invalid(
                "queued prompt text must contain between 1 byte and 1 MiB",
            ));
        }
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        let body_hash = body_hash(&params.text);
        let mut store = self.lock_store();
        let empty = GuardRecord {
            pane_id: params.pane_id.clone(),
            terminal_id: entry.terminal_id.clone(),
            ..GuardRecord::default()
        };
        let record = store.panes.get(&params.pane_id).unwrap_or(&empty);
        let outbox = self.outbox_state(&params.pane_id, record);
        let mut inner = outbox.lock();
        if let Some(tombstone) = record.persisted.get(&params.delivery_id) {
            if tombstone.body_hash != body_hash {
                return Err(delivery_conflict());
            }
            return Ok(AgentPromptEnqueueResult {
                delivery_id: params.delivery_id,
                queue_status: PromptDeliveryStatus::Persisted,
                queue_seq: tombstone.queue_seq,
                state_version: inner.state_version,
            });
        }
        if let Some(existing) = inner
            .items
            .values()
            .find(|item| item.delivery_id == params.delivery_id)
        {
            if existing.body_hash != body_hash {
                return Err(delivery_conflict());
            }
            return Ok(AgentPromptEnqueueResult {
                delivery_id: params.delivery_id,
                queue_status: existing.status,
                queue_seq: existing.queue_seq,
                state_version: inner.state_version,
            });
        }
        let text_bytes = inner
            .items
            .values()
            .map(|item| item.text.len())
            .sum::<usize>();
        if inner.items.len() >= MAX_ITEMS
            || text_bytes.saturating_add(params.text.len()) > MAX_TEXT_BYTES
        {
            return Err(GuardError::new(
                "prompt_outbox_full",
                "the pane prompt outbox has reached its item or text-byte limit",
            ));
        }
        let queue_seq = inner.next_queue_seq.max(record.next_queue_seq).max(1);
        let item = OutboxItem {
            delivery_id: params.delivery_id.clone(),
            text: params.text,
            body_hash,
            target_pane_id: params.pane_id.clone(),
            queue_seq,
            status: PromptDeliveryStatus::Queued,
            metadata: params.metadata,
            created_at: unix_now_ms(),
            ..OutboxItem::default()
        };
        write_item(&inner.directory, &item).map_err(GuardError::persistence)?;
        let mut candidate = store.clone();
        let next_record = candidate
            .panes
            .entry(params.pane_id.clone())
            .or_insert_with(|| GuardRecord {
                pane_id: params.pane_id.clone(),
                terminal_id: entry.terminal_id.clone(),
                ..GuardRecord::default()
            });
        next_record.next_queue_seq = queue_seq.saturating_add(1);
        next_record.saved_state_version = inner.state_version.saturating_add(1);
        if let Err(error) = self.store.commit(&candidate) {
            let _ = remove_item(&inner.directory, &item);
            return Err(GuardError::persistence(error));
        }
        *store = candidate;
        inner.next_queue_seq = queue_seq.saturating_add(1);
        inner.items.insert(queue_seq, item);
        outbox.bump_locked(&mut inner);
        Ok(AgentPromptEnqueueResult {
            delivery_id: params.delivery_id,
            queue_status: PromptDeliveryStatus::Queued,
            queue_seq,
            state_version: inner.state_version,
        })
    }

    pub(crate) fn prompt_status(
        &self,
        params: AgentPromptStatusParams,
    ) -> Result<AgentPromptStatusResult, GuardError> {
        let Some(pane_id) = params.pane_id else {
            return Ok(AgentPromptStatusResult {
                supported: true,
                state_version: 0,
                structured_consumer: false,
                counts: PromptOutboxCounts::default(),
                entry: None,
            });
        };
        let entry = self
            .entry(&pane_id)
            .ok_or_else(|| Self::capability_unavailable(&pane_id))?;
        let mut store = self.lock_store();
        self.self_heal_read_locked(&pane_id, &mut store);
        let record = store.panes.get(&pane_id).cloned();
        let structured_consumer = record
            .as_ref()
            .is_some_and(|record| Self::consumer_live(record.active_consumer.as_ref(), &entry));
        let outbox = self.outbox_state_optional(&pane_id, record.as_ref());
        let inner = outbox.lock();
        let counts = counts(&inner);
        let status_entry = params.delivery_id.and_then(|delivery_id| {
            if let Some(tombstone) = record
                .as_ref()
                .and_then(|record| record.persisted.get(&delivery_id))
            {
                return Some(PromptStatusEntry {
                    delivery_id,
                    status: PromptDeliveryStatus::Persisted,
                    queue_seq: tombstone.queue_seq,
                    attempts: 0,
                    body_hash: tombstone.body_hash.clone(),
                    session_id: Some(tombstone.session_id.clone()),
                    session_file: Some(tombstone.session_file.clone()),
                    entry_id: Some(tombstone.entry_id.clone()),
                });
            }
            inner
                .items
                .values()
                .find(|item| item.delivery_id == delivery_id)
                .map(status_entry)
        });
        Ok(AgentPromptStatusResult {
            supported: true,
            state_version: inner.state_version,
            structured_consumer,
            counts,
            entry: status_entry,
        })
    }

    pub(crate) fn prompt_consumer_register(
        &self,
        params: AgentPromptConsumerRegisterParams,
        peer_pid: Option<u32>,
    ) -> Result<u64, GuardError> {
        if params.consumer_id.is_empty() || params.session_id.is_empty() {
            return Err(GuardError::invalid(
                "consumer_id and session_id must not be empty",
            ));
        }
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        let process_start_time = self.validate_caller(&entry, params.pid, peer_pid)?;
        let mut store = self.lock_store();
        let empty = GuardRecord {
            pane_id: params.pane_id.clone(),
            terminal_id: entry.terminal_id.clone(),
            ..GuardRecord::default()
        };
        let record = store.panes.get(&params.pane_id).unwrap_or(&empty);
        let previous_consumer = record.active_consumer.clone();
        let reset_in_memory = previous_consumer.as_ref().is_some_and(|previous| {
            previous.consumer_id != params.consumer_id || previous.session_id != params.session_id
        });
        let outbox = self.outbox_state(&params.pane_id, record);
        let mut inner = outbox.lock();
        let original_items = inner.items.clone();
        let reset = if reset_in_memory {
            outbox
                .reset_in_memory_locked(&mut inner)
                .map_err(GuardError::persistence)?
        } else {
            0
        };
        let active_consumer = ActiveConsumer {
            consumer_id: params.consumer_id,
            pid: params.pid,
            process_start_time,
            session_id: params.session_id,
            session_file: params.session_file.clone(),
            terminal_id: entry.terminal_id.clone(),
        };
        let mut candidate = store.clone();
        let candidate_record = candidate
            .panes
            .entry(params.pane_id.clone())
            .or_insert_with(|| GuardRecord {
                pane_id: params.pane_id.clone(),
                terminal_id: entry.terminal_id.clone(),
                ..GuardRecord::default()
            });
        if let Some(path) = params.previous_session_file {
            push_recent(&mut candidate_record.known_session_files, path, 16);
        }
        if let Some(path) = params.session_file {
            push_recent(&mut candidate_record.known_session_files, path, 16);
        }
        candidate_record.active_consumer = Some(active_consumer);
        candidate_record.normalize();
        let metadata_changed = store.panes.get(&params.pane_id).is_none_or(|previous| {
            previous.active_consumer != candidate_record.active_consumer
                || previous.known_session_files != candidate_record.known_session_files
        });
        if metadata_changed {
            candidate_record.saved_state_version = inner
                .state_version
                .saturating_add(u64::from(reset > 0))
                .saturating_add(1);
        }
        if metadata_changed {
            if let Err(error) = self.store.commit(&candidate) {
                for original in original_items.values().filter(|item| {
                    item.status == PromptDeliveryStatus::InMemory
                        && inner.items.get(&item.queue_seq) != Some(item)
                }) {
                    let _ = write_item(&inner.directory, original);
                }
                inner.items = original_items;
                return Err(GuardError::persistence(error));
            }
            *store = candidate;
        }
        if reset > 0 {
            outbox.bump_locked(&mut inner);
        }
        if metadata_changed {
            outbox.bump_locked(&mut inner);
        }
        Ok(inner.state_version)
    }

    pub(crate) fn prompt_next(
        &self,
        params: AgentPromptNextParams,
    ) -> Result<AgentPromptNextResult, GuardError> {
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        let mut store = self.lock_store();
        self.self_heal_read_locked(&params.pane_id, &mut store);
        let record = store.panes.get(&params.pane_id).cloned();
        let consumer = record
            .as_ref()
            .and_then(|record| record.active_consumer.clone());
        let consumer_live = Self::consumer_live(consumer.as_ref(), &entry);
        let known_session_files = record
            .as_ref()
            .map(|record| record.known_session_files.clone())
            .unwrap_or_default();
        let outbox = self.outbox_state_optional(&params.pane_id, record.as_ref());
        let mut inner = outbox.lock();
        let now = unix_now_ms();
        outbox
            .expire_due_leases_locked(&mut inner, now)
            .map_err(GuardError::persistence)?;
        let stale = inner.orphaned
            || !consumer_live
            || consumer.as_ref().is_none_or(|consumer| {
                consumer.consumer_id != params.consumer_id
                    || consumer.session_id != params.session_id
            });
        if stale {
            return Ok(next_empty(&inner, "consumer_stale"));
        }
        if inner.guard_active {
            return Ok(next_empty(&inner, "input_guard_active"));
        }
        if inner.items.values().any(|item| {
            item.status == PromptDeliveryStatus::Inflight && item.reservation_expires_at > now
        }) {
            return Ok(next_empty(&inner, "inflight_busy"));
        }
        let Some(queue_seq) = inner
            .items
            .values()
            .filter(|item| {
                item.status == PromptDeliveryStatus::Queued && item.eligible_after_ms <= now
            })
            .map(|item| item.queue_seq)
            .min()
        else {
            return Ok(next_empty(&inner, "empty"));
        };
        let mut item = inner
            .items
            .get(&queue_seq)
            .expect("selected queue item exists")
            .clone();
        item.remember_previous_session();
        item.status = PromptDeliveryStatus::Inflight;
        item.consumer_id = Some(params.consumer_id);
        item.session_id = Some(params.session_id);
        item.session_file = consumer.and_then(|consumer| consumer.session_file);
        item.inflight_since = now;
        item.reservation_expires_at = now.saturating_add(LEASE_MS);
        item.lease_generation = item.lease_generation.saturating_add(1);
        item.attempts = item.attempts.saturating_add(1);
        item.eligible_after_ms = 0;
        write_item(&inner.directory, &item).map_err(GuardError::persistence)?;
        let delivery = PromptOutboxDelivery {
            delivery_id: item.delivery_id.clone(),
            text: item.text.clone(),
            body_hash: item.body_hash.clone(),
            queue_seq: item.queue_seq,
            lease_generation: item.lease_generation,
            previous_session_files: item.previous_session_files.clone(),
            known_session_files,
        };
        inner.items.insert(queue_seq, item);
        outbox.bump_locked(&mut inner);
        Ok(AgentPromptNextResult {
            state_version: inner.state_version,
            item: Some(delivery),
            reason: None,
        })
    }

    pub(crate) fn prompt_ack(
        &self,
        params: AgentPromptAckParams,
    ) -> Result<AgentPromptAckResult, GuardError> {
        if params.entry_id.trim().is_empty() {
            return Err(GuardError::invalid("entry_id must not be empty"));
        }
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        let mut store = self.lock_store();
        self.self_heal_read_locked(&params.pane_id, &mut store);
        let empty = GuardRecord {
            pane_id: params.pane_id.clone(),
            terminal_id: entry.terminal_id.clone(),
            ..GuardRecord::default()
        };
        let record = store.panes.get(&params.pane_id).unwrap_or(&empty).clone();
        if let Some(tombstone) = record.persisted.get(&params.delivery_id) {
            if tombstone.body_hash != params.body_hash {
                return Err(delivery_conflict());
            }
            let outbox = self.outbox_state(&params.pane_id, &record);
            return Ok(AgentPromptAckResult {
                ok: true,
                status: PromptDeliveryStatus::Persisted,
                already_acknowledged: Some(true),
                state_version: outbox.snapshot().0,
            });
        }
        let outbox = self.outbox_state(&params.pane_id, &record);
        let mut inner = outbox.lock();
        let Some(original) = inner
            .items
            .values()
            .find(|item| item.delivery_id == params.delivery_id)
            .cloned()
        else {
            return Err(GuardError::new(
                "delivery_not_found",
                "delivery_id is not present in the pane prompt outbox",
            ));
        };
        if original.body_hash != params.body_hash {
            return Err(delivery_conflict());
        }
        if params.persisted {
            let Some(session_file) = params
                .session_file
                .as_ref()
                .filter(|session_file| !session_file.is_empty())
            else {
                return Err(GuardError::invalid(
                    "persisted acknowledgement requires a non-empty session_file",
                ));
            };
            if params.session_id.is_empty()
                || (!record.known_session_files.contains(session_file)
                    && original.session_file.as_ref() != Some(session_file)
                    && !original.previous_session_files.contains(session_file))
            {
                return Err(GuardError::invalid(
                    "persisted acknowledgement requires a non-empty session_id and a known session_file",
                ));
            }
            let tombstone = PersistedTombstone {
                body_hash: original.body_hash.clone(),
                status: PromptDeliveryStatus::Persisted,
                entry_id: params.entry_id,
                session_id: params.session_id,
                session_file: session_file.to_owned(),
                persisted_at: unix_now_ms(),
                queue_seq: original.queue_seq,
            };
            let mut candidate = store.clone();
            let candidate_record = candidate
                .panes
                .entry(params.pane_id.clone())
                .or_insert_with(|| record.clone());
            candidate_record
                .persisted
                .insert(params.delivery_id.clone(), tombstone);
            candidate_record.saved_state_version = inner.state_version.saturating_add(1);
            candidate_record.normalize();
            self.store
                .commit(&candidate)
                .map_err(GuardError::persistence)?;
            *store = candidate;
            if let Err(error) = remove_item(&inner.directory, &original) {
                tracing::warn!(pane_id = params.pane_id, delivery_id = params.delivery_id, %error, "persisted receipt committed but prompt outbox file removal failed");
            }
            inner.items.remove(&original.queue_seq);
            outbox.bump_locked(&mut inner);
            return Ok(AgentPromptAckResult {
                ok: true,
                status: PromptDeliveryStatus::Persisted,
                already_acknowledged: None,
                state_version: inner.state_version,
            });
        }

        let consumer = record.active_consumer.as_ref();
        if !Self::consumer_live(consumer, &entry)
            || consumer.is_none_or(|consumer| consumer.session_id != params.session_id)
            || params.consumer_id.as_ref().is_some_and(|consumer_id| {
                Some(consumer_id) != original.consumer_id.as_ref()
                    || consumer.is_none_or(|consumer| &consumer.consumer_id != consumer_id)
            })
            || params
                .lease_generation
                .is_some_and(|generation| generation != original.lease_generation)
        {
            return Err(GuardError::new(
                "consumer_stale",
                "the prompt consumer or lease generation is stale",
            ));
        }
        if original.status == PromptDeliveryStatus::InMemory
            && original.entry_id.as_deref() == Some(params.entry_id.as_str())
        {
            return Ok(AgentPromptAckResult {
                ok: true,
                status: PromptDeliveryStatus::InMemory,
                already_acknowledged: Some(true),
                state_version: inner.state_version,
            });
        }
        let mut item = original.clone();
        item.remember_previous_session();
        item.status = PromptDeliveryStatus::InMemory;
        item.session_id = Some(params.session_id);
        item.session_file = params.session_file;
        item.entry_id = Some(params.entry_id);
        item.inflight_since = 0;
        item.reservation_expires_at = 0;
        item.consecutive_unobserved = 0;
        item.eligible_after_ms = 0;
        write_item(&inner.directory, &item).map_err(GuardError::persistence)?;
        inner.items.insert(item.queue_seq, item);
        outbox.bump_locked(&mut inner);
        Ok(AgentPromptAckResult {
            ok: true,
            status: PromptDeliveryStatus::InMemory,
            already_acknowledged: None,
            state_version: inner.state_version,
        })
    }

    pub(crate) fn prompt_nack(
        &self,
        params: AgentPromptNackParams,
    ) -> Result<AgentPromptNackResult, GuardError> {
        if !params.release_reservation {
            return Err(GuardError::invalid("release_reservation must be true"));
        }
        self.entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        let store = self.lock_store();
        let record = store.panes.get(&params.pane_id).cloned();
        let outbox = self.outbox_state_optional(&params.pane_id, record.as_ref());
        drop(store);
        let mut inner = outbox.lock();
        let now = unix_now_ms();
        outbox
            .expire_due_leases_locked(&mut inner, now)
            .map_err(GuardError::persistence)?;
        let Some(original) = inner
            .items
            .values()
            .find(|item| item.delivery_id == params.delivery_id)
            .cloned()
        else {
            return Ok(AgentPromptNackResult {
                ok: true,
                ignored: Some(true),
                state_version: inner.state_version,
            });
        };
        if original.status != PromptDeliveryStatus::Inflight
            || original.consumer_id.as_deref() != Some(params.consumer_id.as_str())
            || original.reservation_expires_at <= now
        {
            return Ok(AgentPromptNackResult {
                ok: true,
                ignored: Some(true),
                state_version: inner.state_version,
            });
        }
        let mut item = original.clone();
        item.status = PromptDeliveryStatus::Queued;
        item.consumer_id = None;
        item.inflight_since = 0;
        item.reservation_expires_at = 0;
        if params.reason == "send_unobserved" {
            item.consecutive_unobserved = item.consecutive_unobserved.saturating_add(1);
            item.eligible_after_ms = if item.consecutive_unobserved >= 3 {
                now.saturating_add(60_000)
            } else {
                0
            };
        } else {
            item.eligible_after_ms = 0;
        }
        write_item(&inner.directory, &item).map_err(GuardError::persistence)?;
        inner.items.insert(item.queue_seq, item);
        outbox.bump_locked(&mut inner);
        Ok(AgentPromptNackResult {
            ok: true,
            ignored: None,
            state_version: inner.state_version,
        })
    }

    pub(crate) fn prompt_wait(
        &self,
        params: AgentPromptWaitParams,
    ) -> Result<AgentPromptWaitResult, GuardError> {
        self.entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        let outbox = {
            let mut store = self.lock_store();
            self.self_heal_read_locked(&params.pane_id, &mut store);
            let record = store.panes.get(&params.pane_id).cloned();
            self.outbox_state_optional(&params.pane_id, record.as_ref())
        };
        let (changed, guard_active, state_version) = outbox
            .wait(params.after_version, params.timeout_ms.min(30_000))
            .map_err(GuardError::persistence)?;
        Ok(AgentPromptWaitResult {
            changed,
            guard_active,
            state_version,
        })
    }

    /// Inline guard liveness for raw prompt/send paths, before Blocked/readiness.
    pub(crate) fn synthetic_input_blocked(&self, pane_id: &str) -> bool {
        let mut store = self.lock_store();
        self.self_heal_read_locked(pane_id, &mut store);
        store.panes.get(pane_id).is_some_and(|record| {
            record.state == InputGuardState::Active
                || record.state == InputGuardState::SuspendedDeadOwner
        })
    }

    pub(super) fn consumer_live(consumer: Option<&ActiveConsumer>, entry: &PaneGuardEntry) -> bool {
        consumer.is_some_and(|consumer| {
            consumer.terminal_id == entry.terminal_id
                && crate::platform::process_matches_start_token(
                    consumer.pid,
                    consumer.process_start_time,
                )
        })
    }
}

fn counts(inner: &OutboxStateInner) -> PromptOutboxCounts {
    let mut counts = PromptOutboxCounts::default();
    for item in inner.items.values() {
        match item.status {
            PromptDeliveryStatus::Queued => counts.queued = counts.queued.saturating_add(1),
            PromptDeliveryStatus::Inflight => counts.inflight = counts.inflight.saturating_add(1),
            PromptDeliveryStatus::InMemory => counts.in_memory = counts.in_memory.saturating_add(1),
            PromptDeliveryStatus::Persisted => {}
        }
    }
    counts
}

fn status_entry(item: &OutboxItem) -> PromptStatusEntry {
    PromptStatusEntry {
        delivery_id: item.delivery_id.clone(),
        status: item.status,
        queue_seq: item.queue_seq,
        attempts: item.attempts,
        body_hash: item.body_hash.clone(),
        session_id: item.session_id.clone(),
        session_file: item.session_file.clone(),
        entry_id: item.entry_id.clone(),
    }
}

fn next_empty(inner: &OutboxStateInner, reason: &str) -> AgentPromptNextResult {
    AgentPromptNextResult {
        state_version: inner.state_version,
        item: None,
        reason: Some(reason.to_owned()),
    }
}

fn delivery_conflict() -> GuardError {
    GuardError::new(
        "delivery_conflict",
        "delivery_id already identifies a prompt with a different body_hash",
    )
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::{
        api::schema::{
            AgentPromptParams, PaneInputGuardAcquireParams, PromptEnqueue, ResponseResult,
        },
        input_guard::{store::GuardStore, TestDirectory},
        outbox::item_path,
        pty::input_guard::{InputGuardBarriers, SyntheticInputGate},
    };

    struct Fixture {
        _directory: TestDirectory,
        hub: InputGuardHub,
        _gate: std::sync::Arc<SyntheticInputGate>,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = TestDirectory::new("prompt-outbox");
            let hub = InputGuardHub::new(GuardStore::new(directory.path().join("guards.json")));
            let gate = SyntheticInputGate::new(1);
            hub.register(
                "p_1".into(),
                "terminal".into(),
                gate.clone(),
                InputGuardBarriers::noop(),
                std::process::id(),
            );
            Self {
                _directory: directory,
                hub,
                _gate: gate,
            }
        }

        fn enqueue(&self, delivery_id: &str, text: &str) -> AgentPromptEnqueueResult {
            self.hub
                .prompt_enqueue(PromptEnqueue {
                    pane_id: "p_1".into(),
                    delivery_id: delivery_id.into(),
                    text: text.into(),
                    metadata: BTreeMap::from([("source".into(), "test".into())]),
                })
                .unwrap()
        }

        fn register(&self, consumer_id: &str, session_id: &str) -> u64 {
            self.hub
                .prompt_consumer_register(
                    AgentPromptConsumerRegisterParams {
                        pane_id: "p_1".into(),
                        consumer_id: consumer_id.into(),
                        pid: std::process::id(),
                        session_id: session_id.into(),
                        session_file: Some(format!("{session_id}.jsonl")),
                        previous_session_file: None,
                    },
                    Some(std::process::id()),
                )
                .unwrap()
        }

        fn next(&self, consumer_id: &str, session_id: &str) -> AgentPromptNextResult {
            self.hub
                .prompt_next(AgentPromptNextParams {
                    pane_id: "p_1".into(),
                    consumer_id: consumer_id.into(),
                    session_id: session_id.into(),
                })
                .unwrap()
        }

        fn ack(
            &self,
            delivery_id: &str,
            text: &str,
            persisted: bool,
            consumer_id: &str,
            session_id: &str,
            lease_generation: Option<u64>,
            entry_id: &str,
        ) -> Result<AgentPromptAckResult, GuardError> {
            self.hub.prompt_ack(AgentPromptAckParams {
                pane_id: "p_1".into(),
                delivery_id: delivery_id.into(),
                body_hash: body_hash(text),
                persisted,
                session_id: session_id.into(),
                session_file: Some(format!("{session_id}.jsonl")),
                entry_id: entry_id.into(),
                consumer_id: Some(consumer_id.into()),
                lease_generation,
            })
        }

        fn nack(
            &self,
            delivery_id: &str,
            consumer_id: &str,
            reason: &str,
        ) -> AgentPromptNackResult {
            self.hub
                .prompt_nack(AgentPromptNackParams {
                    pane_id: "p_1".into(),
                    delivery_id: delivery_id.into(),
                    consumer_id: consumer_id.into(),
                    reason: reason.into(),
                    release_reservation: true,
                })
                .unwrap()
        }

        fn close_guard(&self) {
            self.hub
                .acquire(
                    PaneInputGuardAcquireParams {
                        pane_id: "p_1".into(),
                        scope_key: "scope".into(),
                        question_id: "question".into(),
                        guard_id: "guard".into(),
                        owner_pid: std::process::id(),
                        question_token: Some("token".into()),
                    },
                    Some(std::process::id()),
                    false,
                )
                .unwrap();
        }
    }

    #[test]
    fn enqueue_is_durable_idempotent_and_precedes_guard() {
        let fixture = Fixture::new();
        fixture.close_guard();
        let first = fixture.enqueue("delivery", "hello");
        assert_eq!(first.queue_status, PromptDeliveryStatus::Queued);
        assert_eq!(first.queue_seq, 1);
        let second = fixture.enqueue("delivery", "hello");
        assert_eq!(second.queue_seq, first.queue_seq);
        assert_eq!(second.state_version, first.state_version);
        let conflict = fixture
            .hub
            .prompt_enqueue(PromptEnqueue {
                pane_id: "p_1".into(),
                delivery_id: "delivery".into(),
                text: "different".into(),
                metadata: BTreeMap::new(),
            })
            .unwrap_err();
        assert_eq!(conflict.code, "delivery_conflict");
    }

    #[test]
    fn enqueue_conflict_and_limits_do_not_create_files() {
        let fixture = Fixture::new();
        fixture.enqueue("delivery", "hello");
        let conflict = fixture
            .hub
            .prompt_enqueue(PromptEnqueue {
                pane_id: "p_1".into(),
                delivery_id: "delivery".into(),
                text: "different".into(),
                metadata: BTreeMap::new(),
            })
            .unwrap_err();
        assert_eq!(conflict.code, "delivery_conflict");
        let record = fixture.hub.lock_store().panes.get("p_1").cloned();
        let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
        {
            let mut inner = outbox.lock();
            for sequence in 2..=MAX_ITEMS as u64 {
                inner.items.insert(
                    sequence,
                    OutboxItem {
                        delivery_id: format!("filler-{sequence}"),
                        text: "x".into(),
                        target_pane_id: "p_1".into(),
                        queue_seq: sequence,
                        ..OutboxItem::default()
                    },
                );
            }
        }
        let full = fixture
            .hub
            .prompt_enqueue(PromptEnqueue {
                pane_id: "p_1".into(),
                delivery_id: "overflow".into(),
                text: "x".into(),
                metadata: BTreeMap::new(),
            })
            .unwrap_err();
        assert_eq!(full.code, "prompt_outbox_full");
        assert!(!inner_path(&fixture, 1001).exists());
    }

    #[test]
    fn text_byte_limit_rejects_before_creating_an_item() {
        let fixture = Fixture::new();
        let record = fixture.hub.lock_store().panes.get("p_1").cloned();
        let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
        outbox.lock().items.insert(
            1,
            OutboxItem {
                delivery_id: "large".into(),
                text: "x".repeat(MAX_TEXT_BYTES),
                target_pane_id: "p_1".into(),
                queue_seq: 1,
                ..OutboxItem::default()
            },
        );
        let error = fixture
            .hub
            .prompt_enqueue(PromptEnqueue {
                pane_id: "p_1".into(),
                delivery_id: "overflow".into(),
                text: "x".into(),
                metadata: BTreeMap::new(),
            })
            .unwrap_err();
        assert_eq!(error.code, "prompt_outbox_full");
        assert_eq!(outbox.lock().items.len(), 1);
    }

    #[test]
    fn in_memory_does_not_block_fifo_and_same_registration_does_not_reset() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.enqueue("two", "second");
        fixture.register("consumer", "session");
        let first = fixture.next("consumer", "session").item.unwrap();
        assert_eq!(first.delivery_id, "one");
        fixture
            .ack(
                "one",
                "first",
                false,
                "consumer",
                "session",
                Some(first.lease_generation),
                "entry-one",
            )
            .unwrap();
        let second = fixture.next("consumer", "session").item.unwrap();
        assert_eq!(second.delivery_id, "two");
        let before = fixture
            .hub
            .prompt_status(AgentPromptStatusParams {
                pane_id: Some("p_1".into()),
                delivery_id: Some("one".into()),
            })
            .unwrap();
        assert_eq!(before.counts.in_memory, 1);
        assert_eq!(before.entry.unwrap().status, PromptDeliveryStatus::InMemory);
        fixture.register("consumer", "session");
        let after = fixture
            .hub
            .prompt_status(AgentPromptStatusParams {
                pane_id: Some("p_1".into()),
                delivery_id: Some("one".into()),
            })
            .unwrap();
        assert_eq!(after.entry.unwrap().status, PromptDeliveryStatus::InMemory);
        assert_eq!(after.counts.in_memory, 1);
    }

    #[test]
    fn consumer_or_session_change_resets_only_in_memory() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.enqueue("two", "second");
        fixture.register("consumer-one", "session-one");
        let first = fixture.next("consumer-one", "session-one").item.unwrap();
        fixture
            .ack(
                "one",
                "first",
                false,
                "consumer-one",
                "session-one",
                Some(first.lease_generation),
                "entry-one",
            )
            .unwrap();
        let second = fixture.next("consumer-one", "session-one").item.unwrap();
        fixture.register("consumer-two", "session-one");
        assert_eq!(
            fixture
                .next("consumer-one", "session-one")
                .reason
                .as_deref(),
            Some("consumer_stale")
        );
        fixture.nack("two", "consumer-one", "busy");
        let redelivered = fixture.next("consumer-two", "session-one").item.unwrap();
        assert_eq!(redelivered.delivery_id, "one");
        assert!(redelivered
            .previous_session_files
            .contains(&"session-one.jsonl".into()));
        fixture
            .ack(
                "one",
                "first",
                false,
                "consumer-two",
                "session-one",
                Some(redelivered.lease_generation),
                "entry-one",
            )
            .unwrap();
        fixture.nack("two", "consumer-one", "busy");
        fixture.register("consumer-two", "session-two");
        let next = fixture.next("consumer-two", "session-two").item.unwrap();
        assert_eq!(next.delivery_id, "one");
        assert_eq!(second.delivery_id, "two");
    }

    #[test]
    fn expired_lease_preserves_fifo_and_fences_old_generation() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.enqueue("two", "second");
        fixture.register("consumer", "session");
        let first = fixture.next("consumer", "session").item.unwrap();
        assert_eq!(
            fixture.next("consumer", "session").reason.as_deref(),
            Some("inflight_busy")
        );
        let record = fixture.hub.lock_store().panes.get("p_1").cloned();
        let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
        outbox
            .lock()
            .items
            .get_mut(&first.queue_seq)
            .unwrap()
            .reservation_expires_at = 1;
        let redelivered = fixture.next("consumer", "session").item.unwrap();
        assert_eq!(redelivered.delivery_id, "one");
        assert!(redelivered.lease_generation > first.lease_generation);
        let stale = fixture
            .ack(
                "one",
                "first",
                false,
                "consumer",
                "session",
                Some(first.lease_generation),
                "entry",
            )
            .unwrap_err();
        assert_eq!(stale.code, "consumer_stale");
        let persisted = fixture
            .ack(
                "one",
                "first",
                true,
                "consumer",
                "session",
                Some(first.lease_generation),
                "entry",
            )
            .unwrap();
        assert_eq!(persisted.status, PromptDeliveryStatus::Persisted);
        assert_eq!(
            fixture
                .next("consumer", "session")
                .item
                .unwrap()
                .delivery_id,
            "two"
        );
    }

    #[test]
    fn persisted_ack_is_validated_idempotent_and_irreversible() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.register("consumer", "session");
        let item = fixture.next("consumer", "session").item.unwrap();
        let unknown_file = fixture.hub.prompt_ack(AgentPromptAckParams {
            pane_id: "p_1".into(),
            delivery_id: "one".into(),
            body_hash: body_hash("first"),
            persisted: true,
            session_id: "session".into(),
            session_file: Some("unknown.jsonl".into()),
            entry_id: "entry".into(),
            consumer_id: None,
            lease_generation: None,
        });
        assert_eq!(unknown_file.unwrap_err().code, "invalid_request");
        fixture
            .ack(
                "one",
                "first",
                true,
                "consumer",
                "session",
                Some(item.lease_generation),
                "entry",
            )
            .unwrap();
        let repeated = fixture
            .ack(
                "one",
                "first",
                false,
                "consumer",
                "session",
                Some(item.lease_generation),
                "entry",
            )
            .unwrap();
        assert_eq!(repeated.status, PromptDeliveryStatus::Persisted);
        assert_eq!(repeated.already_acknowledged, Some(true));
        let enqueued = fixture.enqueue("one", "first");
        assert_eq!(enqueued.queue_status, PromptDeliveryStatus::Persisted);
        assert_eq!(enqueued.queue_seq, item.queue_seq);
        assert!(!inner_path(&fixture, item.queue_seq).exists());
        assert_eq!(
            fixture
                .ack("missing", "missing", true, "consumer", "session", None, "entry")
                .unwrap_err()
                .code,
            "delivery_not_found"
        );
        assert_eq!(
            fixture
                .ack("one", "wrong", true, "consumer", "session", None, "entry")
                .unwrap_err()
                .code,
            "delivery_conflict"
        );
    }

    #[test]
    fn unobserved_backoff_does_not_block_other_items_or_increment_attempts() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.register("consumer", "session");
        for expected_attempts in 1..=3 {
            let item = fixture.next("consumer", "session").item.unwrap();
            assert_eq!(item.delivery_id, "one");
            fixture.nack("one", "consumer", "send_unobserved");
            let status = fixture
                .hub
                .prompt_status(AgentPromptStatusParams {
                    pane_id: Some("p_1".into()),
                    delivery_id: Some("one".into()),
                })
                .unwrap();
            assert_eq!(status.entry.unwrap().attempts, expected_attempts);
        }
        assert_eq!(
            fixture.next("consumer", "session").reason.as_deref(),
            Some("empty")
        );
        fixture.enqueue("two", "second");
        let second = fixture.next("consumer", "session").item.unwrap();
        assert_eq!(second.delivery_id, "two");
        fixture.nack("two", "consumer", "busy");
        let record = fixture.hub.lock_store().panes.get("p_1").cloned();
        let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
        let first_seq = first_queue_seq(&fixture);
        let inner = outbox.lock();
        assert_eq!(inner.items[&second.queue_seq].consecutive_unobserved, 0);
        assert!(inner.items[&first_seq].eligible_after_ms > unix_now_ms());
    }

    #[test]
    fn elapsed_backoff_wakes_wait_without_a_version_edge() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.register("consumer", "session");
        for _ in 0..3 {
            fixture.next("consumer", "session").item.unwrap();
            fixture.nack("one", "consumer", "send_unobserved");
        }
        let record = fixture.hub.lock_store().panes.get("p_1").cloned();
        let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
        let version = outbox.snapshot().0;
        outbox.lock().items.get_mut(&1).unwrap().eligible_after_ms = unix_now_ms() + 40;
        let started = std::time::Instant::now();
        let waited = fixture
            .hub
            .prompt_wait(AgentPromptWaitParams {
                pane_id: "p_1".into(),
                after_version: version,
                timeout_ms: 300,
            })
            .unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(30));
        assert!(!waited.changed);
        assert_eq!(waited.state_version, version);
        assert_eq!(
            fixture
                .next("consumer", "session")
                .item
                .unwrap()
                .delivery_id,
            "one"
        );
        let version = outbox.snapshot().0;
        let started = std::time::Instant::now();
        let waited = fixture
            .hub
            .prompt_wait(AgentPromptWaitParams {
                pane_id: "p_1".into(),
                after_version: version,
                timeout_ms: 40,
            })
            .unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(30));
        assert!(!waited.changed);
    }

    #[test]
    fn wait_cleans_expired_closed_guard_once_without_hot_loop() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.register("consumer", "session");
        let item = fixture.next("consumer", "session").item.unwrap();
        fixture.close_guard();
        let record = fixture.hub.lock_store().panes.get("p_1").cloned();
        let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
        outbox
            .lock()
            .items
            .get_mut(&item.queue_seq)
            .unwrap()
            .reservation_expires_at = 1;
        let version = outbox.snapshot().0;
        let first = fixture
            .hub
            .prompt_wait(AgentPromptWaitParams {
                pane_id: "p_1".into(),
                after_version: version,
                timeout_ms: 300,
            })
            .unwrap();
        assert!(first.changed);
        assert!(first.guard_active);
        let path = inner_path(&fixture, item.queue_seq);
        let contents = std::fs::read(&path).unwrap();
        for _ in 0..5 {
            let started = std::time::Instant::now();
            let waited = fixture
                .hub
                .prompt_wait(AgentPromptWaitParams {
                    pane_id: "p_1".into(),
                    after_version: first.state_version,
                    timeout_ms: 300,
                })
                .unwrap();
            let elapsed = started.elapsed();
            assert!(elapsed >= std::time::Duration::from_millis(250));
            assert!(elapsed <= std::time::Duration::from_millis(600));
            assert!(!waited.changed);
            assert_eq!(waited.state_version, first.state_version);
            assert_eq!(std::fs::read(&path).unwrap(), contents);
        }
    }

    #[test]
    fn item_transitions_do_not_rewrite_guard_index() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.register("consumer", "session");
        let before = std::fs::read(&fixture.hub.store.path).unwrap();
        fixture.next("consumer", "session").item.unwrap();
        assert_eq!(std::fs::read(&fixture.hub.store.path).unwrap(), before);
        fixture.nack("one", "consumer", "busy");
        assert_eq!(std::fs::read(&fixture.hub.store.path).unwrap(), before);
        let item = fixture.next("consumer", "session").item.unwrap();
        fixture
            .ack(
                "one",
                "first",
                false,
                "consumer",
                "session",
                Some(item.lease_generation),
                "entry",
            )
            .unwrap();
        assert_eq!(std::fs::read(&fixture.hub.store.path).unwrap(), before);
    }

    #[test]
    fn cold_rehydrate_returns_inflight_and_in_memory_to_queue() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.enqueue("two", "second");
        fixture.register("consumer", "session");
        let first = fixture.next("consumer", "session").item.unwrap();
        fixture
            .ack(
                "one",
                "first",
                false,
                "consumer",
                "session",
                Some(first.lease_generation),
                "entry",
            )
            .unwrap();
        fixture.next("consumer", "session").item.unwrap();
        let path = fixture.hub.store.path.clone();
        let hub = InputGuardHub::new(GuardStore::new(path));
        let gate = SyntheticInputGate::new(2);
        hub.register(
            "p_1".into(),
            "terminal".into(),
            gate,
            InputGuardBarriers::noop(),
            std::process::id(),
        );
        let next = hub
            .prompt_next(AgentPromptNextParams {
                pane_id: "p_1".into(),
                consumer_id: "consumer".into(),
                session_id: "session".into(),
            })
            .unwrap()
            .item
            .unwrap();
        assert_eq!(next.delivery_id, "one");
        assert!(next
            .previous_session_files
            .contains(&"session.jsonl".into()));
    }

    #[test]
    fn dead_or_foreign_terminal_consumer_is_not_structured() {
        let fixture = Fixture::new();
        fixture.enqueue("one", "first");
        fixture.register("consumer", "session");
        assert!(fixture.hub.status("p_1").unwrap().structured_consumer);
        fixture
            .hub
            .lock_store()
            .panes
            .get_mut("p_1")
            .unwrap()
            .active_consumer
            .as_mut()
            .unwrap()
            .terminal_id = "other".into();
        assert!(!fixture.hub.status("p_1").unwrap().structured_consumer);
        assert_eq!(
            fixture.next("consumer", "session").reason.as_deref(),
            Some("consumer_stale")
        );
    }

    #[test]
    fn raw_prompt_schema_is_backward_compatible() {
        let params: AgentPromptParams = serde_json::from_value(serde_json::json!({
            "target": "p_1", "text": "hello"
        }))
        .unwrap();
        assert_eq!(params.queue, None);
        assert_eq!(params.delivery_id, None);
        assert_eq!(params.metadata, None);
        assert_eq!(params.force, None);
        let queued: ResponseResult = serde_json::from_value(serde_json::json!({
            "type": "agent_prompted", "queue_status": "queued",
            "delivery_id": "delivery", "queue_seq": 1, "state_version": 10
        }))
        .unwrap();
        assert!(matches!(
            queued,
            ResponseResult::AgentPrompted {
                agent: None,
                queue_status: Some(PromptDeliveryStatus::Queued),
                queue_seq: Some(1),
                ..
            }
        ));
        assert_eq!(crate::protocol::PROTOCOL_VERSION, 22);
    }

    fn first_queue_seq(fixture: &Fixture) -> u64 {
        fixture
            .hub
            .prompt_status(AgentPromptStatusParams {
                pane_id: Some("p_1".into()),
                delivery_id: Some("one".into()),
            })
            .unwrap()
            .entry
            .unwrap()
            .queue_seq
    }

    fn inner_path(fixture: &Fixture, queue_seq: u64) -> std::path::PathBuf {
        let record = fixture.hub.lock_store().panes.get("p_1").cloned();
        let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
        let inner = outbox.lock();
        inner
            .items
            .get(&queue_seq)
            .map(|item| item_path(&inner.directory, item))
            .unwrap_or_else(|| inner.directory.join(format!("{queue_seq}-missing.json")))
    }
}
