mod liveness;
mod prompt_outbox;
pub(crate) mod store;

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

use crate::{
    api::schema::{
        InputGuardAcquireResult, InputGuardDetachReason, InputGuardDetachResult,
        InputGuardReleaseResult, InputGuardState, InputGuardStatus, InputGuardSummary,
        PaneInputGuardAcquireParams, PaneInputGuardClearParams, PaneInputGuardDetachParams,
        PaneInputGuardReleaseParams,
    },
    pty::input_guard::{InputGuardBarriers, SyntheticInputGate},
};

use crate::outbox::{unix_now_ms, OutboxState};
use store::{GuardRecord, GuardStore, GuardStoreInner, ReleasedTombstone};

#[cfg(not(test))]
pub(crate) const GUARD_LIVENESS_SWEEP_INTERVAL: std::time::Duration =
    std::time::Duration::from_secs(2);
#[cfg(not(unix))]
const WRITER_BARRIER_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(150);

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GuardError {
    pub code: &'static str,
    pub message: String,
}

impl GuardError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invalid(message: impl Into<String>) -> Self {
        Self::new("invalid_request", message)
    }

    fn persistence(error: std::io::Error) -> Self {
        Self::new(
            "input_guard_persistence_error",
            format!("failed to commit input guard state: {error}"),
        )
    }
}

#[derive(Clone)]
struct PaneGuardEntry {
    terminal_id: String,
    gate: Arc<SyntheticInputGate>,
    barriers: InputGuardBarriers,
    shell_pid: u32,
}

/// Serializes guard transitions on connection threads. The runtime registry is
/// looked up without `guard_store`; all durable and gate mutations are ordered
/// under `guard_store`, with `gate.inner` always innermost.
pub(crate) struct InputGuardHub {
    store: GuardStore,
    guard_store: Mutex<GuardStoreInner>,
    registry: Mutex<HashMap<String, PaneGuardEntry>>,
    outbox: Mutex<HashMap<String, Arc<OutboxState>>>,
}

impl InputGuardHub {
    pub(crate) fn from_session_data_dir() -> Arc<Self> {
        Arc::new(Self::new(GuardStore::at_session_data_dir()))
    }

    #[cfg(test)]
    pub(crate) fn ephemeral() -> Arc<Self> {
        Arc::new(Self::new(GuardStore::new(std::env::temp_dir().join(
            format!("herdr-input-guard-test-{}/guards.json", std::process::id()),
        ))))
    }

    fn new(store: GuardStore) -> Self {
        let mut guard_store = store.load();
        let outbox_root = store
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new(""))
            .join("outbox");
        let mut pane_ids: std::collections::BTreeSet<String> =
            guard_store.panes.keys().cloned().collect();
        if let Ok(entries) = std::fs::read_dir(&outbox_root) {
            for entry in entries.flatten() {
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    if let Some(pane_id) = entry.file_name().to_str() {
                        pane_ids.insert(pane_id.to_owned());
                    }
                }
            }
        }
        let mut outbox = HashMap::new();
        for pane_id in pane_ids {
            let empty = GuardRecord {
                pane_id: pane_id.clone(),
                ..GuardRecord::default()
            };
            let record = guard_store.panes.get(&pane_id).unwrap_or(&empty);
            let state = OutboxState::load(
                &pane_id,
                record.saved_state_version,
                record.state != InputGuardState::Released,
                record.next_queue_seq,
                &record.persisted,
                &outbox_root,
                true,
            );
            let next_queue_seq = state.lock().next_queue_seq;
            if let Some(record) = guard_store.panes.get_mut(&pane_id) {
                record.next_queue_seq = next_queue_seq;
            }
            outbox.insert(pane_id, Arc::new(state));
        }
        Self {
            store,
            guard_store: Mutex::new(guard_store),
            registry: Mutex::new(HashMap::new()),
            outbox: Mutex::new(outbox),
        }
    }

    #[cfg(not(test))]
    pub(crate) fn spawn_sweep(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        if let Err(error) =
            crate::thread_spawn::spawn_named("herdr-input-guard-sweep", move || loop {
                std::thread::sleep(GUARD_LIVENESS_SWEEP_INTERVAL);
                let Some(hub) = weak.upgrade() else {
                    break;
                };
                hub.sweep_once();
            })
        {
            tracing::warn!(%error, "failed to start input guard liveness sweep");
        }
    }

    pub(crate) fn register(
        &self,
        pane_id: String,
        terminal_id: String,
        gate: Arc<SyntheticInputGate>,
        barriers: InputGuardBarriers,
        shell_pid: u32,
    ) {
        {
            let mut registry = self.lock_registry();
            registry.insert(
                pane_id.clone(),
                PaneGuardEntry {
                    terminal_id: terminal_id.clone(),
                    gate,
                    barriers,
                    shell_pid,
                },
            );
        }
        let entry = match self.entry(&pane_id) {
            Some(entry) => entry,
            None => return,
        };
        let mut store = self.lock_store();
        let mut candidate = None;
        let mut active = false;
        if let Some(record) = store.panes.get(&pane_id) {
            match record.state {
                InputGuardState::Released => {}
                InputGuardState::Active | InputGuardState::SuspendedDeadOwner => {
                    active = true;
                    let live_handoff_owner = record.terminal_id == terminal_id
                        && record.state == InputGuardState::Active
                        && liveness::owner_alive(record);
                    if !live_handoff_owner && record.state != InputGuardState::SuspendedDeadOwner {
                        let mut next = store.clone();
                        if let Some(record) = next.panes.get_mut(&pane_id) {
                            record.state = InputGuardState::SuspendedDeadOwner;
                        }
                        candidate = Some(next);
                    }
                }
            }
        }
        if let Some(candidate) = candidate.as_mut() {
            self.bump_saved_version(&pane_id, candidate);
        }
        if let Some(candidate) = candidate {
            if let Err(error) = self.store.commit(&candidate) {
                tracing::warn!(pane_id, %error, "failed to persist rehydrated input guard state");
            }
            *store = candidate;
        }
        let record = store.panes.get(&pane_id).cloned();
        let empty = GuardRecord {
            pane_id: pane_id.clone(),
            ..GuardRecord::default()
        };
        let outbox = self.outbox_state_at_registration(&pane_id, record.as_ref().unwrap_or(&empty));
        if let Some(record) = record {
            let recovery_blocked = active
                && record.state == InputGuardState::Active
                && record.terminal_id == terminal_id
                && liveness::owner_alive(&record);
            Self::apply_record_to_gate(&entry, &record, active, recovery_blocked);
            if active {
                entry.barriers.activate(&record.guard_id, record.epoch);
            } else {
                entry.barriers.deactivate(&record.guard_id, record.epoch);
            }
            outbox.set_orphaned(false);
            outbox.set_guard_active(active);
        } else {
            outbox.set_orphaned(false);
        }
    }

    pub(crate) fn unregister_terminal(&self, terminal_id: &str, handoff: bool) {
        let pane_id = self
            .lock_registry()
            .iter()
            .find(|(_, entry)| entry.terminal_id == terminal_id)
            .map(|(pane_id, _)| pane_id.clone());
        if let Some(pane_id) = pane_id {
            self.unregister(&pane_id, handoff);
        }
    }

    /// Removes a runtime after pane exit. Live handoff keeps records untouched
    /// so the replacement process can re-arm them before accepting RPC.
    pub(crate) fn unregister(&self, pane_id: &str, handoff: bool) {
        self.lock_registry().remove(pane_id);
        if handoff {
            return;
        }
        if let Some(outbox) = self.lock_outbox().get(pane_id).cloned() {
            outbox.set_orphaned(true);
        }
        let mut store = self.lock_store();
        let Some(record) = store.panes.get(pane_id) else {
            return;
        };
        if record.state == InputGuardState::Released {
            return;
        }
        let mut candidate = store.clone();
        if let Some(record) = candidate.panes.get_mut(pane_id) {
            record.state = InputGuardState::Released;
            record.active_questions.clear();
            record.question_tokens.clear();
        }
        if let Err(error) = self.store.commit(&candidate) {
            tracing::warn!(pane_id, %error, "failed to persist released guard for exited pane");
            return;
        }
        *store = candidate;
        if let Some(outbox) = self.lock_outbox().get(pane_id).cloned() {
            outbox.guard_changed(false);
        }
    }

    pub(crate) fn status(&self, pane_id: &str) -> Result<InputGuardStatus, GuardError> {
        let entry = self
            .entry(pane_id)
            .ok_or_else(|| Self::capability_unavailable(pane_id))?;
        let mut store = self.lock_store();
        self.self_heal_read_locked(pane_id, &mut store);
        let record = store.panes.get(pane_id);
        let structured_consumer = record
            .is_some_and(|record| Self::consumer_live(record.active_consumer.as_ref(), &entry));
        let outbox = self.outbox_state_optional(pane_id, record);
        let inner = outbox.lock();
        let state_version = inner.state_version;
        let outbox_queued_count = inner
            .items
            .values()
            .filter(|item| item.status == crate::api::schema::PromptDeliveryStatus::Queued)
            .count()
            .try_into()
            .unwrap_or(u32::MAX);
        let guard = record.and_then(|record| {
            (record.state != InputGuardState::Released).then(|| Self::summary(record))
        });
        Ok(InputGuardStatus {
            supported: true,
            state_version,
            guard,
            outbox_queued_count,
            structured_consumer,
        })
    }

    pub(crate) fn acquire(
        &self,
        params: PaneInputGuardAcquireParams,
        peer_pid: Option<u32>,
        _adopt: bool,
    ) -> Result<InputGuardAcquireResult, GuardError> {
        Self::validate_acquire(&params)?;
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        let caller_start = self.validate_caller(&entry, params.owner_pid, peer_pid)?;
        let mut store = self.lock_store();
        if let Some(record) = store.panes.get(&params.pane_id) {
            if let Some(tombstone) = record.tombstone(&params.question_id) {
                return Ok(InputGuardAcquireResult {
                    guard_id: tombstone.guard_id.clone(),
                    epoch: record.epoch,
                    state: InputGuardState::Released,
                    already_released: true,
                    adopted: None,
                    barrier_confirmed: false,
                    question_token: None,
                });
            }
        }

        let previous = store.panes.get(&params.pane_id).cloned();
        let old_owner_alive = previous.as_ref().is_some_and(|record| {
            record.state != InputGuardState::Released && liveness::owner_alive(record)
        });
        let old_active = previous
            .as_ref()
            .is_some_and(|record| record.state == InputGuardState::Active && old_owner_alive);
        if let Some(record) = previous.as_ref() {
            if old_owner_alive && record.terminal_id != entry.terminal_id {
                return Err(GuardError::new(
                    "input_guard_owner_alive",
                    "the input guard is owned by a live process from another terminal",
                ));
            }
            if old_active && record.owner_pid != params.owner_pid {
                return Err(GuardError::new(
                    "input_guard_owner_alive",
                    "the input guard is owned by another live pane process",
                ));
            }
            if old_active && record.scope_key != params.scope_key {
                return Err(GuardError::new(
                    "input_guard_conflict",
                    "a live input guard already protects a different scope_key",
                ));
            }
        }

        let mut candidate = store.clone();
        let record = candidate
            .panes
            .entry(params.pane_id.clone())
            .or_insert_with(|| GuardRecord {
                pane_id: params.pane_id.clone(),
                terminal_id: entry.terminal_id.clone(),
                next_epoch: 1,
                ..GuardRecord::default()
            });
        let adopted = previous
            .as_ref()
            .is_some_and(|record| record.state != InputGuardState::Released && !old_active);
        let new_owner = previous
            .as_ref()
            .is_none_or(|record| record.state == InputGuardState::Released);
        let mut changed = false;
        if new_owner || adopted {
            if new_owner {
                record.active_questions.clear();
                record.question_tokens.clear();
            }
            record.epoch = record.next_epoch.max(record.epoch.saturating_add(1));
            record.next_epoch = record.epoch.saturating_add(1);
            record.owner_pid = params.owner_pid;
            record.owner_start_time = caller_start;
            record.terminal_id = entry.terminal_id.clone();
            record.scope_key = params.scope_key.clone();
            record.guard_id = params.guard_id.clone();
            changed = true;
        } else {
            let token_changed = params.question_token.as_ref().is_some_and(|token| {
                record.question_tokens.get(&params.question_id) != Some(token)
            });
            changed |= record.active_questions.insert(params.question_id.clone()) || token_changed;
        }
        record.active_questions.insert(params.question_id.clone());
        if let Some(token) = params.question_token.as_ref() {
            record
                .question_tokens
                .insert(params.question_id.clone(), token.clone());
        }
        record.state = InputGuardState::Active;
        record.normalize();
        if changed {
            self.bump_saved_version(&params.pane_id, &mut candidate);
            self.store
                .commit(&candidate)
                .map_err(GuardError::persistence)?;
            *store = candidate;
        }
        let record = store
            .panes
            .get(&params.pane_id)
            .expect("guard record inserted above")
            .clone();
        Self::apply_record_to_gate(&entry, &record, true, true);
        entry.barriers.activate(&record.guard_id, record.epoch);
        let outbox = self.outbox_state(&params.pane_id, &record);
        if changed {
            outbox.guard_changed(true);
        } else {
            outbox.set_guard_active(true);
        }
        drop(store);
        let barrier_confirmed = self.confirm_writer_barrier(&entry);
        Ok(InputGuardAcquireResult {
            guard_id: record.guard_id,
            epoch: record.epoch,
            state: InputGuardState::Active,
            already_released: false,
            adopted: adopted.then_some(true),
            barrier_confirmed,
            question_token: params.question_token,
        })
    }

    pub(crate) fn release(
        &self,
        params: PaneInputGuardReleaseParams,
        peer_pid: Option<u32>,
    ) -> Result<InputGuardReleaseResult, GuardError> {
        Self::validate_release(&params)?;
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        // The local CLI uses owner_pid = 0 for its explicit operator path. It
        // may reconcile only a dead owner; live foreign guards still require clear.
        let operator = params.owner_pid == 0;
        if operator {
            Self::validate_operator_caller(&entry, peer_pid)?;
        } else {
            self.validate_caller(&entry, params.owner_pid, peer_pid)?;
        }
        let store = self.lock_store();
        let previous = store.panes.get(&params.pane_id).cloned();
        if let Some(record) = previous.as_ref() {
            if record.state != InputGuardState::Released
                && params
                    .guard_id
                    .as_ref()
                    .is_some_and(|guard_id| guard_id != &record.guard_id)
            {
                return Err(GuardError::new(
                    "input_guard_stale",
                    "guard_id does not match the active guard",
                ));
            }
        }
        let question_is_active = params.question_id.as_ref().is_some_and(|question_id| {
            previous.as_ref().is_some_and(|record| {
                record.state != InputGuardState::Released
                    && record.active_questions.contains(question_id)
            })
        });

        if params.question_id.is_some() && !question_is_active {
            return self.release_intent_locked(&entry, params, previous, store);
        }
        let Some(previous) = previous else {
            return Err(GuardError::new(
                "input_guard_stale",
                "no active input guard exists for release",
            ));
        };
        let owner_alive = previous.state == InputGuardState::Active
            && previous.terminal_id == entry.terminal_id
            && liveness::owner_alive(&previous);
        let same_owner = previous.owner_pid == params.owner_pid;
        if owner_alive && params.question_id.is_none() {
            return Err(GuardError::invalid(
                "question_id: null is only allowed when the recorded owner is dead",
            ));
        }
        if owner_alive && !same_owner {
            return Err(GuardError::new(
                "input_guard_owner_alive",
                "the input guard is owned by another live pane process",
            ));
        }
        if !params.reconcile_stale.unwrap_or(false) && !owner_alive && !same_owner {
            return Err(GuardError::new(
                "input_guard_stale",
                "the recorded owner is dead; retry with reconcile_stale",
            ));
        }
        if owner_alive && same_owner {
            if let (Some(question_id), Some(token)) =
                (params.question_id.as_ref(), params.question_token.as_ref())
            {
                if previous
                    .question_tokens
                    .get(question_id)
                    .is_some_and(|recorded| recorded != token)
                {
                    return Err(GuardError::new(
                        "input_guard_stale",
                        "question_token mismatch: a newer acquire generation exists for this question_id",
                    ));
                }
            }
        }
        let remove_all = params.question_id.is_none();
        let removed: Vec<String> = if remove_all {
            previous.active_questions.iter().cloned().collect()
        } else {
            params.question_id.iter().cloned().collect()
        };
        self.commit_release_locked(entry, previous, removed, store)
    }

    fn release_intent_locked(
        &self,
        entry: &PaneGuardEntry,
        params: PaneInputGuardReleaseParams,
        previous: Option<GuardRecord>,
        mut store: MutexGuard<'_, GuardStoreInner>,
    ) -> Result<InputGuardReleaseResult, GuardError> {
        let question_id = params
            .question_id
            .as_ref()
            .expect("release intent requires question id");
        if let Some(record) = previous.as_ref() {
            let owner_alive = record.state == InputGuardState::Active
                && record.terminal_id == entry.terminal_id
                && liveness::owner_alive(record);
            if owner_alive
                && !record.active_questions.is_empty()
                && record.owner_pid != params.owner_pid
            {
                return Err(GuardError::new(
                    "input_guard_owner_alive",
                    "a different live owner has active questions",
                ));
            }
            if let Some(tombstone) = record.tombstone(question_id) {
                let still_active = !record.active_questions.is_empty();
                return Ok(InputGuardReleaseResult {
                    released: true,
                    guard_still_active: Some(still_active),
                    state: if still_active {
                        record.state
                    } else {
                        InputGuardState::Released
                    },
                    guard_id: Some(tombstone.guard_id.clone()),
                    already_released: Some(true),
                });
            }
        }
        let mut candidate = store.clone();
        let record = candidate
            .panes
            .entry(params.pane_id.clone())
            .or_insert_with(|| GuardRecord {
                pane_id: params.pane_id.clone(),
                terminal_id: entry.terminal_id.clone(),
                owner_pid: params.owner_pid,
                owner_start_time: liveness::owner_start_time(params.owner_pid).unwrap_or(0),
                guard_id: params.guard_id.clone().unwrap_or_default(),
                next_epoch: 1,
                ..GuardRecord::default()
            });
        let guard_id = params
            .guard_id
            .clone()
            .unwrap_or_else(|| record.guard_id.clone());
        record.released_tombstones.push(ReleasedTombstone {
            question_id: question_id.clone(),
            guard_id: guard_id.clone(),
            owner_pid: params.owner_pid,
            question_token: params.question_token.clone(),
            released_at_ms: unix_now_ms(),
        });
        record.question_tokens.remove(question_id);
        let still_active = !record.active_questions.is_empty();
        record.state = if still_active {
            if record.state == InputGuardState::SuspendedDeadOwner {
                InputGuardState::SuspendedDeadOwner
            } else {
                InputGuardState::Active
            }
        } else {
            InputGuardState::Released
        };
        record.normalize();
        self.bump_saved_version(&params.pane_id, &mut candidate);
        self.store
            .commit(&candidate)
            .map_err(GuardError::persistence)?;
        *store = candidate;
        let record = store
            .panes
            .get(&params.pane_id)
            .expect("release intent inserted record")
            .clone();
        if !still_active {
            Self::apply_record_to_gate(entry, &record, false, false);
            entry.barriers.deactivate(&record.guard_id, record.epoch);
        }
        self.outbox_state(&params.pane_id, &record)
            .guard_changed(still_active);
        Ok(InputGuardReleaseResult {
            released: true,
            guard_still_active: Some(still_active),
            state: record.state,
            guard_id: Some(guard_id),
            already_released: Some(false),
        })
    }

    fn commit_release_locked(
        &self,
        entry: PaneGuardEntry,
        previous: GuardRecord,
        removed: Vec<String>,
        mut store: MutexGuard<'_, GuardStoreInner>,
    ) -> Result<InputGuardReleaseResult, GuardError> {
        let pane_id = previous.pane_id.clone();
        let mut candidate = store.clone();
        let record = candidate
            .panes
            .get_mut(&pane_id)
            .expect("previous guard record exists");
        for question_id in &removed {
            record.active_questions.remove(question_id);
            let token = record.question_tokens.remove(question_id);
            record.released_tombstones.push(ReleasedTombstone {
                question_id: question_id.clone(),
                guard_id: record.guard_id.clone(),
                owner_pid: record.owner_pid,
                question_token: token,
                released_at_ms: unix_now_ms(),
            });
        }
        let still_active = !record.active_questions.is_empty();
        record.state = if still_active {
            if previous.state == InputGuardState::SuspendedDeadOwner {
                InputGuardState::SuspendedDeadOwner
            } else {
                InputGuardState::Active
            }
        } else {
            InputGuardState::Released
        };
        record.normalize();
        self.bump_saved_version(&pane_id, &mut candidate);
        self.store
            .commit(&candidate)
            .map_err(GuardError::persistence)?;
        *store = candidate;
        let record = store.panes.get(&pane_id).expect("released record").clone();
        if !still_active {
            Self::apply_record_to_gate(&entry, &record, false, false);
            entry.barriers.deactivate(&record.guard_id, record.epoch);
        }
        self.outbox_state(&pane_id, &record)
            .guard_changed(still_active);
        Ok(InputGuardReleaseResult {
            released: true,
            guard_still_active: Some(still_active),
            state: record.state,
            guard_id: Some(record.guard_id),
            already_released: None,
        })
    }

    pub(crate) fn detach(
        &self,
        params: PaneInputGuardDetachParams,
        peer_pid: Option<u32>,
    ) -> Result<InputGuardDetachResult, GuardError> {
        if let Some(guard_id) = params.guard_id.as_ref() {
            Self::validate_identifier("guard_id", guard_id, 128)?;
        }
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        if let Some(owner_pid) = params.owner_pid {
            self.validate_caller(&entry, owner_pid, peer_pid)?;
        }
        let mut store = self.lock_store();
        if let Some(record) = store.panes.get(&params.pane_id) {
            if record.state != InputGuardState::Released
                && params
                    .guard_id
                    .as_ref()
                    .is_some_and(|guard_id| guard_id != &record.guard_id)
            {
                return Err(GuardError::new(
                    "input_guard_stale",
                    "guard_id does not match the active guard",
                ));
            }
        }
        match params.reason {
            InputGuardDetachReason::SessionTeardown => {
                if store.panes.contains_key(&params.pane_id) {
                    let mut candidate = store.clone();
                    if let Some(record) = candidate.panes.get_mut(&params.pane_id) {
                        record.last_detach = Some(unix_now_ms());
                    }
                    if let Err(error) = self.store.commit(&candidate) {
                        tracing::warn!(pane_id = params.pane_id, %error, "failed to persist input guard detach marker");
                    } else {
                        *store = candidate;
                    }
                }
            }
            InputGuardDetachReason::ProcessExit => {
                self.self_heal_read_locked(&params.pane_id, &mut store);
            }
        }
        let state = store
            .panes
            .get(&params.pane_id)
            .map(|record| record.state)
            .unwrap_or(InputGuardState::Released);
        Ok(InputGuardDetachResult {
            state,
            closed_gate: entry.gate.snapshot().closed,
        })
    }

    pub(crate) fn clear(
        &self,
        params: PaneInputGuardClearParams,
        peer_pid: Option<u32>,
    ) -> Result<InputGuardReleaseResult, GuardError> {
        if params.audit_reason.trim().is_empty() {
            return Err(GuardError::invalid("audit_reason must not be empty"));
        }
        let entry = self
            .entry(&params.pane_id)
            .ok_or_else(|| Self::capability_unavailable(&params.pane_id))?;
        Self::validate_operator_caller(&entry, peer_pid)?;
        tracing::warn!(
            pane_id = params.pane_id,
            reason = params.audit_reason,
            "operator forcibly cleared input guard"
        );
        let store = self.lock_store();
        let previous = store.panes.get(&params.pane_id).cloned();
        let removed = previous
            .as_ref()
            .map(|record| record.active_questions.iter().cloned().collect())
            .unwrap_or_default();
        if let Some(previous) = previous {
            return self.commit_release_locked(entry, previous, removed, store);
        }
        drop(store);
        Ok(InputGuardReleaseResult {
            released: true,
            guard_still_active: Some(false),
            state: InputGuardState::Released,
            guard_id: None,
            already_released: None,
        })
    }

    pub(crate) fn recovery_blocked_pane(&self, pane_id: &str) -> bool {
        let mut store = self.lock_store();
        self.self_heal_read_locked(pane_id, &mut store);
        store.panes.get(pane_id).is_some_and(|record| {
            record.state == InputGuardState::Active && liveness::owner_alive(record)
        })
    }

    pub(crate) fn sweep_once(&self) {
        let pane_ids: Vec<String> = {
            let store = self.lock_store();
            store
                .panes
                .iter()
                .filter(|(_, record)| record.state == InputGuardState::Active)
                .map(|(pane_id, _)| pane_id.clone())
                .collect()
        };
        for pane_id in pane_ids {
            let mut store = self.lock_store();
            self.self_heal_read_locked(&pane_id, &mut store);
        }
    }

    fn self_heal_read_locked(&self, pane_id: &str, store: &mut GuardStoreInner) {
        let Some(record) = store.panes.get(pane_id) else {
            return;
        };
        if record.state != InputGuardState::Active || liveness::owner_alive(record) {
            return;
        }
        let mut candidate = store.clone();
        if let Some(record) = candidate.panes.get_mut(pane_id) {
            record.state = InputGuardState::SuspendedDeadOwner;
        }
        self.bump_saved_version(pane_id, &mut candidate);
        if let Err(error) = self.store.commit(&candidate) {
            tracing::warn!(pane_id, %error, "best-effort input guard liveness commit failed");
        }
        *store = candidate;
        let record = store
            .panes
            .get(pane_id)
            .expect("self-healed record")
            .clone();
        if let Some(entry) = self.entry(pane_id) {
            Self::apply_record_to_gate(&entry, &record, true, false);
            entry.barriers.activate(&record.guard_id, record.epoch);
        }
        self.outbox_state(pane_id, &record).guard_changed(true);
    }

    fn apply_record_to_gate(
        entry: &PaneGuardEntry,
        record: &GuardRecord,
        closed: bool,
        recovery_blocked: bool,
    ) {
        entry.gate.update(|inner| {
            inner.closed = closed;
            inner.recovery_blocked = recovery_blocked;
            inner.scope_key = record.scope_key.clone();
            inner.guard_id = record.guard_id.clone();
            inner.epoch = record.epoch;
            inner.owner_pid = record.owner_pid;
            inner.owner_start_time = record.owner_start_time;
            inner.active_questions = record.active_questions.clone();
        });
    }

    fn validate_operator_caller(
        entry: &PaneGuardEntry,
        peer_pid: Option<u32>,
    ) -> Result<(), GuardError> {
        let Some(peer_pid) = peer_pid else {
            // Platforms without peer credentials retain the local-socket trust boundary.
            return Ok(());
        };
        let peer_start_time = liveness::owner_start_time(peer_pid).unwrap_or(0);
        if liveness::pid_in_pane(entry.shell_pid, peer_pid, peer_start_time) {
            return Err(GuardError::new(
                "input_guard_forbidden",
                "caller runs inside the guarded pane; run the operator command from another terminal",
            ));
        }
        Ok(())
    }

    fn validate_caller(
        &self,
        entry: &PaneGuardEntry,
        owner_pid: u32,
        peer_pid: Option<u32>,
    ) -> Result<u64, GuardError> {
        if peer_pid.is_some_and(|peer_pid| peer_pid != owner_pid) {
            return Err(GuardError::new(
                "input_guard_owner_mismatch",
                "socket peer pid does not match owner_pid",
            ));
        }
        let start_time = liveness::owner_start_time(owner_pid).ok_or_else(|| {
            GuardError::new(
                "input_guard_dead_owner",
                "owner_pid is not a live process with a readable OS start token",
            )
        })?;
        if !liveness::pid_in_pane(entry.shell_pid, owner_pid, start_time) {
            return Err(GuardError::new(
                "input_guard_owner_not_pane_process",
                "owner_pid does not belong to the target pane process group",
            ));
        }
        Ok(start_time)
    }

    fn validate_acquire(params: &PaneInputGuardAcquireParams) -> Result<(), GuardError> {
        Self::validate_identifier("guard_id", &params.guard_id, 128)?;
        if let Some(token) = params.question_token.as_ref() {
            Self::validate_identifier("question_token", token, 64)?;
        }
        if params.scope_key.is_empty() || params.question_id.is_empty() {
            return Err(GuardError::invalid(
                "scope_key and question_id must not be empty",
            ));
        }
        Ok(())
    }

    fn validate_release(params: &PaneInputGuardReleaseParams) -> Result<(), GuardError> {
        if params.question_id.is_none() && !params.reconcile_stale.unwrap_or(false) {
            return Err(GuardError::invalid(
                "question_id: null requires reconcile_stale: true",
            ));
        }
        if let Some(guard_id) = params.guard_id.as_ref() {
            Self::validate_identifier("guard_id", guard_id, 128)?;
        }
        if let Some(token) = params.question_token.as_ref() {
            Self::validate_identifier("question_token", token, 64)?;
        }
        Ok(())
    }

    fn validate_identifier(name: &str, value: &str, max: usize) -> Result<(), GuardError> {
        if value.is_empty()
            || value.len() > max
            || !value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(GuardError::invalid(format!(
                "{name} must contain 1..={max} ASCII alphanumeric, '_' or '-' characters"
            )));
        }
        Ok(())
    }

    fn summary(record: &GuardRecord) -> InputGuardSummary {
        InputGuardSummary {
            guard_id: record.guard_id.clone(),
            epoch: record.epoch,
            scope_key: record.scope_key.clone(),
            active_questions: record.active_questions.iter().cloned().collect(),
            active_question_count: record.active_questions.len(),
            state: record.state,
            owner_pid: record.owner_pid,
            owner_start_time: record.owner_start_time,
        }
    }

    fn bump_saved_version(&self, pane_id: &str, candidate: &mut GuardStoreInner) {
        let version = self
            .lock_outbox()
            .get(pane_id)
            .map(|outbox| outbox.snapshot().0)
            .unwrap_or_else(unix_now_ms)
            .saturating_add(1);
        if let Some(record) = candidate.panes.get_mut(pane_id) {
            record.saved_state_version = version;
        }
    }

    fn outbox_state(&self, pane_id: &str, record: &GuardRecord) -> Arc<OutboxState> {
        self.outbox_state_optional(pane_id, Some(record))
    }

    fn outbox_state_at_registration(
        &self,
        pane_id: &str,
        record: &GuardRecord,
    ) -> Arc<OutboxState> {
        let root = self
            .store
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new(""))
            .join("outbox");
        self.lock_outbox()
            .entry(pane_id.to_owned())
            .or_insert_with(|| {
                Arc::new(OutboxState::load(
                    pane_id,
                    record.saved_state_version,
                    record.state != InputGuardState::Released,
                    record.next_queue_seq,
                    &record.persisted,
                    &root,
                    false,
                ))
            })
            .clone()
    }

    fn outbox_state_optional(
        &self,
        pane_id: &str,
        record: Option<&GuardRecord>,
    ) -> Arc<OutboxState> {
        let empty = GuardRecord {
            pane_id: pane_id.to_owned(),
            ..GuardRecord::default()
        };
        let record = record.unwrap_or(&empty);
        let root = self
            .store
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new(""))
            .join("outbox");
        let orphaned = self.entry(pane_id).is_none();
        self.lock_outbox()
            .entry(pane_id.to_owned())
            .or_insert_with(|| {
                // RPC access must never rehydrate leases or scan item files outside startup/registration.
                let state = Arc::new(OutboxState::empty(
                    record.saved_state_version,
                    record.state != InputGuardState::Released,
                    record.next_queue_seq,
                    root.join(pane_id),
                ));
                state.set_orphaned(orphaned);
                state
            })
            .clone()
    }

    #[cfg(unix)]
    fn confirm_writer_barrier(&self, _entry: &PaneGuardEntry) -> bool {
        true
    }

    #[cfg(not(unix))]
    fn confirm_writer_barrier(&self, entry: &PaneGuardEntry) -> bool {
        entry
            .barriers
            .writer_barrier_confirmed(WRITER_BARRIER_TIMEOUT)
    }

    fn entry(&self, pane_id: &str) -> Option<PaneGuardEntry> {
        self.lock_registry().get(pane_id).cloned()
    }

    fn capability_unavailable(pane_id: &str) -> GuardError {
        GuardError::new(
            "input_guard_capability_unavailable",
            format!("pane {pane_id} has no registered input guard runtime"),
        )
    }

    fn lock_store(&self) -> MutexGuard<'_, GuardStoreInner> {
        self.guard_store
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_registry(&self) -> MutexGuard<'_, HashMap<String, PaneGuardEntry>> {
        self.registry
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn lock_outbox(&self) -> MutexGuard<'_, HashMap<String, Arc<OutboxState>>> {
        self.outbox
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

#[cfg(test)]
pub(crate) struct TestDirectory(std::path::PathBuf);

#[cfg(test)]
impl TestDirectory {
    pub(crate) fn new(label: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let path = std::env::temp_dir().join(format!(
            "herdr-input-guard-{label}-{}-{}-{}",
            std::process::id(),
            unix_now_ms(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

#[cfg(test)]
impl Drop for TestDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pty::input_guard::SyntheticInputGate;

    struct Fixture {
        _directory: TestDirectory,
        hub: InputGuardHub,
        gate: Arc<SyntheticInputGate>,
    }

    impl Fixture {
        fn new() -> Self {
            let directory = TestDirectory::new("fixture");
            let store = GuardStore::new(directory.path().join("guards.json"));
            let hub = InputGuardHub::new(store);
            let gate = SyntheticInputGate::new(1);
            let pid = std::process::id();
            hub.register(
                "p_1".into(),
                "terminal".into(),
                gate.clone(),
                InputGuardBarriers::noop(),
                pid,
            );
            Self {
                _directory: directory,
                hub,
                gate,
            }
        }

        fn acquire(&self, question: &str, token: &str) -> InputGuardAcquireResult {
            self.hub
                .acquire(
                    PaneInputGuardAcquireParams {
                        pane_id: "p_1".into(),
                        scope_key: "scope".into(),
                        question_id: question.into(),
                        guard_id: "guard".into(),
                        owner_pid: std::process::id(),
                        question_token: Some(token.into()),
                    },
                    Some(std::process::id()),
                    false,
                )
                .unwrap()
        }

        fn release(
            &self,
            question: &str,
            token: Option<&str>,
        ) -> Result<InputGuardReleaseResult, GuardError> {
            self.hub.release(
                PaneInputGuardReleaseParams {
                    pane_id: "p_1".into(),
                    question_id: Some(question.into()),
                    guard_id: Some("guard".into()),
                    owner_pid: std::process::id(),
                    reconcile_stale: None,
                    question_token: token.map(str::to_owned),
                },
                Some(std::process::id()),
            )
        }
    }

    #[test]
    fn token_fencing_and_tombstones_survive_rehydrate() {
        let fixture = Fixture::new();
        fixture.acquire("q", "t1");
        let epoch = fixture.gate.snapshot().write_epoch;
        fixture.acquire("q", "t2");
        assert_eq!(fixture.gate.snapshot().write_epoch, epoch);
        assert_eq!(
            fixture.release("q", Some("t1")).unwrap_err().code,
            "input_guard_stale"
        );
        assert!(fixture.gate.is_closed());
        let result = fixture.release("q", Some("t2")).unwrap();
        assert_eq!(result.state, InputGuardState::Released);
        assert!(!fixture.gate.is_closed());
        let acquired = fixture.acquire("q", "t3");
        assert!(acquired.already_released);
        assert!(!fixture.gate.is_closed());

        let path = fixture.hub.store.path.clone();
        let rehydrated = InputGuardHub::new(GuardStore::new(path));
        let gate = SyntheticInputGate::new(1);
        rehydrated.register(
            "p_1".into(),
            "terminal".into(),
            gate.clone(),
            InputGuardBarriers::noop(),
            std::process::id(),
        );
        let record = rehydrated.lock_store().panes.get("p_1").cloned().unwrap();
        assert!(record
            .question_tokens
            .keys()
            .all(|key| record.active_questions.contains(key)));
        assert!(record.tombstone("q").is_some());
        assert!(!gate.is_closed());
        let late = rehydrated
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "scope".into(),
                    question_id: "q".into(),
                    guard_id: "guard".into(),
                    owner_pid: std::process::id(),
                    question_token: Some("t4".into()),
                },
                Some(std::process::id()),
                false,
            )
            .unwrap();
        assert!(late.already_released);
        assert!(!gate.is_closed());
    }

    #[test]
    fn live_handoff_rearms_closed_gate_and_recovery_block() {
        let fixture = Fixture::new();
        fixture.acquire("q", "t");
        let rehydrated = InputGuardHub::new(GuardStore::new(fixture.hub.store.path.clone()));
        let gate = SyntheticInputGate::new(2);
        rehydrated.register(
            "p_1".into(),
            "terminal".into(),
            gate.clone(),
            InputGuardBarriers::noop(),
            std::process::id(),
        );
        let snapshot = gate.snapshot();
        assert!(snapshot.closed);
        assert!(snapshot.recovery_blocked);
        assert_eq!(snapshot.active_questions, ["q".into()].into());
    }

    #[test]
    fn explicit_adopt_honors_tombstone_without_closing_gate() {
        let fixture = Fixture::new();
        fixture.acquire("q", "t1");
        fixture.release("q", Some("t1")).unwrap();
        let write_epoch = fixture.gate.snapshot().write_epoch;
        let adopted = fixture
            .hub
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "scope".into(),
                    question_id: "q".into(),
                    guard_id: "guard".into(),
                    owner_pid: std::process::id(),
                    question_token: Some("t2".into()),
                },
                Some(std::process::id()),
                true,
            )
            .unwrap();
        assert!(adopted.already_released);
        assert_eq!(adopted.state, InputGuardState::Released);
        assert!(!adopted.barrier_confirmed);
        assert!(!fixture.gate.is_closed());
        assert_eq!(fixture.gate.snapshot().write_epoch, write_epoch);
        assert!(fixture.hub.lock_store().panes["p_1"]
            .tombstone("q")
            .is_some());

        let late_acquire = fixture.acquire("q", "t3");
        assert!(late_acquire.already_released);
        assert!(!fixture.gate.is_closed());
    }

    #[test]
    fn acquire_without_token_preserves_recorded_token_for_fencing() {
        let fixture = Fixture::new();
        fixture.acquire("q", "t1");
        fixture
            .hub
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "scope".into(),
                    question_id: "q".into(),
                    guard_id: "guard".into(),
                    owner_pid: std::process::id(),
                    question_token: None,
                },
                Some(std::process::id()),
                false,
            )
            .unwrap();

        let error = fixture.release("q", Some("foreign")).unwrap_err();
        assert_eq!(error.code, "input_guard_stale");
        assert!(fixture.gate.is_closed());
        assert_eq!(fixture.gate.snapshot().active_questions.len(), 1);
        fixture.release("q", Some("t1")).unwrap();
    }

    #[test]
    fn idempotent_acquire_does_not_rewrite_sidecar_or_version() {
        let fixture = Fixture::new();
        let initial_version = fixture.hub.status("p_1").unwrap().state_version;
        assert_eq!(
            fixture.hub.status("p_1").unwrap().state_version,
            initial_version
        );
        fixture.acquire("q", "t1");
        let before = std::fs::read(&fixture.hub.store.path).unwrap();
        let version = fixture.hub.status("p_1").unwrap().state_version;
        fixture.acquire("q", "t1");
        assert_eq!(std::fs::read(&fixture.hub.store.path).unwrap(), before);
        assert_eq!(fixture.hub.status("p_1").unwrap().state_version, version);
        fixture.acquire("q", "t2");
        assert_ne!(std::fs::read(&fixture.hub.store.path).unwrap(), before);
        assert!(fixture.hub.status("p_1").unwrap().state_version > version);
    }

    #[test]
    fn live_scope_conflict_and_guard_mismatch_do_not_change_guard() {
        let fixture = Fixture::new();
        fixture.acquire("q", "t");
        let epoch = fixture.gate.snapshot().write_epoch;
        let conflict = fixture
            .hub
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "other-scope".into(),
                    question_id: "q2".into(),
                    guard_id: "other-guard".into(),
                    owner_pid: std::process::id(),
                    question_token: Some("t2".into()),
                },
                Some(std::process::id()),
                false,
            )
            .unwrap_err();
        assert_eq!(conflict.code, "input_guard_conflict");
        let stale = fixture
            .hub
            .release(
                PaneInputGuardReleaseParams {
                    pane_id: "p_1".into(),
                    question_id: Some("q".into()),
                    guard_id: Some("wrong".into()),
                    owner_pid: std::process::id(),
                    reconcile_stale: None,
                    question_token: Some("t".into()),
                },
                Some(std::process::id()),
            )
            .unwrap_err();
        assert_eq!(stale.code, "input_guard_stale");
        assert!(fixture.gate.is_closed());
        assert_eq!(fixture.gate.snapshot().write_epoch, epoch);
        assert_eq!(fixture.gate.snapshot().active_questions.len(), 1);
    }

    #[test]
    fn releasing_one_of_two_questions_keeps_gate_closed() {
        let fixture = Fixture::new();
        fixture.acquire("q1", "t1");
        fixture.acquire("q2", "t2");
        let epoch = fixture.gate.snapshot().write_epoch;
        let result = fixture.release("q1", Some("t1")).unwrap();
        assert_eq!(result.guard_still_active, Some(true));
        assert!(fixture.gate.is_closed());
        assert_eq!(fixture.gate.snapshot().write_epoch, epoch);
        fixture.release("q2", None).unwrap();
        assert!(!fixture.gate.is_closed());
    }

    #[test]
    fn release_intent_does_not_reopen_other_questions() {
        let fixture = Fixture::new();
        fixture.acquire("q1", "t1");
        let result = fixture.release("other", None).unwrap();
        assert_eq!(result.guard_still_active, Some(true));
        assert!(fixture.gate.is_closed());
    }

    #[test]
    fn cold_terminal_rehydrates_suspended_without_recovery_block() {
        let directory = TestDirectory::new("cold");
        let path = directory.path().join("guards.json");
        let hub = InputGuardHub::new(GuardStore::new(path.clone()));
        let gate = SyntheticInputGate::new(1);
        hub.register(
            "p_1".into(),
            "terminal".into(),
            gate,
            InputGuardBarriers::noop(),
            std::process::id(),
        );
        let fixture = Fixture {
            _directory: TestDirectory::new("unused"),
            hub,
            gate: SyntheticInputGate::new(2),
        };
        fixture.acquire("q", "t");
        drop(fixture);
        let hub = InputGuardHub::new(GuardStore::new(path));
        let gate = SyntheticInputGate::new(1);
        hub.register(
            "p_1".into(),
            "new-terminal".into(),
            gate.clone(),
            InputGuardBarriers::noop(),
            std::process::id(),
        );
        let snapshot = gate.snapshot();
        assert!(snapshot.closed);
        assert!(!snapshot.recovery_blocked);
        assert_eq!(
            hub.lock_store().panes["p_1"].state,
            InputGuardState::SuspendedDeadOwner
        );
    }

    #[cfg(unix)]
    #[test]
    fn dead_owner_is_implicitly_adopted_and_live_owner_cannot_be_displaced() {
        let fixture = Fixture::new();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let child_pid = child.id();
        let child_acquire = |question: &str| PaneInputGuardAcquireParams {
            pane_id: "p_1".into(),
            scope_key: "scope".into(),
            question_id: question.into(),
            guard_id: "guard".into(),
            owner_pid: child_pid,
            question_token: Some("child-token".into()),
        };
        fixture
            .hub
            .acquire(child_acquire("q"), Some(child_pid), false)
            .unwrap();
        let conflict = fixture.hub.acquire(
            PaneInputGuardAcquireParams {
                owner_pid: std::process::id(),
                ..child_acquire("other")
            },
            Some(std::process::id()),
            false,
        );
        assert_eq!(conflict.unwrap_err().code, "input_guard_owner_alive");
        let foreign_release = fixture.release("q", None);
        assert_eq!(foreign_release.unwrap_err().code, "input_guard_owner_alive");
        assert!(fixture.gate.is_closed());

        child.kill().unwrap();
        child.wait().unwrap();
        fixture.hub.sweep_once();
        assert!(!fixture.hub.recovery_blocked_pane("p_1"));
        let adopted = fixture
            .hub
            .acquire(
                PaneInputGuardAcquireParams {
                    owner_pid: std::process::id(),
                    guard_id: "new-guard".into(),
                    ..child_acquire("q")
                },
                Some(std::process::id()),
                false,
            )
            .unwrap();
        assert_eq!(adopted.adopted, Some(true));
        let release = fixture
            .hub
            .release(
                PaneInputGuardReleaseParams {
                    pane_id: "p_1".into(),
                    question_id: Some("q".into()),
                    guard_id: Some("new-guard".into()),
                    owner_pid: std::process::id(),
                    reconcile_stale: Some(true),
                    question_token: Some("child-token".into()),
                },
                Some(std::process::id()),
            )
            .unwrap();
        assert_eq!(release.state, InputGuardState::Released);
        assert!(!fixture.gate.is_closed());
    }

    #[cfg(unix)]
    #[test]
    fn null_question_release_requires_dead_recorded_owner() {
        let fixture = Fixture::new();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let child_pid = child.id();
        for (question, token) in [("q1", "t1"), ("q2", "t2")] {
            fixture
                .hub
                .acquire(
                    PaneInputGuardAcquireParams {
                        pane_id: "p_1".into(),
                        scope_key: "scope".into(),
                        question_id: question.into(),
                        guard_id: "guard".into(),
                        owner_pid: child_pid,
                        question_token: Some(token.into()),
                    },
                    Some(child_pid),
                    false,
                )
                .unwrap();
        }
        let release_all = |owner_pid| PaneInputGuardReleaseParams {
            pane_id: "p_1".into(),
            question_id: None,
            guard_id: Some("guard".into()),
            owner_pid,
            reconcile_stale: Some(true),
            question_token: None,
        };
        let error = fixture
            .hub
            .release(release_all(child_pid), Some(child_pid))
            .unwrap_err();
        assert_eq!(error.code, "invalid_request");
        assert!(error
            .message
            .contains("only allowed when the recorded owner is dead"));
        assert!(fixture.gate.is_closed());
        assert_eq!(fixture.gate.snapshot().active_questions.len(), 2);

        child.kill().unwrap();
        child.wait().unwrap();
        let pid = std::process::id();
        let released = fixture.hub.release(release_all(pid), Some(pid)).unwrap();
        assert_eq!(released.state, InputGuardState::Released);
        assert!(!fixture.gate.is_closed());
        let store = fixture.hub.lock_store();
        assert!(store.panes["p_1"].tombstone("q1").is_some());
        assert!(store.panes["p_1"].tombstone("q2").is_some());
    }

    #[cfg(unix)]
    #[test]
    fn live_owner_cannot_be_displaced_after_terminal_change() {
        let fixture = Fixture::new();
        let mut child = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        let child_pid = child.id();
        fixture
            .hub
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "scope".into(),
                    question_id: "q".into(),
                    guard_id: "guard".into(),
                    owner_pid: child_pid,
                    question_token: Some("child-token".into()),
                },
                Some(child_pid),
                false,
            )
            .unwrap();
        fixture.hub.register(
            "p_1".into(),
            "new-terminal".into(),
            fixture.gate.clone(),
            InputGuardBarriers::noop(),
            std::process::id(),
        );

        let error = fixture
            .hub
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "scope".into(),
                    question_id: "q2".into(),
                    guard_id: "guard".into(),
                    owner_pid: std::process::id(),
                    question_token: Some("new-token".into()),
                },
                Some(std::process::id()),
                false,
            )
            .unwrap_err();
        assert_eq!(error.code, "input_guard_owner_alive");
        assert!(fixture.gate.is_closed());
        let record = fixture.hub.lock_store().panes["p_1"].clone();
        assert_eq!(record.owner_pid, child_pid);
        assert_eq!(record.active_questions.len(), 1);
        assert!(record.active_questions.contains("q"));

        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn persistence_failure_leaves_gate_and_record_unchanged() {
        let directory = TestDirectory::new("persistence-error");
        let blocked = directory.path().join("not-a-directory");
        std::fs::write(&blocked, b"file").unwrap();
        let hub = InputGuardHub::new(GuardStore::new(blocked.join("guards.json")));
        let gate = SyntheticInputGate::new(1);
        hub.register(
            "p_1".into(),
            "terminal".into(),
            gate.clone(),
            InputGuardBarriers::noop(),
            std::process::id(),
        );
        let error = hub
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "scope".into(),
                    question_id: "q".into(),
                    guard_id: "guard".into(),
                    owner_pid: std::process::id(),
                    question_token: Some("token".into()),
                },
                Some(std::process::id()),
                false,
            )
            .unwrap_err();
        assert_eq!(error.code, "input_guard_persistence_error");
        assert!(!gate.is_closed());
        assert!(!hub.lock_store().panes.contains_key("p_1"));
    }

    #[test]
    fn peer_pid_mismatch_is_rejected_before_guard_changes() {
        let fixture = Fixture::new();
        let error = fixture
            .hub
            .acquire(
                PaneInputGuardAcquireParams {
                    pane_id: "p_1".into(),
                    scope_key: "scope".into(),
                    question_id: "q".into(),
                    guard_id: "guard".into(),
                    owner_pid: std::process::id(),
                    question_token: None,
                },
                Some(std::process::id().saturating_add(1)),
                false,
            )
            .unwrap_err();
        assert_eq!(error.code, "input_guard_owner_mismatch");
        assert!(!fixture.gate.is_closed());
    }

    #[cfg(unix)]
    #[test]
    fn operator_paths_reject_pane_caller_and_allow_external_clear() {
        let fixture = Fixture::new();
        fixture.acquire("q", "t");
        let clear_params = || PaneInputGuardClearParams {
            pane_id: "p_1".into(),
            audit_reason: "unit test".into(),
        };
        let pid = std::process::id();
        let error = fixture.hub.clear(clear_params(), Some(pid)).unwrap_err();
        assert_eq!(error.code, "input_guard_forbidden");
        assert!(fixture.gate.is_closed());

        let error = fixture
            .hub
            .release(
                PaneInputGuardReleaseParams {
                    pane_id: "p_1".into(),
                    question_id: Some("q".into()),
                    guard_id: Some("guard".into()),
                    owner_pid: 0,
                    reconcile_stale: Some(true),
                    question_token: None,
                },
                Some(pid),
            )
            .unwrap_err();
        assert_eq!(error.code, "input_guard_forbidden");
        assert_eq!(fixture.gate.snapshot().active_questions.len(), 1);
        assert!(fixture.gate.is_closed());

        let released = fixture.hub.clear(clear_params(), Some(1)).unwrap();
        assert_eq!(released.state, InputGuardState::Released);
        assert!(!fixture.gate.is_closed());
    }

    #[test]
    fn operator_clear_allows_missing_peer_pid() {
        let fixture = Fixture::new();
        fixture.acquire("q", "t");
        let released = fixture
            .hub
            .clear(
                PaneInputGuardClearParams {
                    pane_id: "p_1".into(),
                    audit_reason: "unit test".into(),
                },
                None,
            )
            .unwrap();
        assert_eq!(released.state, InputGuardState::Released);
        assert!(!fixture.gate.is_closed());
    }

    #[test]
    fn reject_force_and_null_question_on_wire() {
        let forced = serde_json::from_value::<PaneInputGuardReleaseParams>(serde_json::json!({
            "pane_id": "p_1", "question_id": "q", "owner_pid": 1, "force": true
        }));
        assert!(forced.is_err());
        let params: PaneInputGuardReleaseParams = serde_json::from_value(serde_json::json!({
            "pane_id": "p_1", "question_id": null, "owner_pid": 1
        }))
        .unwrap();
        assert_eq!(
            InputGuardHub::validate_release(&params).unwrap_err().code,
            "invalid_request"
        );
    }
}
