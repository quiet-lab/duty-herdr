use std::collections::BTreeMap;

use super::*;
use crate::{
    api::schema::{AgentPromptParams, PaneInputGuardAcquireParams, PromptEnqueue, ResponseResult},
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

    fn nack(&self, delivery_id: &str, consumer_id: &str, reason: &str) -> AgentPromptNackResult {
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
fn lazy_outbox_access_preserves_live_inflight_state() {
    let fixture = Fixture::new();
    fixture.enqueue("delivery", "hello");
    fixture.register("consumer", "session");
    let delivered = fixture.next("consumer", "session");
    assert!(delivered.item.is_some());

    let record = fixture.hub.lock_store().panes.get("p_1").cloned();
    let first = fixture.hub.outbox_state_optional("p_1", record.as_ref());
    let second = fixture.hub.outbox_state_optional("p_1", record.as_ref());
    assert!(std::sync::Arc::ptr_eq(&first, &second));
    let inner = second.lock();
    assert_eq!(inner.state_version, delivered.state_version);
    assert_eq!(inner.items.len(), 1);
    assert!(inner
        .items
        .values()
        .all(|item| item.status == PromptDeliveryStatus::Inflight));
}

#[test]
fn enqueue_validates_delivery_id_and_text_before_writing() {
    let fixture = Fixture::new();
    for delivery_id in [String::new(), "x".repeat(257)] {
        let error = fixture
            .hub
            .prompt_enqueue(PromptEnqueue {
                pane_id: "p_1".into(),
                delivery_id,
                text: "hello".into(),
                metadata: BTreeMap::new(),
            })
            .unwrap_err();
        assert_eq!(error.code, "invalid_request");
    }
    for text in [String::new(), "x".repeat(MAX_PROMPT_BYTES + 1)] {
        let error = fixture
            .hub
            .prompt_enqueue(PromptEnqueue {
                pane_id: "p_1".into(),
                delivery_id: "invalid-text".into(),
                text,
                metadata: BTreeMap::new(),
            })
            .unwrap_err();
        assert_eq!(error.code, "invalid_request");
    }
    let record = fixture.hub.lock_store().panes.get("p_1").cloned();
    let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
    assert!(outbox.lock().items.is_empty());
    assert!(!fixture.hub.store.path.exists());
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
fn old_consumer_cannot_ack_or_nack_foreign_inflight() {
    let fixture = Fixture::new();
    fixture.enqueue("one", "first");
    fixture.register("consumer-one", "session");
    let first = fixture.next("consumer-one", "session").item.unwrap();
    fixture.nack("one", "consumer-one", "busy");
    fixture.register("consumer-two", "session");
    let item = fixture.next("consumer-two", "session").item.unwrap();
    assert!(item.lease_generation > first.lease_generation);

    let nack = fixture.nack("one", "consumer-one", "busy");
    assert_eq!(nack.ignored, Some(true));
    let stale = fixture
        .ack(
            "one",
            "first",
            false,
            "consumer-one",
            "session",
            Some(item.lease_generation),
            "entry",
        )
        .unwrap_err();
    assert_eq!(stale.code, "consumer_stale");
    fixture.register("consumer-three", "session");
    let missing_optional_id = fixture.hub.prompt_ack(AgentPromptAckParams {
        pane_id: "p_1".into(),
        delivery_id: "one".into(),
        body_hash: body_hash("first"),
        persisted: false,
        session_id: "session".into(),
        session_file: Some("session.jsonl".into()),
        entry_id: "entry".into(),
        consumer_id: None,
        lease_generation: None,
    });
    assert_eq!(missing_optional_id.unwrap_err().code, "consumer_stale");
    let record = fixture.hub.lock_store().panes.get("p_1").cloned();
    let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
    let inner = outbox.lock();
    assert_eq!(
        inner.items[&item.queue_seq].status,
        PromptDeliveryStatus::Inflight
    );
    assert_eq!(
        inner.items[&item.queue_seq].consumer_id.as_deref(),
        Some("consumer-two")
    );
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
    let stored: serde_json::Value =
        serde_json::from_slice(&std::fs::read(inner_path(&fixture, first.queue_seq)).unwrap())
            .unwrap();
    assert_eq!(stored["status"], "in_memory");
    assert_eq!(stored["text"], "first");
    assert_eq!(stored["entry_id"], "entry-one");
    assert_eq!(stored["metadata"]["source"], "test");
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
    let repeated_registration = fixture.register("consumer", "session");
    assert_eq!(repeated_registration, before.state_version);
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
    let before_reregistration = fixture
        .hub
        .prompt_status(AgentPromptStatusParams {
            pane_id: Some("p_1".into()),
            delivery_id: None,
        })
        .unwrap()
        .state_version;
    let registration = fixture.register("consumer-two", "session-one");
    assert_eq!(registration, before_reregistration + 2);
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
    let before_session_change = fixture
        .hub
        .prompt_status(AgentPromptStatusParams {
            pane_id: Some("p_1".into()),
            delivery_id: None,
        })
        .unwrap()
        .state_version;
    let session_registration = fixture.register("consumer-two", "session-two");
    assert_eq!(session_registration, before_session_change + 2);
    let next = fixture.next("consumer-two", "session-two").item.unwrap();
    assert_eq!(next.delivery_id, "one");
    assert!(next
        .previous_session_files
        .contains(&"session-one.jsonl".into()));
    let persisted = fixture
        .ack(
            "one",
            "first",
            true,
            "consumer-two",
            "session-one",
            Some(next.lease_generation.saturating_sub(1)),
            "entry-one",
        )
        .unwrap();
    assert_eq!(persisted.status, PromptDeliveryStatus::Persisted);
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
    {
        let inner = outbox.lock();
        let issued = &inner.items[&first.queue_seq];
        assert_eq!(
            issued.reservation_expires_at - issued.inflight_since,
            LEASE_MS
        );
        assert_eq!(issued.attempts, 1);
    }
    outbox
        .lock()
        .items
        .get_mut(&first.queue_seq)
        .unwrap()
        .reservation_expires_at = 1;
    let redelivered = fixture.next("consumer", "session").item.unwrap();
    assert_eq!(redelivered.delivery_id, "one");
    assert_eq!(redelivered.queue_seq, first.queue_seq);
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
fn in_memory_repeat_is_idempotent_and_requires_current_issuance() {
    let fixture = Fixture::new();
    fixture.enqueue("one", "first");
    fixture.register("consumer", "session");
    let item = fixture.next("consumer", "session").item.unwrap();
    let first = fixture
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
    assert_eq!(repeated.status, PromptDeliveryStatus::InMemory);
    assert_eq!(repeated.already_acknowledged, Some(true));
    assert_eq!(repeated.state_version, first.state_version);

    fixture.nack("missing", "consumer", "busy");
    let queued = fixture.enqueue("two", "second");
    let without_issuance = fixture.hub.prompt_ack(AgentPromptAckParams {
        pane_id: "p_1".into(),
        delivery_id: "two".into(),
        body_hash: body_hash("second"),
        persisted: false,
        session_id: "session".into(),
        session_file: Some("session.jsonl".into()),
        entry_id: "entry-two".into(),
        consumer_id: None,
        lease_generation: None,
    });
    assert_eq!(without_issuance.unwrap_err().code, "consumer_stale");
    assert_eq!(
        fixture
            .hub
            .prompt_status(AgentPromptStatusParams {
                pane_id: Some("p_1".into()),
                delivery_id: Some("two".into()),
            })
            .unwrap()
            .entry
            .unwrap()
            .queue_seq,
        queued.queue_seq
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
fn persisted_ack_upgrades_an_in_memory_delivery() {
    let fixture = Fixture::new();
    fixture.enqueue("one", "first");
    fixture.register("consumer", "session");
    let item = fixture.next("consumer", "session").item.unwrap();
    let in_memory = fixture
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
    assert_eq!(in_memory.status, PromptDeliveryStatus::InMemory);
    assert_eq!(in_memory.already_acknowledged, None);

    // The JSONL line reaches disk later, so the pump re-sends the same delivery
    // with `persisted: true`. It must be accepted even though the delivery was
    // already acknowledged as `in_memory`, and it must not depend on the
    // current consumer issuance (the asset may have re-registered meanwhile).
    let upgraded = fixture
        .hub
        .prompt_ack(AgentPromptAckParams {
            pane_id: "p_1".into(),
            delivery_id: "one".into(),
            body_hash: body_hash("first"),
            persisted: true,
            session_id: "session".into(),
            session_file: Some("session.jsonl".into()),
            entry_id: "entry".into(),
            consumer_id: Some("stale-consumer".into()),
            lease_generation: Some(item.lease_generation + 1),
        })
        .unwrap();
    assert_eq!(upgraded.status, PromptDeliveryStatus::Persisted);
    assert_eq!(upgraded.already_acknowledged, None);
    assert!(!inner_path(&fixture, item.queue_seq).exists());

    // Repeating the persisted ack is idempotent.
    let repeated = fixture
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
    assert_eq!(repeated.status, PromptDeliveryStatus::Persisted);
    assert_eq!(repeated.already_acknowledged, Some(true));
    assert_eq!(repeated.state_version, upgraded.state_version);

    // `persisted` is irreversible: a later in_memory ack cannot downgrade it.
    let downgrade = fixture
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
    assert_eq!(downgrade.status, PromptDeliveryStatus::Persisted);

    let status = fixture
        .hub
        .prompt_status(AgentPromptStatusParams {
            pane_id: Some("p_1".into()),
            delivery_id: Some("one".into()),
        })
        .unwrap();
    assert_eq!(
        status.entry.unwrap().status,
        PromptDeliveryStatus::Persisted
    );
    assert_eq!(status.counts.queued, 0);
    assert_eq!(status.counts.inflight, 0);
    assert_eq!(status.counts.in_memory, 0);
}

#[test]
fn ack_rejects_empty_entry_and_session_ids() {
    let fixture = Fixture::new();
    fixture.enqueue("one", "first");
    fixture.register("consumer", "session");
    fixture.next("consumer", "session").item.unwrap();
    let base = AgentPromptAckParams {
        pane_id: "p_1".into(),
        delivery_id: "one".into(),
        body_hash: body_hash("first"),
        persisted: true,
        session_id: "session".into(),
        session_file: Some("session.jsonl".into()),
        entry_id: "entry".into(),
        consumer_id: None,
        lease_generation: None,
    };
    let empty_entry = fixture.hub.prompt_ack(AgentPromptAckParams {
        entry_id: "  ".into(),
        ..base.clone()
    });
    assert_eq!(empty_entry.unwrap_err().code, "invalid_request");
    let empty_session = fixture.hub.prompt_ack(AgentPromptAckParams {
        session_id: String::new(),
        ..base
    });
    assert_eq!(empty_session.unwrap_err().code, "invalid_request");
}

#[test]
fn late_nack_is_ignored_after_single_lease_expiry() {
    let fixture = Fixture::new();
    fixture.enqueue("one", "first");
    fixture.register("consumer", "session");
    let item = fixture.next("consumer", "session").item.unwrap();
    let record = fixture.hub.lock_store().panes.get("p_1").cloned();
    let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
    let before = outbox.snapshot().0;
    outbox
        .lock()
        .items
        .get_mut(&item.queue_seq)
        .unwrap()
        .reservation_expires_at = 1;
    let late = fixture.nack("one", "consumer", "send_unobserved");
    assert_eq!(late.ignored, Some(true));
    assert_eq!(late.state_version, before + 1);
    let repeated = fixture.nack("one", "consumer", "send_unobserved");
    assert_eq!(repeated.ignored, Some(true));
    assert_eq!(repeated.state_version, late.state_version);
    let inner = outbox.lock();
    assert_eq!(
        inner.items[&item.queue_seq].status,
        PromptDeliveryStatus::Queued
    );
    assert_eq!(inner.items[&item.queue_seq].attempts, 1);
    assert_eq!(inner.items[&item.queue_seq].consecutive_unobserved, 0);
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
    let record = hub.lock_store().panes.get("p_1").cloned();
    let outbox = hub.outbox_state_optional("p_1", record.as_ref());
    {
        let inner = outbox.lock();
        assert_eq!(inner.items.len(), 2);
        assert!(inner
            .items
            .values()
            .all(|item| item.status == PromptDeliveryStatus::Queued));
        assert!(inner
            .items
            .values()
            .all(|item| item.reservation_expires_at == 0));
    }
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
fn nack_and_next_wake_only_on_version_edges() {
    let fixture = std::sync::Arc::new(Fixture::new());
    fixture.enqueue("one", "first");
    fixture.register("consumer", "session");
    fixture.next("consumer", "session").item.unwrap();
    let version = fixture
        .hub
        .prompt_status(AgentPromptStatusParams {
            pane_id: Some("p_1".into()),
            delivery_id: None,
        })
        .unwrap()
        .state_version;
    let waiter = {
        let fixture = fixture.clone();
        std::thread::spawn(move || {
            fixture.hub.prompt_wait(AgentPromptWaitParams {
                pane_id: "p_1".into(),
                after_version: version,
                timeout_ms: 1_000,
            })
        })
    };
    let nack = fixture.nack("one", "consumer", "busy");
    let waited = waiter.join().unwrap().unwrap();
    assert!(waited.changed);
    assert_eq!(waited.state_version, nack.state_version);

    let waiter = {
        let fixture = fixture.clone();
        std::thread::spawn(move || {
            fixture.hub.prompt_wait(AgentPromptWaitParams {
                pane_id: "p_1".into(),
                after_version: nack.state_version,
                timeout_ms: 1_000,
            })
        })
    };
    let next = fixture.next("consumer", "session");
    let waited = waiter.join().unwrap().unwrap();
    assert!(waited.changed);
    assert_eq!(waited.state_version, next.state_version);

    let started = std::time::Instant::now();
    let settled = fixture
        .hub
        .prompt_wait(AgentPromptWaitParams {
            pane_id: "p_1".into(),
            after_version: next.state_version,
            timeout_ms: 80,
        })
        .unwrap();
    assert!(started.elapsed() >= std::time::Duration::from_millis(60));
    assert!(!settled.changed);
    assert_eq!(settled.state_version, next.state_version);
}

#[test]
fn large_item_bodies_stay_out_of_guard_index_and_enforce_byte_limit() {
    let fixture = Fixture::new();
    let body = "x".repeat(500 * 1024);
    for sequence in 0..50 {
        fixture.enqueue(&format!("large-{sequence}"), &body);
    }
    assert!(std::fs::metadata(&fixture.hub.store.path).unwrap().len() < 64 * 1024);
    let record = fixture.hub.lock_store().panes.get("p_1").cloned();
    let outbox = fixture.hub.outbox_state_optional("p_1", record.as_ref());
    assert_eq!(outbox.lock().items.len(), 50);
    assert!(
        std::fs::read_dir(&inner_path(&fixture, 1).parent().unwrap())
            .unwrap()
            .count()
            >= 50
    );

    let one_mib = "x".repeat(MAX_PROMPT_BYTES);
    for sequence in 0..7 {
        fixture.enqueue(&format!("filler-{sequence}"), &one_mib);
    }
    let error = fixture
        .hub
        .prompt_enqueue(PromptEnqueue {
            pane_id: "p_1".into(),
            delivery_id: "overflow-bytes".into(),
            text: "x".repeat(700_000),
            metadata: BTreeMap::new(),
        })
        .unwrap_err();
    assert_eq!(error.code, "prompt_outbox_full");
    assert_eq!(outbox.lock().items.len(), 57);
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
    assert!(
        !fixture
            .hub
            .prompt_status(AgentPromptStatusParams {
                pane_id: Some("p_1".into()),
                delivery_id: None,
            })
            .unwrap()
            .structured_consumer
    );
    assert_eq!(
        fixture.next("consumer", "session").reason.as_deref(),
        Some("consumer_stale")
    );

    let mut store = fixture.hub.lock_store();
    let consumer = store
        .panes
        .get_mut("p_1")
        .unwrap()
        .active_consumer
        .as_mut()
        .unwrap();
    consumer.terminal_id = "terminal".into();
    consumer.process_start_time = consumer.process_start_time.saturating_add(1);
    drop(store);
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

    let raw_fixture = r#"{"type":"agent_prompted","agent":{"terminal_id":"term_1","name":"reviewer","agent":"pi","agent_status":"idle","workspace_id":"w1","tab_id":"w1:t1","pane_id":"w1:p1","focused":true,"state_change_seq":0,"revision":0}}"#;
    let raw: ResponseResult = serde_json::from_str(raw_fixture).unwrap();
    assert_eq!(serde_json::to_string(&raw).unwrap(), raw_fixture);

    for code in [
        "input_guard_active",
        "input_guard_cancelled_inflight",
        "pty_input_queue_full",
        "prompt_outbox_full",
        "delivery_conflict",
        "delivery_not_found",
        "consumer_stale",
    ] {
        let error = serde_json::to_value(crate::api::schema::ErrorBody {
            code: code.into(),
            message: "error".into(),
        })
        .unwrap();
        let keys = error.as_object().unwrap().keys().collect::<Vec<_>>();
        assert_eq!(keys, ["code", "message"]);
    }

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
