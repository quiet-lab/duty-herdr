use std::{
    sync::{Condvar, Mutex},
    time::{SystemTime, UNIX_EPOCH},
};

/// Live, per-pane version shared by guard and the durable prompt outbox.
///
/// The outbox implementation (B2) extends the inner value; guard transitions
/// already publish every change and wake versioned waiters.
pub(crate) struct OutboxState {
    inner: Mutex<OutboxStateInner>,
    changed: Condvar,
}

#[derive(Debug)]
struct OutboxStateInner {
    state_version: u64,
    guard_active: bool,
    // TODO(B2): queue metadata and per-item outbox records live here.
}

impl OutboxState {
    pub(crate) fn new(saved_state_version: u64, guard_active: bool) -> Self {
        Self {
            inner: Mutex::new(OutboxStateInner {
                state_version: saved_state_version.max(unix_now_ms()),
                guard_active,
            }),
            changed: Condvar::new(),
        }
    }

    pub(crate) fn snapshot(&self) -> (u64, bool) {
        let inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (inner.state_version, inner.guard_active)
    }

    pub(crate) fn guard_changed(&self, guard_active: bool) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.state_version = inner.state_version.saturating_add(1);
        inner.guard_active = guard_active;
        self.changed.notify_all();
    }

    pub(crate) fn set_guard_active(&self, guard_active: bool) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.guard_active = guard_active;
    }

    // TODO(B2): prompt_wait uses this condvar without taking guard_store.
    #[allow(dead_code)] // The waiter API arrives with the outbox in B2.
    pub(crate) fn changed(&self) -> &Condvar {
        &self.changed
    }
}

pub(crate) fn unix_now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis()
        .try_into()
        .unwrap_or(u64::MAX)
}
