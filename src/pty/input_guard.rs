use std::{
    collections::BTreeSet,
    sync::{mpsc as std_mpsc, Arc, Mutex},
    time::Duration,
};

use bytes::Bytes;

/// Identifies the trust domain of every command accepted by the PTY input path.
///
/// There is intentionally no `Default`: each producer must make an explicit choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    UserAttach,
    Synthetic,
    SyntheticForce { audit_id: String },
    RecoveryControl,
    ActorInternal,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyntheticGateInner {
    pub closed: bool,
    pub recovery_blocked: bool,
    pub write_epoch: u64,
    pub scope_key: String,
    pub guard_id: String,
    pub epoch: u64,
    pub owner_pid: u32,
    pub owner_start_time: u64,
    pub active_questions: BTreeSet<String>,
}

pub type GateSnapshot = SyntheticGateInner;

pub struct SyntheticInputGate {
    pub(crate) inner: Mutex<SyntheticGateInner>,
    #[cfg(windows)]
    pub(crate) closed_watch: tokio::sync::watch::Sender<bool>,
}

impl SyntheticInputGate {
    pub fn new(pane_id: u32) -> Arc<Self> {
        #[cfg(windows)]
        let (closed_watch, _) = tokio::sync::watch::channel(false);
        Arc::new(Self {
            inner: Mutex::new(SyntheticGateInner {
                closed: false,
                recovery_blocked: false,
                write_epoch: 0,
                scope_key: pane_id.to_string(),
                guard_id: String::new(),
                epoch: 0,
                owner_pid: 0,
                owner_start_time: 0,
                active_questions: BTreeSet::new(),
            }),
            #[cfg(windows)]
            closed_watch,
        })
    }

    pub fn snapshot(&self) -> GateSnapshot {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn update(&self, f: impl FnOnce(&mut SyntheticGateInner)) {
        let mut inner = self
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let was_closed = inner.closed;
        f(&mut inner);
        if inner.closed != was_closed {
            inner.write_epoch = inner.write_epoch.saturating_add(1);
            #[cfg(windows)]
            self.closed_watch.send_replace(inner.closed);
        }
    }

    pub fn is_closed(&self) -> bool {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .closed
    }
}

pub(crate) fn audit_forced_origin(origin: &InputOrigin) {
    if let InputOrigin::SyntheticForce { audit_id } = origin {
        tracing::warn!(audit_id, "forced synthetic PTY input accepted");
    }
}

pub fn synthetic_blocked_now(
    origin: &InputOrigin,
    gate_epoch: u64,
    inner: &SyntheticGateInner,
) -> bool {
    match origin {
        InputOrigin::Synthetic => inner.closed || gate_epoch != inner.write_epoch,
        InputOrigin::RecoveryControl => inner.recovery_blocked,
        InputOrigin::UserAttach
        | InputOrigin::SyntheticForce { .. }
        | InputOrigin::ActorInternal => false,
    }
}

pub fn blocks_on_enqueue(origin: &InputOrigin, inner: &SyntheticGateInner) -> bool {
    match origin {
        InputOrigin::Synthetic => inner.closed,
        InputOrigin::RecoveryControl => inner.recovery_blocked,
        InputOrigin::UserAttach
        | InputOrigin::SyntheticForce { .. }
        | InputOrigin::ActorInternal => false,
    }
}

#[derive(Debug)]
pub struct GuardRejectedBeforeEnqueue;

impl std::fmt::Display for GuardRejectedBeforeEnqueue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("synthetic input is blocked by the active input guard")
    }
}

impl std::error::Error for GuardRejectedBeforeEnqueue {}

#[derive(Debug)]
pub struct GuardCancelledInFlight;

impl std::fmt::Display for GuardCancelledInFlight {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("input submission was cancelled by the input guard")
    }
}

impl std::error::Error for GuardCancelledInFlight {}

pub fn guard_rejected_before_enqueue_error() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::PermissionDenied,
        GuardRejectedBeforeEnqueue,
    )
}

pub fn guard_cancelled_inflight_error() -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Interrupted, GuardCancelledInFlight)
}

pub fn is_guard_rejected_before_enqueue(err: &std::io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.is::<GuardRejectedBeforeEnqueue>())
}

pub fn is_guard_cancelled_in_flight(err: &std::io::Error) -> bool {
    err.get_ref()
        .is_some_and(|inner| inner.is::<GuardCancelledInFlight>())
}

#[derive(Debug)]
pub enum InputEnqueueError {
    Full(Bytes),
    Closed(Bytes),
    GuardRejectedBeforeEnqueue,
}

impl std::fmt::Display for InputEnqueueError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        // Отброшенные байты печатаются в сообщении: коды ошибок и контракт RPC
        // строятся из фиксированных строк в `app::api`, а не из `Display`.
        match self {
            Self::Full(bytes) => {
                write!(f, "pty input queue is full ({} bytes dropped)", bytes.len())
            }
            Self::Closed(bytes) => {
                write!(f, "pty actor closed ({} bytes dropped)", bytes.len())
            }
            Self::GuardRejectedBeforeEnqueue => GuardRejectedBeforeEnqueue.fmt(f),
        }
    }
}

impl std::error::Error for InputEnqueueError {}

pub enum InputGuardBarrier {
    Activate {
        guard_id: String,
        epoch: u64,
        reply: std_mpsc::SyncSender<std::io::Result<()>>,
        writer_reply: std_mpsc::SyncSender<()>,
    },
    Deactivate {
        guard_id: String,
        epoch: u64,
        reply: std_mpsc::SyncSender<std::io::Result<()>>,
        writer_reply: std_mpsc::SyncSender<()>,
    },
}

/// Sends control barriers without waiting on the bounded input channel.
#[derive(Clone)]
pub struct InputGuardBarriers {
    control_tx: Option<std_mpsc::Sender<crate::pty::actor::PtyIoControlCommand>>,
    wake: Option<Arc<dyn Fn() + Send + Sync>>,
    writer_rx: Arc<Mutex<Option<std_mpsc::Receiver<()>>>>,
}

impl InputGuardBarriers {
    #[cfg(unix)]
    pub(crate) fn new(
        control_tx: std_mpsc::Sender<crate::pty::actor::PtyIoControlCommand>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            control_tx: Some(control_tx),
            wake: Some(Arc::new(wake)),
            writer_rx: Arc::new(Mutex::new(None)),
        }
    }

    #[cfg(windows)]
    pub(crate) fn new(
        control_tx: std_mpsc::Sender<crate::pty::actor::PtyIoControlCommand>,
        _write_tx: std_mpsc::Sender<crate::pty::actor::PtyIoWriteCommand>,
        wake: impl Fn() + Send + Sync + 'static,
    ) -> Self {
        Self {
            control_tx: Some(control_tx),
            wake: Some(Arc::new(wake)),
            writer_rx: Arc::new(Mutex::new(None)),
        }
    }

    // Заглушка используется только тестовыми каналами (`#[cfg(test)]`),
    // поэтому в обычной сборке она выглядит неиспользуемой.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn noop() -> Self {
        Self {
            control_tx: None,
            wake: None,
            writer_rx: Arc::new(Mutex::new(None)),
        }
    }

    pub fn activate(&self, guard_id: &str, epoch: u64) -> std_mpsc::Receiver<std::io::Result<()>> {
        self.send_barrier(guard_id, epoch, true)
    }

    pub fn deactivate(
        &self,
        guard_id: &str,
        epoch: u64,
    ) -> std_mpsc::Receiver<std::io::Result<()>> {
        self.send_barrier(guard_id, epoch, false)
    }

    fn send_barrier(
        &self,
        guard_id: &str,
        epoch: u64,
        activate: bool,
    ) -> std_mpsc::Receiver<std::io::Result<()>> {
        let (reply, receiver) = std_mpsc::sync_channel(1);
        let (writer_reply, writer_receiver) = std_mpsc::sync_channel(1);
        *self
            .writer_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(writer_receiver);
        let barrier = if activate {
            InputGuardBarrier::Activate {
                guard_id: guard_id.to_owned(),
                epoch,
                reply,
                writer_reply,
            }
        } else {
            InputGuardBarrier::Deactivate {
                guard_id: guard_id.to_owned(),
                epoch,
                reply,
                writer_reply,
            }
        };
        let Some(control_tx) = &self.control_tx else {
            let (InputGuardBarrier::Activate {
                reply,
                writer_reply,
                ..
            }
            | InputGuardBarrier::Deactivate {
                reply,
                writer_reply,
                ..
            }) = barrier;
            let _ = writer_reply.send(());
            let _ = reply.send(Ok(()));
            return receiver;
        };
        if control_tx
            .send(crate::pty::actor::PtyIoControlCommand::InputGuardBarrier(
                barrier,
            ))
            .is_err()
        {
            let (reply, receiver) = std_mpsc::sync_channel(1);
            let _ = reply.send(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "pty actor closed",
            )));
            return receiver;
        }
        if let Some(wake) = &self.wake {
            wake();
        }
        receiver
    }

    // Подтверждение барьера писателя нужно только на Windows и в тестах.
    #[cfg_attr(all(unix, not(test)), allow(dead_code))]
    pub fn writer_barrier_confirmed(&self, timeout: Duration) -> bool {
        let receiver = self
            .writer_rx
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        // Without the matching receiver there is no FIFO acknowledgement to confirm.
        receiver.is_some_and(|receiver| receiver.recv_timeout(timeout).is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_matrix_matches_enqueue_and_post_enqueue_rules() {
        let origins = [
            InputOrigin::UserAttach,
            InputOrigin::Synthetic,
            InputOrigin::SyntheticForce {
                audit_id: "audit".into(),
            },
            InputOrigin::RecoveryControl,
            InputOrigin::ActorInternal,
        ];
        for origin in origins {
            for closed in [false, true] {
                for recovery_blocked in [false, true] {
                    for same_epoch in [false, true] {
                        let inner = SyntheticGateInner {
                            closed,
                            recovery_blocked,
                            write_epoch: 7,
                            scope_key: String::new(),
                            guard_id: String::new(),
                            epoch: 0,
                            owner_pid: 0,
                            owner_start_time: 0,
                            active_questions: BTreeSet::new(),
                        };
                        let gate_epoch = if same_epoch { 7 } else { 6 };
                        let expected_now = match &origin {
                            InputOrigin::Synthetic => closed || !same_epoch,
                            InputOrigin::RecoveryControl => recovery_blocked,
                            _ => false,
                        };
                        let expected_enqueue = match &origin {
                            InputOrigin::Synthetic => closed,
                            InputOrigin::RecoveryControl => recovery_blocked,
                            _ => false,
                        };
                        assert_eq!(
                            synthetic_blocked_now(&origin, gate_epoch, &inner),
                            expected_now
                        );
                        assert_eq!(blocks_on_enqueue(&origin, &inner), expected_enqueue);
                    }
                }
            }
        }
    }

    #[test]
    fn production_write_inventory_has_explicit_origins() {
        let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
        let files = [
            "src/pty/actor/unix.rs",
            "src/pty/actor.rs",
            "src/pane.rs",
            "src/terminal/runtime.rs",
            "src/server/pane_input.rs",
            "src/server/headless.rs",
            "src/server/alt_screen_read.rs",
            "src/app/api.rs",
            "src/app/agents.rs",
            "src/app/agent_resume.rs",
            "src/app/api/agents.rs",
            "src/app/api/panes.rs",
        ];
        let unix = std::fs::read_to_string(root.join(files[0])).unwrap();
        let unix_production = unix.split("#[cfg(test)]\nmod tests {").next().unwrap();
        assert_eq!(
            unix_production.matches("self.file.as_ref().write(").count(),
            1
        );
        let write_helper = unix_production
            .split("fn write_gated_locked")
            .nth(1)
            .and_then(|tail| tail.split("fn flush_pending_writes_once").next())
            .unwrap();
        assert!(write_helper.contains("self.file.as_ref().write("));
        assert!(write_helper.contains("self\n            .input_gate"));

        for file in files {
            let source = std::fs::read_to_string(root.join(file)).unwrap();
            let production = source
                .split("#[cfg(test)]\nmod tests {")
                .next()
                .unwrap_or(&source);
            for construction in [
                "PendingWrite {",
                "PtyIoDataCommand::WriteUserInput",
                "PtyIoWriteCommand::Write",
                "PtyIoWriteCommand::SubmissionPart",
            ] {
                for (index, _) in production.match_indices(construction) {
                    let tail = &production[index..];
                    if tail.find('}').is_some_and(|end| tail[..end].contains("..")) {
                        continue;
                    }
                    let text = &production[index..production.len().min(index + 1000)];
                    assert!(text.contains("origin"), "{file}: {text}");
                    assert!(text.contains("gate_epoch"), "{file}: {text}");
                }
            }
            if ![
                "src/pty/actor/unix.rs",
                "src/pty/actor.rs",
                "src/pane.rs",
                "src/terminal/runtime.rs",
                "src/app/api.rs",
                "src/app/agents.rs",
                "src/app/agent_resume.rs",
                "src/app/api/agents.rs",
            ]
            .contains(&file)
            {
                for call in [
                    ".try_send_bytes(",
                    ".try_send_paste(",
                    ".try_send_focus_event(",
                    ".queue_echo_confirmed_submission(",
                    ".queue_user_input_submission(",
                ] {
                    for (index, _) in production.match_indices(call) {
                        let tail = &production[index..];
                        let end = tail.find(");").unwrap_or(tail.len());
                        assert!(
                            tail[..end].contains("InputOrigin::"),
                            "{file}: {}",
                            &tail[..end]
                        );
                    }
                }
            }
        }
        let restore = std::fs::read_to_string(root.join("src/persist/restore.rs")).unwrap();
        let test_module = restore.split("#[cfg(test)]\nmod tests {").nth(1).unwrap();
        assert_eq!(test_module.matches(".try_send_bytes(").count(), 2);
    }

    #[test]
    fn missing_writer_barrier_receiver_is_not_confirmed() {
        let barriers = InputGuardBarriers::noop();
        assert!(!barriers.writer_barrier_confirmed(Duration::ZERO));
    }

    #[test]
    fn noop_barriers_complete_control_and_writer_confirmation() {
        let barriers = InputGuardBarriers::noop();
        barriers
            .activate("g", 1)
            .recv_timeout(Duration::from_millis(200))
            .unwrap()
            .unwrap();
        assert!(barriers.writer_barrier_confirmed(Duration::from_millis(200)));
        barriers
            .deactivate("g", 2)
            .recv_timeout(Duration::from_millis(200))
            .unwrap()
            .unwrap();
        assert!(barriers.writer_barrier_confirmed(Duration::from_millis(200)));
    }

    #[test]
    fn write_epoch_changes_only_when_closed_changes() {
        let gate = SyntheticInputGate::new(1);
        gate.update(|inner| inner.recovery_blocked = true);
        assert_eq!(gate.snapshot().write_epoch, 0);
        gate.update(|inner| inner.closed = true);
        assert_eq!(gate.snapshot().write_epoch, 1);
        gate.update(|inner| inner.closed = true);
        assert_eq!(gate.snapshot().write_epoch, 1);
        gate.update(|inner| inner.closed = false);
        assert_eq!(gate.snapshot().write_epoch, 2);
    }
}
