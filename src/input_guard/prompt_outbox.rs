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
        let Some(mut item) = inner.items.get(&queue_seq).cloned() else {
            return Ok(next_empty(&inner, "empty"));
        };
        let session_file = consumer.and_then(|consumer| consumer.session_file);
        if item.session_file != session_file {
            item.remember_previous_session();
        }
        item.status = PromptDeliveryStatus::Inflight;
        item.consumer_id = Some(params.consumer_id);
        item.session_id = Some(params.session_id);
        item.session_file = session_file;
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
        let issued_to_active_consumer = consumer.is_some_and(|consumer| {
            Some(&consumer.consumer_id) == original.consumer_id.as_ref()
                && Some(&consumer.session_id) == original.session_id.as_ref()
        });
        if !Self::consumer_live(consumer, &entry)
            || consumer.is_none_or(|consumer| consumer.session_id != params.session_id)
            || !issued_to_active_consumer
            || !matches!(
                original.status,
                PromptDeliveryStatus::Inflight | PromptDeliveryStatus::InMemory
            )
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
        if item.session_file != params.session_file {
            item.remember_previous_session();
        }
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
mod tests;
