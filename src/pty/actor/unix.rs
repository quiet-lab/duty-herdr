use std::{
    collections::VecDeque,
    io::{Read, Write},
    os::fd::{AsRawFd, OwnedFd, RawFd},
    sync::{mpsc as std_mpsc, Arc, Mutex},
    time::{Duration, Instant},
};

use bytes::Bytes;
use tokio::sync::mpsc::{self, error::TryRecvError as DataTryRecvError};
use tracing::{debug, warn};

use crate::pty::{
    fd,
    input_guard::{
        guard_cancelled_inflight_error, synthetic_blocked_now, GuardRejectedBeforeEnqueue,
        InputEnqueueError, InputGuardBarrier, InputGuardBarriers, InputOrigin, SyntheticInputGate,
    },
};

// Actor handle methods must call wake_actor() after queuing work. The idle
// timeout is only a fallback for missed wakes; PTY and wake readiness drive
// normal responsiveness.
const ACTOR_IDLE_POLL_MS: i32 = 1000;
const ACTOR_COMMAND_BUFFER: usize = 1024;
const HANDOFF_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ActorState {
    Running,
    Quiesced,
    Released,
}

pub(crate) struct PtyReadResult {
    pub terminal_responses: Vec<Bytes>,
}

impl PtyReadResult {
    #[cfg(test)]
    pub(crate) fn empty() -> Self {
        Self {
            terminal_responses: Vec::new(),
        }
    }
}

type ReadCallback = Box<dyn FnMut(&[u8]) -> PtyReadResult + Send + 'static>;
type ReaderExitCallback = Box<dyn FnOnce() + Send + 'static>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PtyResize {
    rows: u16,
    cols: u16,
    cell_width_px: u32,
    cell_height_px: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PtyResizeRequest {
    resize: PtyResize,
    terminal_responses: Vec<Bytes>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct PtyNudgeRequest {
    resize: PtyResize,
    /// The child enabled DEC mode 2048 and learns its size from in-band
    /// reports instead of SIGWINCH.
    in_band_size_reports: bool,
}

/// In-band size report (DEC mode 2048) encoded by libghostty-vt, the same
/// bytes the terminal sends on resize.
pub(crate) fn in_band_size_report(
    rows: u16,
    cols: u16,
    cell_width_px: u32,
    cell_height_px: u32,
) -> Option<Bytes> {
    crate::ghostty::encode_in_band_size_report(rows, cols, cell_width_px, cell_height_px)
        .map(Bytes::from)
}

#[derive(Default)]
struct SharedPtyControls {
    resize: Option<PtyResizeRequest>,
    nudge: Option<PtyNudgeRequest>,
    terminal_responses: Vec<Bytes>,
}

pub(crate) struct PtyIoActorConfig {
    pub pane_id: u32,
    pub master_fd: OwnedFd,
    pub initially_quiesced: bool,
    pub on_read: ReadCallback,
    pub on_reader_exit: Option<ReaderExitCallback>,
}

pub(crate) enum PtyIoDataCommand {
    WriteUserInput {
        bytes: Bytes,
        origin: InputOrigin,
        gate_epoch: u64,
    },
    SubmitUserInput {
        text: Bytes,
        enter: Bytes,
        delay: Duration,
        echo: Option<SubmissionEcho>,
        reply: std_mpsc::Sender<std::io::Result<()>>,
        origin: InputOrigin,
        gate_epoch: u64,
    },
}

/// Confirms on screen that submitted text reached the program before Enter is written.
///
/// The probe runs on the actor thread right after a PTY read has been parsed into the
/// terminal, so the wait is driven by child output, not by a clock. `timeout` only bounds
/// how long one write may stay unconfirmed; it never delays a confirmed submission.
///
/// User input keeps flowing to the PTY while the echo is awaited, see
/// `PtyIoActorRunner::drain_user_input_during_submission`.
pub(crate) struct SubmissionEcho {
    /// Returns how many new copies of the text are on screen compared with the moment
    /// before the first write; zero means not echoed yet.
    pub(crate) probe: Box<dyn FnMut() -> usize + Send + 'static>,
    pub(crate) timeout: Duration,
    /// How many times the text is written again after an unconfirmed attempt.
    pub(crate) retries: u8,
}

/// Error payload for a submission that was not confirmed on screen; Enter was not written.
#[derive(Debug)]
pub(crate) struct SubmissionEchoMissing {
    pub(crate) attempts: u8,
    /// The text appeared more than once after a retry: the program echoed the first write
    /// late, so its input line holds the text twice.
    pub(crate) doubled: bool,
}

impl std::fmt::Display for SubmissionEchoMissing {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.doubled {
            write!(
                f,
                "submitted text appeared on screen twice after {} attempts (the first write \
                 was echoed late); Enter was not sent",
                self.attempts
            )
        } else {
            write!(
                f,
                "submitted text did not appear on screen after {} attempt(s); Enter was not sent",
                self.attempts
            )
        }
    }
}

impl std::error::Error for SubmissionEchoMissing {}

pub(crate) enum PtyIoControlCommand {
    InputGuardBarrier(InputGuardBarrier),
    BeginHandoff(std_mpsc::Sender<std::io::Result<()>>),
    DuplicateForHandoff(std_mpsc::Sender<std::io::Result<RawFd>>),
    ForegroundProcessGroup(std_mpsc::Sender<Option<u32>>),
    RollbackHandoff(std_mpsc::Sender<std::io::Result<()>>),
    ReleaseAfterCommit(std_mpsc::Sender<std::io::Result<()>>),
    /// Expires the current echo wait as if its deadline had passed, so tests step through
    /// retries without waiting on the clock.
    #[cfg(test)]
    ExpireSubmissionEcho,
    Shutdown,
}

#[derive(Clone)]
pub(crate) struct PtyIoActorHandle {
    data_tx: mpsc::Sender<PtyIoDataCommand>,
    control_tx: std_mpsc::Sender<PtyIoControlCommand>,
    wake: fd::WakeWriter,
    user_writes: Arc<Mutex<UserWriteGate>>,
    controls: Arc<Mutex<SharedPtyControls>>,
    response_order: Arc<Mutex<()>>,
    input_guard: crate::platform::PtyInputGuard,
    input_gate: Arc<SyntheticInputGate>,
}

#[derive(Debug)]
struct UserWriteGate {
    accepting: bool,
}

impl PtyIoActorHandle {
    pub(crate) fn validate_input_submission(&self, bytes: &[u8]) -> std::io::Result<()> {
        self.input_guard.validate(bytes)
    }

    pub(crate) fn try_write_user_input(
        &self,
        bytes: Bytes,
        origin: InputOrigin,
    ) -> Result<(), InputEnqueueError> {
        crate::pty::input_guard::audit_forced_origin(&origin);
        let user_writes = self
            .user_writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !user_writes.accepting {
            return Err(InputEnqueueError::Closed(bytes));
        }
        let inner = self
            .input_gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if crate::pty::input_guard::blocks_on_enqueue(&origin, &inner) {
            return Err(InputEnqueueError::GuardRejectedBeforeEnqueue);
        }
        let gate_epoch = inner.write_epoch;
        match self.data_tx.try_send(PtyIoDataCommand::WriteUserInput {
            bytes,
            origin,
            gate_epoch,
        }) {
            Ok(()) => {
                drop(inner);
                drop(user_writes);
                self.wake_actor();
                Ok(())
            }
            Err(mpsc::error::TrySendError::Full(PtyIoDataCommand::WriteUserInput {
                bytes,
                ..
            })) => Err(InputEnqueueError::Full(bytes)),
            Err(mpsc::error::TrySendError::Closed(PtyIoDataCommand::WriteUserInput {
                bytes,
                ..
            })) => Err(InputEnqueueError::Closed(bytes)),
            Err(_) => unreachable!("queued write returned another command"),
        }
    }

    /// Writes `text`, waits `delay`, then writes `enter`. Agent prompts use the echo-confirmed
    /// variant; the fixed pause stays covered by the actor tests.
    #[cfg(test)]
    pub(crate) fn queue_user_input_submission(
        &self,
        text: Bytes,
        enter: Bytes,
        delay: Duration,
        origin: InputOrigin,
    ) -> std::io::Result<std_mpsc::Receiver<std::io::Result<()>>> {
        self.queue_submission(text, enter, delay, None, origin)
    }

    /// Writes `text`, then writes `enter` as soon as `echo` confirms the text on screen.
    pub(crate) fn queue_echo_confirmed_submission(
        &self,
        text: Bytes,
        enter: Bytes,
        echo: SubmissionEcho,
        origin: InputOrigin,
    ) -> std::io::Result<std_mpsc::Receiver<std::io::Result<()>>> {
        self.queue_submission(text, enter, Duration::ZERO, Some(echo), origin)
    }

    fn queue_submission(
        &self,
        text: Bytes,
        enter: Bytes,
        delay: Duration,
        echo: Option<SubmissionEcho>,
        origin: InputOrigin,
    ) -> std::io::Result<std_mpsc::Receiver<std::io::Result<()>>> {
        let user_writes = self
            .user_writes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !user_writes.accepting {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "pty actor closed",
            ));
        }
        crate::pty::input_guard::audit_forced_origin(&origin);
        let inner = self
            .input_gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if crate::pty::input_guard::blocks_on_enqueue(&origin, &inner) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                GuardRejectedBeforeEnqueue,
            ));
        }
        let gate_epoch = inner.write_epoch;
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.data_tx
            .try_send(PtyIoDataCommand::SubmitUserInput {
                text,
                enter,
                delay,
                echo,
                reply: reply_tx,
                origin,
                gate_epoch,
            })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => {
                    std::io::Error::new(std::io::ErrorKind::WouldBlock, "pty input queue is full")
                }
                mpsc::error::TrySendError::Closed(_) => {
                    std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty actor closed")
                }
            })?;
        drop(inner);
        drop(user_writes);
        self.wake_actor();
        Ok(reply_rx)
    }

    pub(crate) fn input_gate(&self) -> Arc<SyntheticInputGate> {
        Arc::clone(&self.input_gate)
    }

    pub(crate) fn input_guard_barriers(&self) -> InputGuardBarriers {
        let this = self.clone();
        InputGuardBarriers::new(self.control_tx.clone(), move || this.wake_actor())
    }

    pub(crate) fn write_terminal_response(&self, response: impl FnOnce() -> Option<Bytes>) {
        let _order = self
            .response_order
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(bytes) = response() else {
            return;
        };
        if !bytes.is_empty() {
            self.controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .terminal_responses
                .push(bytes);
            self.wake_actor();
        }
    }

    pub(crate) fn resize(
        &self,
        rows: u16,
        cols: u16,
        cell_width_px: u32,
        cell_height_px: u32,
        terminal_responses: Vec<Bytes>,
    ) {
        {
            let mut controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            controls.resize = Some(PtyResizeRequest {
                resize: PtyResize {
                    rows,
                    cols,
                    cell_width_px,
                    cell_height_px,
                },
                terminal_responses,
            });
        }
        self.wake_actor();
    }

    pub(crate) fn nudge_child_redraw_after_handoff(
        &self,
        rows: u16,
        cols: u16,
        cell_width_px: u32,
        cell_height_px: u32,
        in_band_size_reports: bool,
    ) {
        {
            let mut controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            controls.nudge = Some(PtyNudgeRequest {
                resize: PtyResize {
                    rows,
                    cols,
                    cell_width_px,
                    cell_height_px,
                },
                in_band_size_reports,
            });
        }
        self.wake_actor();
    }

    pub(crate) fn begin_handoff(&self, timeout: Duration) -> std::io::Result<()> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !user_writes.accepting {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::WouldBlock,
                    "PTY handoff is already in progress",
                ));
            }
            user_writes.accepting = false;
            if self
                .control_tx
                .send(PtyIoControlCommand::BeginHandoff(reply_tx))
                .is_err()
            {
                user_writes.accepting = true;
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "pty actor closed",
                ));
            }
            self.wake_actor();
        }
        match reply_rx.recv_timeout(timeout) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(err)) => {
                let _ = self.rollback_handoff();
                Err(err)
            }
            Err(_) => {
                let _ = self.rollback_handoff();
                Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out waiting for PTY actor to quiesce",
                ))
            }
        }
    }

    pub(crate) fn duplicate_for_handoff(&self) -> std::io::Result<RawFd> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::DuplicateForHandoff(reply_tx))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty actor closed"))?;
        self.wake_actor();
        reply_rx.recv_timeout(Duration::from_secs(1)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for PTY handoff duplicate",
            )
        })?
    }

    pub(crate) fn foreground_process_group_id(&self) -> Option<u32> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::ForegroundProcessGroup(reply_tx))
            .ok()?;
        self.wake_actor();
        reply_rx.recv_timeout(Duration::from_secs(1)).ok()?
    }

    pub(crate) fn rollback_handoff(&self) -> std::io::Result<()> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::RollbackHandoff(reply_tx))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty actor closed"))?;
        self.wake_actor();
        let result = reply_rx.recv_timeout(Duration::from_secs(1)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for PTY handoff rollback",
            )
        })?;
        if result.is_ok() {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            user_writes.accepting = true;
        }
        result
    }

    pub(crate) fn release_after_commit(&self) -> std::io::Result<()> {
        {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            user_writes.accepting = false;
        }
        let (reply_tx, reply_rx) = std_mpsc::channel();
        self.control_tx
            .send(PtyIoControlCommand::ReleaseAfterCommit(reply_tx))
            .map_err(|_| std::io::Error::new(std::io::ErrorKind::BrokenPipe, "pty actor closed"))?;
        self.wake_actor();
        reply_rx.recv_timeout(Duration::from_secs(1)).map_err(|_| {
            std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "timed out waiting for PTY actor release",
            )
        })?
    }

    pub(crate) fn shutdown(&self) {
        {
            let mut user_writes = self
                .user_writes
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            user_writes.accepting = false;
        }
        if self.control_tx.send(PtyIoControlCommand::Shutdown).is_ok() {
            self.wake_actor();
        }
    }

    /// Steps the active echo wait past its deadline; see `ExpireSubmissionEcho`.
    #[cfg(test)]
    pub(crate) fn expire_submission_echo(&self) {
        if self
            .control_tx
            .send(PtyIoControlCommand::ExpireSubmissionEcho)
            .is_ok()
        {
            self.wake_actor();
        }
    }

    fn wake_actor(&self) {
        if let Err(err) = self.wake.wake() {
            debug!(err = %err, "failed to wake PTY actor");
        }
    }
}

pub(crate) struct PtyIoActor;

impl PtyIoActor {
    pub(crate) fn spawn(config: PtyIoActorConfig) -> std::io::Result<PtyIoActorHandle> {
        Self::spawn_inner(config, None)
    }

    fn spawn_inner(
        config: PtyIoActorConfig,
        poll_observer: Option<std_mpsc::Sender<()>>,
    ) -> std::io::Result<PtyIoActorHandle> {
        fd::set_cloexec(config.master_fd.as_raw_fd())?;
        fd::set_nonblocking(config.master_fd.as_raw_fd())?;

        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (control_tx, control_rx) = std_mpsc::channel();
        let wake_pipe = fd::create_wake_pipe()?;
        let user_writes = Arc::new(Mutex::new(UserWriteGate {
            accepting: !config.initially_quiesced,
        }));
        let controls = Arc::new(Mutex::new(SharedPtyControls::default()));
        let response_order = Arc::new(Mutex::new(()));
        let input_gate = SyntheticInputGate::new(config.pane_id);
        let file = Arc::new(std::fs::File::from(config.master_fd));
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake: wake_pipe.writer,
            user_writes,
            controls: Arc::clone(&controls),
            response_order: Arc::clone(&response_order),
            input_guard: crate::platform::PtyInputGuard::new(&file),
            input_gate: Arc::clone(&input_gate),
        };

        let mut runner = PtyIoActorRunner {
            pane_id: config.pane_id,
            file,
            data_rx,
            control_rx,
            state: if config.initially_quiesced {
                ActorState::Quiesced
            } else {
                ActorState::Running
            },
            pending_writes: VecDeque::new(),
            current_write_offset: 0,
            active_submission: None,
            deferred_data_command: None,
            replayed_data_commands: VecDeque::new(),
            pending_handoff: None,
            wake_read_fd: wake_pipe.read_fd,
            controls,
            response_order,
            input_gate,
            on_read: config.on_read,
            on_reader_exit: config.on_reader_exit,
            poll_observer,
        };
        std::thread::Builder::new()
            .name(format!("herdr-pty-{}", config.pane_id))
            .spawn(move || runner.run())
            .map_err(|err| std::io::Error::other(err.to_string()))?;

        Ok(handle)
    }

    #[cfg(test)]
    fn spawn_with_poll_observer(
        config: PtyIoActorConfig,
        poll_observer: std_mpsc::Sender<()>,
    ) -> std::io::Result<PtyIoActorHandle> {
        Self::spawn_inner(config, Some(poll_observer))
    }
}

struct PtyIoActorRunner {
    pane_id: u32,
    file: Arc<std::fs::File>,
    data_rx: mpsc::Receiver<PtyIoDataCommand>,
    control_rx: std_mpsc::Receiver<PtyIoControlCommand>,
    state: ActorState,
    pending_writes: VecDeque<PendingWrite>,
    current_write_offset: usize,
    active_submission: Option<ActiveSubmission>,
    /// A data command taken off the queue while a submission was active that has to wait
    /// for it; it runs before anything still queued.
    deferred_data_command: Option<PtyIoDataCommand>,
    replayed_data_commands: VecDeque<PtyIoDataCommand>,
    pending_handoff: Option<std_mpsc::Sender<std::io::Result<()>>>,
    wake_read_fd: OwnedFd,
    controls: Arc<Mutex<SharedPtyControls>>,
    response_order: Arc<Mutex<()>>,
    input_gate: Arc<SyntheticInputGate>,
    on_read: ReadCallback,
    on_reader_exit: Option<ReaderExitCallback>,
    poll_observer: Option<std_mpsc::Sender<()>>,
}

struct ActiveSubmission {
    text: Bytes,
    enter: Bytes,
    delay: Duration,
    echo: Option<SubmissionEcho>,
    attempts: u8,
    phase: SubmissionPhase,
    reply: std_mpsc::Sender<std::io::Result<()>>,
    origin: InputOrigin,
    gate_epoch: u64,
}

#[derive(Debug, PartialEq, Eq)]
struct PendingWrite {
    bytes: Bytes,
    boundary: Option<SubmissionBoundary>,
    origin: InputOrigin,
    gate_epoch: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SubmissionBoundary {
    Text,
    Enter,
}

enum SubmissionPhase {
    WritingText,
    WaitingUntil(Instant),
    /// Text is written; Enter waits for the echo probe, bounded by this deadline.
    AwaitingEcho(Instant),
    WritingEnter,
}

impl PtyIoActorRunner {
    fn enqueue_write(&mut self, bytes: Bytes, origin: InputOrigin, gate_epoch: u64) {
        if !bytes.is_empty() {
            self.pending_writes.push_back(PendingWrite {
                bytes,
                boundary: None,
                origin,
                gate_epoch,
            });
        }
    }

    fn enqueue_submission_write(
        &mut self,
        bytes: Bytes,
        boundary: SubmissionBoundary,
        origin: InputOrigin,
        gate_epoch: u64,
    ) {
        if !bytes.is_empty() {
            self.pending_writes.push_back(PendingWrite {
                bytes,
                boundary: Some(boundary),
                origin,
                gate_epoch,
            });
        }
    }

    fn run(&mut self) {
        let mut should_exit = false;
        while !should_exit {
            should_exit = self.drain_commands();
            if should_exit || self.state == ActorState::Released {
                break;
            }

            self.apply_pending_controls();
            let submission_was_active = self.active_submission.is_some();

            if !self.pending_writes.is_empty() {
                match self.flush_pending_writes_once() {
                    Ok(Some(boundary)) => self.complete_submission_boundary(boundary),
                    Ok(None) => {}
                    Err(err) => {
                        self.fail_active_submission(err);
                        break;
                    }
                }
            }
            self.schedule_submission_enter();
            // Commands queued behind a submission that just completed already had their wake
            // drained; take them now instead of sleeping until the idle poll.
            if self.active_submission.is_none()
                && (submission_was_active || self.pending_handoff.is_some())
            {
                continue;
            }

            if let Some(poll_observer) = &self.poll_observer {
                let _ = poll_observer.send(());
            }

            match fd::poll_pty_and_wake(
                self.file.as_raw_fd(),
                self.wake_read_fd.as_raw_fd(),
                self.state == ActorState::Running,
                !self.pending_writes.is_empty(),
                self.poll_timeout_ms(),
            ) {
                Ok(readiness) => {
                    if readiness.wake_ready {
                        if let Err(err) = fd::drain_wake_fd(self.wake_read_fd.as_raw_fd()) {
                            debug!(pane = self.pane_id, err = %err, "PTY actor wake drain failed");
                            break;
                        }
                        continue;
                    }
                    if self.state == ActorState::Running
                        && readiness.pty_read_ready
                        && !self.read_once()
                    {
                        break;
                    }
                    if readiness.pty_read_ready {
                        self.observe_submission_echo();
                    }
                    if readiness.pty_write_ready && !self.pending_writes.is_empty() {
                        match self.flush_pending_writes_once() {
                            Ok(Some(boundary)) => self.complete_submission_boundary(boundary),
                            Ok(None) => {}
                            Err(err) => {
                                self.fail_active_submission(err);
                                break;
                            }
                        }
                    }
                }
                Err(err) => {
                    debug!(pane = self.pane_id, err = %err, "PTY actor poll failed");
                    break;
                }
            }
        }

        self.close_input_queue();
        if let Some(on_reader_exit) = self.on_reader_exit.take() {
            on_reader_exit();
        }
        debug!(pane = self.pane_id, "PTY actor exiting");
    }

    fn drain_commands(&mut self) -> bool {
        if self.drain_control_commands() {
            return true;
        }
        if let Some(submission) = self.active_submission.as_ref() {
            if submission.echo.is_some()
                && self.pending_handoff.is_none()
                && self.deferred_data_command.is_none()
            {
                self.drain_user_input_during_submission();
            }
            return false;
        }
        if let Some(reply) = self.pending_handoff.take() {
            self.defer_or_begin_handoff(reply);
            return false;
        }
        self.drain_data_commands()
    }

    fn drain_control_commands(&mut self) -> bool {
        let mut should_exit = false;
        loop {
            match self.control_rx.try_recv() {
                Ok(command) => {
                    if self.handle_control_command(command) {
                        should_exit = true;
                        break;
                    }
                }
                Err(std_mpsc::TryRecvError::Empty) => break,
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    should_exit = true;
                    break;
                }
            }
        }
        should_exit
    }

    /// Takes the deferred command first so queue order is kept.
    fn try_next_data_command(&mut self) -> Result<PtyIoDataCommand, DataTryRecvError> {
        match self.deferred_data_command.take() {
            Some(command) => Ok(command),
            None => match self.replayed_data_commands.pop_front() {
                Some(command) => Ok(command),
                None => self.data_rx.try_recv(),
            },
        }
    }

    fn command_origin(command: &PtyIoDataCommand) -> (&InputOrigin, u64) {
        match command {
            PtyIoDataCommand::WriteUserInput {
                origin, gate_epoch, ..
            }
            | PtyIoDataCommand::SubmitUserInput {
                origin, gate_epoch, ..
            } => (origin, *gate_epoch),
        }
    }

    fn command_blocked(&self, command: &PtyIoDataCommand) -> bool {
        let (origin, gate_epoch) = Self::command_origin(command);
        let inner = self
            .input_gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        synthetic_blocked_now(origin, gate_epoch, &inner)
    }

    fn reject_command_in_flight(&self, command: PtyIoDataCommand) {
        match command {
            PtyIoDataCommand::SubmitUserInput { reply, .. } => {
                let _ = reply.send(Err(guard_cancelled_inflight_error()));
            }
            PtyIoDataCommand::WriteUserInput { .. } => {
                debug!(
                    pane = self.pane_id,
                    "discarded gated fire-and-forget PTY user input"
                );
            }
        }
    }

    fn active_submission_blocked(&self) -> bool {
        let Some(submission) = &self.active_submission else {
            return false;
        };
        let inner = self
            .input_gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        synthetic_blocked_now(&submission.origin, submission.gate_epoch, &inner)
    }

    fn cancel_active_submission_by_guard(&mut self) -> bool {
        if !self.active_submission_blocked() {
            return false;
        }
        self.cancel_active_submission_now();
        true
    }

    fn cancel_active_submission_now(&mut self) {
        let removes_current_write = self
            .pending_writes
            .front()
            .is_some_and(|write| write.boundary.is_some());
        self.pending_writes.retain(|write| write.boundary.is_none());
        if removes_current_write {
            self.current_write_offset = 0;
        }
        if let Some(submission) = self.active_submission.take() {
            let _ = submission.reply.send(Err(guard_cancelled_inflight_error()));
        }
    }

    /// Writes user input that arrives while an echo-confirmed submission waits for its echo.
    ///
    /// The echo wait is bounded by seconds, not by the fixed 300 ms pause, so holding keys
    /// back for it would freeze the pane, Ctrl-C included. User bytes are queued behind the
    /// submitted text and go out at once; the submission keeps waiting for its echo. If the
    /// user clears the input line, the echo does not come, the text is written once more
    /// and Enter is withheld unless that copy is echoed. The first queued command that is not
    /// plain user input (another submission) stops the drain and waits in
    /// `deferred_data_command`, so later input stays ordered behind it. A closed queue is left
    /// for the regular drain after the submission completes.
    fn drain_user_input_during_submission(&mut self) {
        loop {
            let next = match self.replayed_data_commands.pop_front() {
                Some(command) => Ok(command),
                None => self.data_rx.try_recv(),
            };
            match next {
                Ok(command) if self.command_blocked(&command) => {
                    self.reject_command_in_flight(command);
                    self.cancel_active_submission_by_guard();
                    break;
                }
                Ok(PtyIoDataCommand::WriteUserInput {
                    bytes,
                    origin,
                    gate_epoch,
                }) => {
                    if self.state == ActorState::Running {
                        self.enqueue_write(bytes, origin, gate_epoch);
                    }
                }
                Ok(command) => {
                    self.deferred_data_command = Some(command);
                    break;
                }
                Err(DataTryRecvError::Empty | DataTryRecvError::Disconnected) => break,
            }
        }
    }

    fn drain_data_commands(&mut self) -> bool {
        let mut should_exit = false;
        loop {
            match self.try_next_data_command() {
                Ok(command) => {
                    if self.handle_data_command(command) {
                        should_exit = true;
                        break;
                    }
                    if self.active_submission.is_some() {
                        break;
                    }
                }
                Err(DataTryRecvError::Empty) => break,
                Err(DataTryRecvError::Disconnected) => {
                    should_exit = true;
                    break;
                }
            }
        }
        should_exit
    }

    fn handle_data_command(&mut self, command: PtyIoDataCommand) -> bool {
        self.cancel_active_submission_by_guard();
        if self.command_blocked(&command) {
            self.reject_command_in_flight(command);
            return false;
        }
        match command {
            PtyIoDataCommand::WriteUserInput {
                bytes,
                origin,
                gate_epoch,
            } => {
                if let InputOrigin::SyntheticForce { audit_id } = &origin {
                    warn!(
                        pane = self.pane_id,
                        audit_id, "forced synthetic PTY input command"
                    );
                }
                if self.state == ActorState::Running {
                    self.enqueue_write(bytes, origin, gate_epoch);
                }
            }
            PtyIoDataCommand::SubmitUserInput {
                text,
                enter,
                delay,
                echo,
                reply,
                origin,
                gate_epoch,
            } => {
                if let InputOrigin::SyntheticForce { audit_id } = &origin {
                    warn!(
                        pane = self.pane_id,
                        audit_id, "forced synthetic PTY submission command"
                    );
                }
                if self.state == ActorState::Running {
                    let phase = if text.is_empty() {
                        SubmissionPhase::WaitingUntil(Instant::now() + delay)
                    } else {
                        self.enqueue_submission_write(
                            text.clone(),
                            SubmissionBoundary::Text,
                            origin.clone(),
                            gate_epoch,
                        );
                        SubmissionPhase::WritingText
                    };
                    // Empty text has nothing to confirm on screen.
                    let echo = echo.filter(|_| !text.is_empty());
                    self.active_submission = Some(ActiveSubmission {
                        text,
                        enter,
                        delay,
                        echo,
                        attempts: 1,
                        phase,
                        reply,
                        origin,
                        gate_epoch,
                    });
                } else {
                    let _ = reply.send(Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "pty actor is not accepting input",
                    )));
                }
            }
        }
        false
    }

    fn handle_control_command(&mut self, command: PtyIoControlCommand) -> bool {
        match command {
            PtyIoControlCommand::InputGuardBarrier(barrier) => {
                self.handle_input_guard_barrier(barrier);
            }
            PtyIoControlCommand::BeginHandoff(reply) => {
                self.defer_or_begin_handoff(reply);
            }
            PtyIoControlCommand::DuplicateForHandoff(reply) => {
                let result = if self.state == ActorState::Quiesced {
                    fd::duplicate_cloexec_fd(self.file.as_raw_fd())
                } else {
                    Err(std::io::Error::other(
                        "PTY actor must be quiesced before handoff duplication",
                    ))
                };
                let _ = reply.send(result);
            }
            PtyIoControlCommand::ForegroundProcessGroup(reply) => {
                let result =
                    crate::platform::foreground_process_group_id_for_tty_fd(self.file.as_raw_fd());
                let _ = reply.send(result);
            }
            PtyIoControlCommand::RollbackHandoff(reply) => {
                self.pending_handoff.take();
                let result = if self.state == ActorState::Released {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "PTY actor was released before handoff rollback",
                    ))
                } else {
                    self.state = ActorState::Running;
                    Ok(())
                };
                let _ = reply.send(result);
            }
            PtyIoControlCommand::ReleaseAfterCommit(reply) => {
                self.state = ActorState::Released;
                self.pending_writes.clear();
                let _ = reply.send(Ok(()));
                return true;
            }
            #[cfg(test)]
            PtyIoControlCommand::ExpireSubmissionEcho => {
                if matches!(
                    self.active_submission.as_ref().map(|s| &s.phase),
                    Some(SubmissionPhase::AwaitingEcho(_))
                ) {
                    self.expire_submission_echo();
                }
            }
            PtyIoControlCommand::Shutdown => return true,
        }
        false
    }

    fn handle_input_guard_barrier(&mut self, barrier: InputGuardBarrier) {
        let (activate, guard_id, epoch, reply, writer_reply) = match barrier {
            InputGuardBarrier::Activate {
                guard_id,
                epoch,
                reply,
                writer_reply,
            } => (true, guard_id, epoch, reply, writer_reply),
            InputGuardBarrier::Deactivate {
                guard_id,
                epoch,
                reply,
                writer_reply,
            } => (false, guard_id, epoch, reply, writer_reply),
        };
        let snapshot = self.input_gate.snapshot();
        let cancel_active = self.active_submission.as_ref().is_some_and(|submission| {
            matches!(submission.origin, InputOrigin::Synthetic)
                && (activate || submission.gate_epoch != snapshot.write_epoch)
                || synthetic_blocked_now(&submission.origin, submission.gate_epoch, &snapshot)
        });
        if cancel_active {
            self.cancel_active_submission_now();
        }
        let removes_current_write = self.pending_writes.front().is_some_and(|write| {
            if matches!(write.origin, InputOrigin::Synthetic) && !activate {
                write.gate_epoch != snapshot.write_epoch
            } else {
                synthetic_blocked_now(&write.origin, write.gate_epoch, &snapshot)
            }
        });
        self.pending_writes.retain(|write| {
            let blocked = if matches!(write.origin, InputOrigin::Synthetic) && !activate {
                write.gate_epoch != snapshot.write_epoch
            } else {
                synthetic_blocked_now(&write.origin, write.gate_epoch, &snapshot)
            };
            if blocked {
                debug!(pane = self.pane_id, "discarded gated pending PTY write");
            }
            !blocked
        });
        if removes_current_write {
            self.current_write_offset = 0;
        }

        let mut replay = Vec::new();
        if let Some(command) = self.deferred_data_command.take() {
            replay.push(command);
        }
        while let Ok(command) = self.data_rx.try_recv() {
            replay.push(command);
        }
        let mut retained = VecDeque::with_capacity(replay.len());
        for command in replay {
            let (origin, gate_epoch) = Self::command_origin(&command);
            let blocked = if matches!(origin, InputOrigin::Synthetic) && !activate {
                gate_epoch != snapshot.write_epoch
            } else {
                synthetic_blocked_now(origin, gate_epoch, &snapshot)
            };
            if blocked {
                debug!(pane = self.pane_id, "discarded gated queued PTY command");
                self.reject_command_in_flight(command);
            } else {
                retained.push_back(command);
            }
        }
        self.replayed_data_commands = retained;
        while self.active_submission.is_none() {
            let Some(command) = self.replayed_data_commands.pop_front() else {
                break;
            };
            self.handle_data_command(command);
        }
        if self.active_submission.is_some() {
            self.drain_user_input_during_submission();
        }
        let _ = reply.send(Ok(()));
        let _ = writer_reply.send(());
        debug!(
            pane = self.pane_id,
            guard_id, epoch, activate, "processed PTY input guard barrier"
        );
    }

    fn defer_or_begin_handoff(&mut self, reply: std_mpsc::Sender<std::io::Result<()>>) {
        if self.active_submission.is_none() {
            self.drain_pre_quiesce_commands();
        }
        if self.active_submission.is_some() {
            self.pending_handoff = Some(reply);
        } else {
            let result = self.begin_handoff();
            let _ = reply.send(result);
        }
    }

    fn begin_handoff(&mut self) -> std::io::Result<()> {
        self.drain_pre_quiesce_commands();
        if self.active_submission.is_some() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WouldBlock,
                "PTY input submission is still in progress",
            ));
        }
        self.apply_pending_controls();
        if self.state == ActorState::Released {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "PTY actor was released before handoff quiesce",
            ));
        }
        let deadline = Instant::now() + HANDOFF_DRAIN_TIMEOUT;
        let _ = self.flush_pending_writes_once()?;
        while !self.pending_writes.is_empty() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::TimedOut,
                    "timed out draining PTY writes before handoff",
                ));
            }
            let timeout_ms = remaining.as_millis().min(i32::MAX as u128) as i32;
            let readiness = fd::poll_pty_and_wake(
                self.file.as_raw_fd(),
                self.wake_read_fd.as_raw_fd(),
                true,
                true,
                timeout_ms,
            )?;
            if readiness.wake_ready {
                fd::drain_wake_fd(self.wake_read_fd.as_raw_fd())?;
            }
            if readiness.pty_read_ready && !self.read_once() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "PTY closed while draining writes before handoff",
                ));
            }
            if readiness.pty_write_ready {
                let _ = self.flush_pending_writes_once()?;
            }
        }
        self.state = ActorState::Quiesced;
        Ok(())
    }

    fn drain_pre_quiesce_commands(&mut self) {
        while let Ok(command) = self.try_next_data_command() {
            if self.handle_data_command(command) {
                break;
            }
            if self.active_submission.is_some() {
                break;
            }
        }
    }

    fn apply_pending_controls(&mut self) {
        let (resize, nudge, terminal_responses) = {
            let mut controls = self
                .controls
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (
                controls.resize.take(),
                controls.nudge.take(),
                std::mem::take(&mut controls.terminal_responses),
            )
        };
        if self.state == ActorState::Released {
            return;
        }
        if let Some(request) = resize.as_ref() {
            self.resize(request.resize);
            self.enqueue_terminal_responses(request.terminal_responses.clone());
        }
        if let Some(mut nudge) = nudge {
            // The nudge was requested with the size current at that moment; a
            // resize taken in the same batch is newer and must stay final.
            if let Some(request) = resize.as_ref() {
                nudge.resize = request.resize;
            }
            self.nudge(nudge);
        }
        self.enqueue_terminal_responses(terminal_responses);
    }

    fn read_once(&mut self) -> bool {
        let mut buf = [0u8; 8192];
        match self.file.as_ref().read(&mut buf) {
            Ok(0) => false,
            Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => true,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => true,
            Err(err) => {
                debug!(pane = self.pane_id, err = %err, "PTY actor read failed");
                false
            }
            Ok(n) => {
                let response_order = Arc::clone(&self.response_order);
                let _order = response_order
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let result = (self.on_read)(&buf[..n]);
                self.controls
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .terminal_responses
                    .extend(result.terminal_responses);
                drop(_order);
                let terminal_responses = std::mem::take(
                    &mut self
                        .controls
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .terminal_responses,
                );
                self.enqueue_terminal_responses(terminal_responses);
                true
            }
        }
    }

    fn enqueue_terminal_responses(&mut self, terminal_responses: Vec<Bytes>) {
        if self.state == ActorState::Released {
            return;
        }
        for bytes in terminal_responses {
            self.enqueue_write(bytes, InputOrigin::ActorInternal, 0);
        }
    }

    fn complete_submission_boundary(&mut self, boundary: SubmissionBoundary) {
        match boundary {
            SubmissionBoundary::Text => {
                let Some(submission) = self.active_submission.as_mut() else {
                    return;
                };
                debug_assert!(matches!(submission.phase, SubmissionPhase::WritingText));
                if let Some(timeout) = submission.echo.as_ref().map(|echo| echo.timeout) {
                    submission.phase = SubmissionPhase::AwaitingEcho(Instant::now() + timeout);
                    // The echo may already have been parsed while the write was draining.
                    self.observe_submission_echo();
                } else {
                    submission.phase =
                        SubmissionPhase::WaitingUntil(Instant::now() + submission.delay);
                }
            }
            SubmissionBoundary::Enter => {
                let Some(submission) = self.active_submission.take() else {
                    return;
                };
                debug_assert!(matches!(submission.phase, SubmissionPhase::WritingEnter));
                let _ = submission.reply.send(Ok(()));
            }
        }
    }

    /// Writes Enter once the echo probe sees the submitted text on screen.
    ///
    /// After a retry the program may echo both writes: the first one late, then the copy.
    /// Two or more new copies mean the input line holds the text twice, so Enter is withheld
    /// and the submission fails instead of sending the doubled text. A first attempt that
    /// shows several copies (a short text also printed by the program) still confirms.
    fn observe_submission_echo(&mut self) {
        let Some(submission) = self.active_submission.as_mut() else {
            return;
        };
        if !matches!(submission.phase, SubmissionPhase::AwaitingEcho(_)) {
            return;
        }
        let Some(echo) = submission.echo.as_mut() else {
            return;
        };
        let copies = (echo.probe)();
        if copies == 0 {
            return;
        }
        if submission.attempts > 1 && copies > 1 {
            if let Some(submission) = self.active_submission.take() {
                warn!(
                    pane = self.pane_id,
                    attempts = submission.attempts,
                    "submitted text appeared twice after a retry; Enter withheld"
                );
                let _ = submission
                    .reply
                    .send(Err(std::io::Error::other(SubmissionEchoMissing {
                        attempts: submission.attempts,
                        doubled: true,
                    })));
            }
            return;
        }
        self.start_submission_enter();
    }

    fn start_submission_enter(&mut self) {
        if self.active_submission_blocked() {
            self.cancel_active_submission_now();
            return;
        }
        let Some(submission) = self.active_submission.as_mut() else {
            return;
        };
        if submission.enter.is_empty() {
            if let Some(submission) = self.active_submission.take() {
                let _ = submission.reply.send(Ok(()));
            }
        } else {
            let enter = submission.enter.clone();
            let origin = submission.origin.clone();
            let gate_epoch = submission.gate_epoch;
            submission.phase = SubmissionPhase::WritingEnter;
            self.enqueue_submission_write(enter, SubmissionBoundary::Enter, origin, gate_epoch);
        }
    }

    /// Handles an echo deadline: writes the text once more while retries remain, otherwise
    /// fails the submission without Enter. A late echo of the first write that lands together
    /// with the copy is caught by `observe_submission_echo`. One drawn alone before the copy
    /// cannot be told apart from the copy's echo: it confirms the submission and the program
    /// still receives the text twice ahead of Enter.
    fn expire_submission_echo(&mut self) {
        if self.active_submission_blocked() {
            self.cancel_active_submission_now();
            return;
        }
        let (origin, gate_epoch) = self
            .active_submission
            .as_ref()
            .map(|submission| (submission.origin.clone(), submission.gate_epoch))
            .expect("active submission checked above");
        let Some(submission) = self.active_submission.as_mut() else {
            return;
        };
        let retries = submission.echo.as_ref().map_or(0, |echo| echo.retries);
        if submission.attempts <= retries {
            submission.attempts += 1;
            submission.phase = SubmissionPhase::WritingText;
            let text = submission.text.clone();
            debug!(
                pane = self.pane_id,
                attempt = submission.attempts,
                "submitted text not echoed; writing it again"
            );
            self.enqueue_submission_write(text, SubmissionBoundary::Text, origin, gate_epoch);
        } else if let Some(submission) = self.active_submission.take() {
            warn!(
                pane = self.pane_id,
                attempts = submission.attempts,
                "submitted text never appeared on screen; Enter withheld"
            );
            let _ = submission
                .reply
                .send(Err(std::io::Error::other(SubmissionEchoMissing {
                    attempts: submission.attempts,
                    doubled: false,
                })));
        }
    }

    fn schedule_submission_enter(&mut self) {
        let (deadline, awaiting_echo) = match self.active_submission.as_ref() {
            Some(ActiveSubmission {
                phase: SubmissionPhase::WaitingUntil(deadline),
                ..
            }) => (*deadline, false),
            Some(ActiveSubmission {
                phase: SubmissionPhase::AwaitingEcho(deadline),
                ..
            }) => (*deadline, true),
            _ => return,
        };
        if Instant::now() < deadline {
            return;
        }
        if awaiting_echo {
            self.expire_submission_echo();
        } else {
            self.start_submission_enter();
        }
    }

    fn poll_timeout_ms(&self) -> i32 {
        let Some(ActiveSubmission {
            phase: SubmissionPhase::WaitingUntil(deadline) | SubmissionPhase::AwaitingEcho(deadline),
            ..
        }) = self.active_submission.as_ref()
        else {
            return ACTOR_IDLE_POLL_MS;
        };
        deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .max(1)
            .min(ACTOR_IDLE_POLL_MS as u128) as i32
    }

    fn fail_active_submission(&mut self, err: std::io::Error) {
        if let Some(submission) = self.active_submission.take() {
            let _ = submission.reply.send(Err(err));
        }
    }

    fn close_input_queue(&mut self) {
        self.data_rx.close();
        self.fail_active_submission(input_submission_closed_error());
        if let Some(PtyIoDataCommand::SubmitUserInput { reply, .. }) =
            self.deferred_data_command.take()
        {
            let _ = reply.send(Err(input_submission_closed_error()));
        }
        while let Some(command) = self.data_rx.blocking_recv() {
            if let PtyIoDataCommand::SubmitUserInput { reply, .. } = command {
                let _ = reply.send(Err(input_submission_closed_error()));
            }
        }
    }

    fn write_gated_locked(
        &self,
        chunk: &[u8],
        origin: &InputOrigin,
        gate_epoch: u64,
    ) -> Result<std::io::Result<usize>, ()> {
        let inner = self
            .input_gate
            .inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if synthetic_blocked_now(origin, gate_epoch, &inner) {
            drop(inner);
            return Err(());
        }
        let result = self.file.as_ref().write(chunk);
        drop(inner);
        Ok(result)
    }

    fn flush_pending_writes_once(&mut self) -> std::io::Result<Option<SubmissionBoundary>> {
        while let Some(write) = self.pending_writes.front() {
            let bytes = write.bytes.clone();
            let chunk = &bytes[self.current_write_offset..];
            let origin = write.origin.clone();
            let gate_epoch = write.gate_epoch;
            let write_len = write.bytes.len();
            match self.write_gated_locked(chunk, &origin, gate_epoch) {
                Err(()) => {
                    let blocked = self.pending_writes.pop_front();
                    self.current_write_offset = 0;
                    if blocked.is_some_and(|write| write.boundary.is_some()) {
                        self.cancel_active_submission_now();
                    } else {
                        self.cancel_active_submission_by_guard();
                    }
                }
                Ok(Ok(0)) => {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::WriteZero,
                        "PTY actor write returned zero bytes",
                    ));
                }
                Ok(Ok(written)) => {
                    self.current_write_offset += written;
                    if self.current_write_offset >= write_len {
                        let completed = self.pending_writes.pop_front().unwrap();
                        self.current_write_offset = 0;
                        if let Some(boundary) = completed.boundary {
                            self.file.as_ref().flush()?;
                            return Ok(Some(boundary));
                        }
                    }
                }
                Ok(Err(err)) if err.kind() == std::io::ErrorKind::WouldBlock => return Ok(None),
                Ok(Err(err)) if err.kind() == std::io::ErrorKind::Interrupted => return Ok(None),
                Ok(Err(err)) => {
                    warn!(pane = self.pane_id, err = %err, "PTY actor write failed");
                    self.pending_writes.clear();
                    self.current_write_offset = 0;
                    return Err(err);
                }
            }
        }
        self.file.as_ref().flush()?;
        Ok(None)
    }

    fn resize(&self, resize: PtyResize) {
        self.log_resize_result(fd::resize_pty_fd(
            self.file.as_raw_fd(),
            resize.rows,
            resize.cols,
            resize.cell_width_px,
            resize.cell_height_px,
        ));
    }

    fn nudge(&mut self, request: PtyNudgeRequest) {
        if self.state == ActorState::Released {
            return;
        }
        let resize = request.resize;
        let nudge = if resize.rows > 2 {
            (
                resize.rows - 1,
                resize.cols,
                resize.cell_width_px,
                resize.cell_height_px,
            )
        } else {
            (
                resize.rows,
                resize.cols.saturating_sub(1).max(4),
                resize.cell_width_px,
                resize.cell_height_px,
            )
        };
        if nudge
            == (
                resize.rows,
                resize.cols,
                resize.cell_width_px,
                resize.cell_height_px,
            )
        {
            return;
        }
        self.log_resize_result(fd::resize_pty_fd(
            self.file.as_raw_fd(),
            nudge.0,
            nudge.1,
            nudge.2,
            nudge.3,
        ));
        if request.in_band_size_reports {
            if let Some(report) = in_band_size_report(nudge.0, nudge.1, nudge.2, nudge.3) {
                self.enqueue_write(report, InputOrigin::ActorInternal, 0);
            }
        }
        // FIXME: fixed pause between the two SIGWINCH sizes (upstream code);
        // the child gives no event that it has handled the first size.
        std::thread::sleep(Duration::from_millis(30));
        self.log_resize_result(fd::resize_pty_fd(
            self.file.as_raw_fd(),
            resize.rows,
            resize.cols,
            resize.cell_width_px,
            resize.cell_height_px,
        ));
        if request.in_band_size_reports {
            if let Some(report) = in_band_size_report(
                resize.rows,
                resize.cols,
                resize.cell_width_px,
                resize.cell_height_px,
            ) {
                self.enqueue_write(report, InputOrigin::ActorInternal, 0);
            }
        }
    }

    fn log_resize_result(&self, result: std::io::Result<()>) {
        if let Err(err) = result {
            debug!(pane = self.pane_id, err = %err, "PTY resize failed");
        }
    }
}

fn input_submission_closed_error() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::BrokenPipe,
        "PTY actor closed during input submission",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Write},
        os::fd::{AsRawFd, FromRawFd, IntoRawFd},
        os::unix::net::UnixStream,
        sync::atomic::{AtomicBool, Ordering},
    };

    fn test_wake_pair() -> (fd::WakeWriter, OwnedFd) {
        let pipe = fd::create_wake_pipe().expect("wake pipe");
        (pipe.writer, pipe.read_fd)
    }

    fn actor_with_socket_pair(
        initially_quiesced: bool,
    ) -> (PtyIoActorHandle, UnixStream, std_mpsc::Receiver<Bytes>) {
        actor_with_socket_pair_and_poll_observer(initially_quiesced, None)
    }

    fn actor_with_socket_pair_and_poll_observer(
        initially_quiesced: bool,
        poll_observer: Option<std_mpsc::Sender<()>>,
    ) -> (PtyIoActorHandle, UnixStream, std_mpsc::Receiver<Bytes>) {
        let (actor_socket, peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer timeout");
        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let (read_tx, read_rx) = std_mpsc::channel();
        let config = PtyIoActorConfig {
            pane_id: 1,
            master_fd: owned,
            initially_quiesced,
            on_read: Box::new(move |bytes| {
                read_tx
                    .send(Bytes::copy_from_slice(bytes))
                    .expect("read callback receiver alive");
                PtyReadResult::empty()
            }),
            on_reader_exit: None,
        };
        let handle = if let Some(poll_observer) = poll_observer {
            PtyIoActor::spawn_with_poll_observer(config, poll_observer)
        } else {
            PtyIoActor::spawn(config)
        }
        .expect("actor spawn");
        (handle, peer, read_rx)
    }

    fn actor_runner_for_unit_test() -> (PtyIoActorRunner, UnixStream) {
        let (actor_socket, peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let (_data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (_control_tx, control_rx) = std_mpsc::channel();
        let wake_pipe = fd::create_wake_pipe().expect("wake pipe");
        let runner = PtyIoActorRunner {
            pane_id: 1,
            file: Arc::new(std::fs::File::from(owned)),
            data_rx,
            control_rx,
            state: ActorState::Running,
            pending_writes: VecDeque::new(),
            current_write_offset: 0,
            active_submission: None,
            deferred_data_command: None,
            replayed_data_commands: VecDeque::new(),
            pending_handoff: None,
            wake_read_fd: wake_pipe.read_fd,
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
            response_order: Arc::new(Mutex::new(())),
            input_gate: SyntheticInputGate::new(1),
            on_read: Box::new(|_| PtyReadResult::empty()),
            on_reader_exit: None,
            poll_observer: None,
        };
        (runner, peer)
    }

    #[test]
    fn handoff_nudge_sends_in_band_reports_ending_at_newest_resize() {
        let (mut runner, _peer) = actor_runner_for_unit_test();
        {
            let mut controls = runner.controls.lock().expect("controls lock");
            controls.nudge = Some(PtyNudgeRequest {
                resize: PtyResize {
                    rows: 13,
                    cols: 136,
                    cell_width_px: 9,
                    cell_height_px: 18,
                },
                in_band_size_reports: true,
            });
            controls.resize = Some(PtyResizeRequest {
                resize: PtyResize {
                    rows: 10,
                    cols: 136,
                    cell_width_px: 9,
                    cell_height_px: 18,
                },
                terminal_responses: vec![Bytes::from_static(b"resize-report")],
            });
        }

        runner.apply_pending_controls();

        let writes: Vec<Bytes> = runner
            .pending_writes
            .iter()
            .map(|write| write.bytes.clone())
            .collect();
        assert_eq!(
            writes,
            vec![
                Bytes::from_static(b"resize-report"),
                Bytes::from_static(b"\x1b[48;9;136;162;1224t"),
                Bytes::from_static(b"\x1b[48;10;136;180;1224t"),
            ]
        );
    }

    #[test]
    fn handoff_nudge_without_in_band_mode_writes_nothing() {
        let (mut runner, _peer) = actor_runner_for_unit_test();
        runner.controls.lock().expect("controls lock").nudge = Some(PtyNudgeRequest {
            resize: PtyResize {
                rows: 13,
                cols: 136,
                cell_width_px: 9,
                cell_height_px: 18,
            },
            in_band_size_reports: false,
        });

        runner.apply_pending_controls();

        assert!(runner.pending_writes.is_empty());
    }

    #[test]
    fn actor_ignores_empty_user_input_write() {
        let (mut runner, _peer) = actor_runner_for_unit_test();

        assert!(
            !runner.handle_data_command(PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::new(),
                origin: InputOrigin::UserAttach,
                gate_epoch: 0
            })
        );

        assert!(runner.pending_writes.is_empty());
    }

    #[test]
    fn submission_boundary_does_not_wait_for_following_protocol_write() {
        let (mut runner, _peer) = actor_runner_for_unit_test();
        runner.enqueue_submission_write(
            Bytes::from_static(b"prompt"),
            SubmissionBoundary::Text,
            InputOrigin::UserAttach,
            0,
        );
        runner.enqueue_write(
            Bytes::from_static(b"response"),
            InputOrigin::ActorInternal,
            0,
        );

        assert_eq!(
            runner.flush_pending_writes_once().unwrap(),
            Some(SubmissionBoundary::Text)
        );
        assert_eq!(
            runner.pending_writes[0].bytes,
            Bytes::from_static(b"response")
        );
    }

    #[test]
    fn actor_writes_user_input_to_owned_fd() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);

        handle
            .try_write_user_input(Bytes::from_static(b"hello"), InputOrigin::UserAttach)
            .expect("write command accepted");

        let mut buf = [0u8; 5];
        peer.read_exact(&mut buf).expect("peer receives write");
        assert_eq!(&buf, b"hello");
        handle.shutdown();
    }

    #[test]
    fn actor_delays_enter_from_completed_prompt_write() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        let text = Bytes::from(vec![b'x'; 4 * 1024 * 1024]);
        let text_len = text.len();
        let delay = Duration::from_millis(200);
        let reader = std::thread::spawn(move || {
            std::thread::sleep(delay);
            let mut received = vec![0; text_len];
            peer.read_exact(&mut received)
                .expect("peer receives prompt");
            let prompt_completed = Instant::now();
            let mut enter = [0; 1];
            peer.read_exact(&mut enter).expect("peer receives enter");
            let enter_received = Instant::now();
            let mut user = [0; 4];
            peer.read_exact(&mut user)
                .expect("peer receives queued input");
            (prompt_completed, enter_received, enter, user)
        });

        let completion = handle
            .queue_user_input_submission(
                text,
                Bytes::from_static(b"\r"),
                delay,
                InputOrigin::UserAttach,
            )
            .expect("submission queues");
        handle
            .try_write_user_input(Bytes::from_static(b"user"), InputOrigin::UserAttach)
            .expect("ordinary input queues behind submission");
        completion
            .recv()
            .expect("actor reports submission")
            .expect("submission completes");
        let (prompt_completed, enter_received, enter, user) = reader.join().expect("reader joins");

        assert_eq!(enter, *b"\r");
        assert_eq!(user, *b"user");
        assert!(enter_received.duration_since(prompt_completed) >= delay / 2);

        let err = match handle.queue_user_input_submission(
            Bytes::from_static(b"prompt"),
            Bytes::from_static(b"\r"),
            Duration::ZERO,
            InputOrigin::UserAttach,
        ) {
            Ok(completion) => completion
                .recv()
                .expect("actor reports submission")
                .expect_err("closed PTY rejects submission"),
            Err(err) => err,
        };

        assert!(matches!(
            err.kind(),
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::WriteZero
        ));
    }

    /// Probe that counts the copies of `marker` the child has written back to the actor.
    fn echo_marker_probe(
        read_rx: std_mpsc::Receiver<Bytes>,
        marker: &'static [u8],
    ) -> Box<dyn FnMut() -> usize + Send + 'static> {
        let mut seen = Vec::new();
        Box::new(move || {
            seen.extend(read_rx.try_iter().flat_map(|bytes| bytes.to_vec()));
            let mut copies = 0;
            let mut rest = seen.as_slice();
            while let Some(at) = rest
                .windows(marker.len())
                .position(|window| window == marker)
            {
                copies += 1;
                rest = &rest[at + marker.len()..];
            }
            copies
        })
    }

    // Bounds a wait that the test ends by echoing or by `expire_submission_echo`; it is a
    // hang guard, not a step of the test.
    const ECHO_HANG_GUARD: Duration = Duration::from_secs(60);

    #[test]
    fn actor_writes_user_input_while_awaiting_echo() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);
        let completion = handle
            .queue_echo_confirmed_submission(
                Bytes::from_static(b"prompt"),
                Bytes::from_static(b"\r"),
                SubmissionEcho {
                    probe: echo_marker_probe(read_rx, b"prompt"),
                    timeout: ECHO_HANG_GUARD,
                    retries: 1,
                },
                InputOrigin::UserAttach,
            )
            .expect("submission queues");
        let mut prompt = [0; 6];
        peer.read_exact(&mut prompt).expect("peer receives prompt");
        assert_eq!(&prompt, b"prompt");

        // Ctrl-C reaches the program while Enter still waits for the echo; the peer read
        // timeout (1 s) is far below the echo deadline.
        handle
            .try_write_user_input(Bytes::from_static(b"\x03"), InputOrigin::UserAttach)
            .expect("user input queues");
        let mut interrupt = [0; 1];
        peer.read_exact(&mut interrupt)
            .expect("user input is written without waiting for the echo");
        assert_eq!(interrupt, *b"\x03");

        // A second submission queued meanwhile waits for the first, and input queued after
        // it stays behind it.
        let second = handle
            .queue_user_input_submission(
                Bytes::from_static(b"second"),
                Bytes::new(),
                Duration::ZERO,
                InputOrigin::UserAttach,
            )
            .expect("second submission queues");
        handle
            .try_write_user_input(Bytes::from_static(b"x"), InputOrigin::UserAttach)
            .expect("user input queues");
        peer.write_all(b"> prompt").expect("peer echoes prompt");
        let mut rest = [0; 8];
        peer.read_exact(&mut rest).expect("peer receives the rest");
        assert_eq!(&rest, b"\rsecondx");
        completion
            .recv_timeout(ECHO_HANG_GUARD)
            .expect("actor reports submission")
            .expect("echoed submission completes");
        second
            .recv_timeout(ECHO_HANG_GUARD)
            .expect("actor reports second submission")
            .expect("second submission completes");
        handle.shutdown();
    }

    #[test]
    fn actor_withholds_enter_when_retry_doubles_text() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);
        let completion = handle
            .queue_echo_confirmed_submission(
                Bytes::from_static(b"prompt"),
                Bytes::from_static(b"\r"),
                SubmissionEcho {
                    probe: echo_marker_probe(read_rx, b"prompt"),
                    timeout: ECHO_HANG_GUARD,
                    retries: 1,
                },
                InputOrigin::UserAttach,
            )
            .expect("submission queues");
        let mut prompt = [0; 6];
        peer.read_exact(&mut prompt).expect("peer receives prompt");
        handle.expire_submission_echo();
        peer.read_exact(&mut prompt)
            .expect("peer receives the retried prompt");
        assert_eq!(&prompt, b"prompt");
        // The program was busy, not deaf: it draws both writes in one frame.
        peer.write_all(b"> promptprompt")
            .expect("peer echoes both writes");
        let err = completion
            .recv_timeout(ECHO_HANG_GUARD)
            .expect("actor reports submission")
            .expect_err("doubled submission fails");
        let failure = err
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<SubmissionEchoMissing>())
            .expect("echo failure");
        assert!(failure.doubled);
        assert_eq!(failure.attempts, 2);
        // The actor has replied and writes nothing after a failed submission.
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .expect("peer timeout");
        let mut extra = [0; 1];
        assert!(
            peer.read(&mut extra).is_err(),
            "doubled text must not be submitted"
        );
        handle.shutdown();
    }

    #[test]
    fn actor_writes_enter_when_text_is_echoed() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);
        let completion = handle
            .queue_echo_confirmed_submission(
                Bytes::from_static(b"prompt"),
                Bytes::from_static(b"\r"),
                SubmissionEcho {
                    probe: echo_marker_probe(read_rx, b"prompt"),
                    timeout: Duration::from_secs(5),
                    retries: 1,
                },
                InputOrigin::UserAttach,
            )
            .expect("submission queues");
        let mut prompt = [0; 6];
        peer.read_exact(&mut prompt).expect("peer receives prompt");
        assert_eq!(&prompt, b"prompt");
        peer.write_all(b"> prompt").expect("peer echoes prompt");
        let mut enter = [0; 1];
        peer.read_exact(&mut enter).expect("peer receives enter");
        assert_eq!(enter, *b"\r");
        completion
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reports submission")
            .expect("echoed submission completes");
        handle.shutdown();
    }

    #[test]
    fn actor_rewrites_unechoed_text_then_reports_it_lost() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);
        let completion = handle
            .queue_echo_confirmed_submission(
                Bytes::from_static(b"prompt"),
                Bytes::from_static(b"\r"),
                SubmissionEcho {
                    probe: echo_marker_probe(read_rx, b"prompt"),
                    timeout: Duration::from_millis(100),
                    retries: 1,
                },
                InputOrigin::UserAttach,
            )
            .expect("submission queues");
        let mut prompts = [0; 12];
        peer.read_exact(&mut prompts)
            .expect("peer receives the prompt twice");
        assert_eq!(&prompts, b"promptprompt");
        // Unrelated output does not confirm the text.
        peer.write_all(b"hook output").expect("peer writes output");
        let err = completion
            .recv_timeout(Duration::from_secs(2))
            .expect("actor reports submission")
            .expect_err("unechoed submission fails");
        let missing = err
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<SubmissionEchoMissing>())
            .expect("echo-missing error");
        assert_eq!(missing.attempts, 2);
        assert!(!missing.doubled);
        peer.set_read_timeout(Some(Duration::from_millis(100)))
            .expect("peer timeout");
        let mut extra = [0; 1];
        assert!(
            peer.read(&mut extra).is_err(),
            "a lost submission must not write Enter"
        );
        handle.shutdown();
    }

    #[test]
    fn actor_completes_empty_submission_parts() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer timeout");

        let completion = handle
            .queue_user_input_submission(
                Bytes::new(),
                Bytes::from_static(b"\r"),
                Duration::ZERO,
                InputOrigin::UserAttach,
            )
            .expect("empty prompt submission queues");
        let mut enter = [0; 1];
        peer.read_exact(&mut enter)
            .expect("peer receives enter for empty prompt");
        assert_eq!(enter, *b"\r");
        completion
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reports empty prompt submission")
            .expect("empty prompt submission completes");

        let completion = handle
            .queue_user_input_submission(
                Bytes::from_static(b"prompt"),
                Bytes::new(),
                Duration::from_millis(40),
                InputOrigin::UserAttach,
            )
            .expect("empty enter submission queues");
        let handoff_handle = handle.clone();
        let handoff =
            std::thread::spawn(move || handoff_handle.begin_handoff(Duration::from_millis(250)));
        let mut prompt = [0; 6];
        peer.read_exact(&mut prompt)
            .expect("peer receives prompt before empty enter");
        assert_eq!(&prompt, b"prompt");
        completion
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reports empty enter submission")
            .expect("empty enter submission completes");
        handoff
            .join()
            .expect("handoff thread joins")
            .expect("handoff resumes without an idle poll after submission");
        handle.shutdown();
    }

    #[test]
    fn actor_reports_peer_closure_during_submission_delay() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        let completion = handle
            .queue_user_input_submission(
                Bytes::from_static(b"prompt"),
                Bytes::from_static(b"\r"),
                Duration::from_secs(1),
                InputOrigin::UserAttach,
            )
            .expect("submission queues");
        let mut prompt = [0; 6];
        peer.read_exact(&mut prompt).expect("peer receives prompt");
        drop(peer);

        let err = completion
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reports peer closure")
            .expect_err("peer closure fails the active submission");
        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn actor_fails_buffered_submissions_on_exit() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        let active = handle
            .queue_user_input_submission(
                Bytes::from_static(b"first"),
                Bytes::from_static(b"\r"),
                Duration::from_secs(1),
                InputOrigin::UserAttach,
            )
            .expect("first submission queues");
        let mut prompt = [0; 5];
        peer.read_exact(&mut prompt).expect("peer receives prompt");
        let buffered = handle
            .queue_user_input_submission(
                Bytes::from_static(b"second"),
                Bytes::from_static(b"\r"),
                Duration::ZERO,
                InputOrigin::UserAttach,
            )
            .expect("second submission queues");

        drop(peer);
        let active_err = active
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reports active submission")
            .expect_err("peer closure fails active submission");
        let buffered_err = buffered
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reports buffered submission")
            .expect_err("peer closure fails buffered submission");

        assert_eq!(active_err.kind(), std::io::ErrorKind::BrokenPipe);
        assert_eq!(buffered_err.kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn actor_rejects_submission_after_io_loop_exits() {
        let (actor_socket, peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let handle_slot = Arc::new(Mutex::new(None::<PtyIoActorHandle>));
        let (attempt_tx, attempt_rx) = std_mpsc::channel();
        let config = PtyIoActorConfig {
            pane_id: 1,
            master_fd: owned,
            initially_quiesced: false,
            on_read: Box::new(|_| PtyReadResult::empty()),
            on_reader_exit: Some(Box::new({
                let handle_slot = Arc::clone(&handle_slot);
                move || {
                    let handle = handle_slot
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .as_ref()
                        .expect("actor handle installed")
                        .clone();
                    let attempt = handle.queue_user_input_submission(
                        Bytes::from_static(b"prompt"),
                        Bytes::from_static(b"\r"),
                        Duration::ZERO,
                        InputOrigin::UserAttach,
                    );
                    attempt_tx.send(attempt).expect("attempt receiver alive");
                }
            })),
        };
        let handle = PtyIoActor::spawn(config).expect("actor spawn");
        *handle_slot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(handle);

        drop(peer);
        let err = match attempt_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("reader exit callback attempts submission")
        {
            Ok(completion) => completion
                .recv_timeout(Duration::from_secs(1))
                .expect("actor reports submission")
                .expect_err("closed actor rejects submission"),
            Err(err) => err,
        };

        assert_eq!(err.kind(), std::io::ErrorKind::BrokenPipe);
    }

    #[test]
    fn actor_wakes_idle_poll_for_user_input() {
        let (poll_tx, poll_rx) = std_mpsc::channel();
        let (handle, mut peer, _read_rx) =
            actor_with_socket_pair_and_poll_observer(false, Some(poll_tx));
        peer.set_read_timeout(Some(Duration::from_millis(500)))
            .expect("peer timeout");
        poll_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor entered idle poll");

        let start = Instant::now();
        handle
            .try_write_user_input(Bytes::from_static(b"x"), InputOrigin::UserAttach)
            .expect("write command accepted");

        let mut buf = [0u8; 1];
        peer.read_exact(&mut buf)
            .expect("peer receives write without waiting for actor poll timeout");
        assert_eq!(&buf, b"x");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "actor write should be driven by wake fd, not the idle poll timeout"
        );
        handle.shutdown();
    }

    #[test]
    fn actor_reads_output_while_input_is_backpressured() {
        let (mut actor_socket, mut peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer timeout");

        let fill = [0xAA; 8192];
        let mut prefilled = 0;
        loop {
            match actor_socket.write(&fill) {
                Ok(written) => prefilled += written,
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => break,
                Err(err) => panic!("failed to fill actor write buffer: {err}"),
            }
        }
        assert!(prefilled > 0, "actor write buffer should accept some bytes");

        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let (read_tx, read_rx) = std_mpsc::channel();
        let handle = PtyIoActor::spawn(PtyIoActorConfig {
            pane_id: 1,
            master_fd: owned,
            initially_quiesced: false,
            on_read: Box::new(move |bytes| {
                read_tx
                    .send(Bytes::copy_from_slice(bytes))
                    .expect("read callback receiver alive");
                PtyReadResult::empty()
            }),
            on_reader_exit: None,
        })
        .expect("actor spawn");

        let marker = Bytes::from_static(b"queued-input");
        let completion = handle
            .queue_user_input_submission(
                marker.clone(),
                Bytes::from_static(b"\r"),
                Duration::ZERO,
                InputOrigin::UserAttach,
            )
            .expect("submission accepted");

        const OUTPUT_LEN: usize = 128 * 1024;
        let mut peer_writer = peer.try_clone().expect("clone peer writer");
        let output_writer = std::thread::spawn(move || {
            peer_writer
                .write_all(&vec![0xBB; OUTPUT_LEN])
                .expect("peer writes sustained output");
        });
        let deadline = Instant::now() + Duration::from_millis(500);
        let mut output_len = 0;
        while output_len < OUTPUT_LEN {
            let remaining = deadline.saturating_duration_since(Instant::now());
            assert!(
                !remaining.is_zero(),
                "actor did not keep reading blocked peer output"
            );
            let output = read_rx
                .recv_timeout(remaining)
                .expect("actor keeps reading while input remains blocked");
            assert!(output.iter().all(|byte| *byte == 0xBB));
            output_len += output.len();
        }
        assert_eq!(output_len, OUTPUT_LEN);
        output_writer.join().expect("output writer joins");

        let handoff_handle = handle.clone();
        let handoff =
            std::thread::spawn(move || handoff_handle.begin_handoff(Duration::from_secs(1)));

        let mut received_input = vec![0; prefilled + marker.len() + 1];
        peer.read_exact(&mut received_input)
            .expect("peer receives prefill and queued input");
        assert!(received_input[..prefilled].iter().all(|byte| *byte == 0xAA));
        assert_eq!(
            &received_input[prefilled..prefilled + marker.len()],
            marker.as_ref()
        );
        assert_eq!(received_input.last(), Some(&b'\r'));
        completion
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reports submission")
            .expect("submission completes");
        handoff
            .join()
            .expect("handoff thread joins")
            .expect("handoff waits for submission");
        handle.shutdown();
    }

    #[test]
    fn actor_wakes_idle_poll_for_handoff_control() {
        let (poll_tx, poll_rx) = std_mpsc::channel();
        let (handle, _peer, _read_rx) =
            actor_with_socket_pair_and_poll_observer(false, Some(poll_tx));
        poll_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor entered idle poll");

        let start = Instant::now();
        let handoff_handle = handle.clone();
        let handoff =
            std::thread::spawn(move || handoff_handle.begin_handoff(Duration::from_secs(1)));

        handoff
            .join()
            .expect("handoff thread joins")
            .expect("handoff control should wake idle actor");
        assert!(
            start.elapsed() < Duration::from_millis(500),
            "handoff control should be driven by wake fd, not the idle poll timeout"
        );
        handle.shutdown();
    }

    #[test]
    fn poll_ignores_pty_hup_without_pty_interest() {
        let (actor_socket, peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        drop(peer);
        let wake_pipe = fd::create_wake_pipe().expect("wake pipe");

        let readiness = fd::poll_pty_and_wake(
            actor_socket.as_raw_fd(),
            wake_pipe.read_fd.as_raw_fd(),
            false,
            false,
            10,
        )
        .expect("poll succeeds");

        assert!(!readiness.pty_read_ready);
        assert!(!readiness.pty_write_ready);
        assert!(!readiness.wake_ready);
    }

    #[test]
    fn actor_delivers_fd_reads_to_callback() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        peer.write_all(b"from-peer").expect("peer write");

        let read = read_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor read callback");
        assert_eq!(read, Bytes::from_static(b"from-peer"));
        handle.shutdown();
    }

    #[test]
    fn begin_handoff_stops_reads_and_rejects_user_writes_until_rollback() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        handle
            .begin_handoff(Duration::from_secs(1))
            .expect("handoff quiesced");
        let err = handle
            .begin_handoff(Duration::from_secs(1))
            .expect_err("concurrent handoff rejected");
        assert_eq!(err.kind(), std::io::ErrorKind::WouldBlock);
        assert!(handle
            .try_write_user_input(Bytes::from_static(b"blocked"), InputOrigin::UserAttach)
            .is_err());

        peer.write_all(b"held").expect("peer write during quiesce");
        assert!(
            read_rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "actor must not read while quiesced"
        );

        handle.rollback_handoff().expect("rollback resumes actor");
        let read = read_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor reads held bytes after rollback");
        assert_eq!(read, Bytes::from_static(b"held"));

        handle
            .try_write_user_input(Bytes::from_static(b"after"), InputOrigin::UserAttach)
            .expect("write accepted after rollback");
        let mut buf = [0u8; 5];
        peer.read_exact(&mut buf).expect("peer receives after");
        assert_eq!(&buf, b"after");
        handle.shutdown();
    }

    #[test]
    fn duplicate_for_handoff_requires_quiesced_actor() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        assert!(handle.duplicate_for_handoff().is_err());
        handle
            .begin_handoff(Duration::from_secs(1))
            .expect("handoff quiesced");
        let duplicate = handle
            .duplicate_for_handoff()
            .expect("handoff duplicate created");
        assert!(duplicate >= 0);
        unsafe {
            libc::close(duplicate);
        }
        handle.rollback_handoff().expect("rollback resumes actor");

        peer.write_all(b"still-live").expect("peer write");
        let read = read_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("actor still reads after duplicate closes");
        assert_eq!(read, Bytes::from_static(b"still-live"));
        handle.shutdown();
    }

    #[tokio::test]
    async fn input_preflight_preserves_handoff_and_shutdown_write_gates() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        let runtime = crate::terminal::TerminalRuntime::test_with_actor(handle.clone());
        handle.begin_handoff(Duration::from_secs(1)).unwrap();
        // A successful preflight is not permission to bypass the existing gate.
        runtime.validate_input_submission(b"blocked").unwrap();
        assert!(runtime
            .try_send_bytes(Bytes::from_static(b"blocked"), InputOrigin::UserAttach)
            .is_err());
        handle.rollback_handoff().unwrap();
        runtime.validate_input_submission(b"after").unwrap();
        runtime
            .try_send_bytes(Bytes::from_static(b"after"), InputOrigin::UserAttach)
            .unwrap();
        let mut bytes = [0; 5];
        peer.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"after");
        handle.shutdown();
        assert!(runtime
            .try_send_bytes(Bytes::from_static(b"closed"), InputOrigin::UserAttach)
            .is_err());
    }

    #[test]
    fn resize_and_nudge_keep_latest_request_when_command_queue_is_full() {
        let (data_tx, _data_rx) = mpsc::channel(1);
        let (control_tx, _control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"fill"),
                origin: InputOrigin::UserAttach,
                gate_epoch: 0,
            })
            .expect("fill command queue");
        let controls = Arc::new(Mutex::new(SharedPtyControls::default()));
        let (wake, _wake_read_fd) = test_wake_pair();
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate { accepting: true })),
            controls: Arc::clone(&controls),
            response_order: Arc::new(Mutex::new(())),
            input_guard: Default::default(),
            input_gate: SyntheticInputGate::new(1),
        };

        handle.resize(20, 80, 8, 16, vec![Bytes::from_static(b"old")]);
        handle.resize(40, 120, 9, 18, vec![Bytes::from_static(b"new")]);
        handle.nudge_child_redraw_after_handoff(41, 121, 10, 20, true);
        handle.write_terminal_response(|| Some(Bytes::from_static(b"response")));

        let controls = controls.lock().expect("controls lock");
        assert_eq!(
            controls.resize,
            Some(PtyResizeRequest {
                resize: PtyResize {
                    rows: 40,
                    cols: 120,
                    cell_width_px: 9,
                    cell_height_px: 18,
                },
                terminal_responses: vec![Bytes::from_static(b"new")],
            })
        );
        assert_eq!(
            controls.nudge,
            Some(PtyNudgeRequest {
                resize: PtyResize {
                    rows: 41,
                    cols: 121,
                    cell_width_px: 10,
                    cell_height_px: 20,
                },
                in_band_size_reports: true,
            })
        );
        assert_eq!(
            controls.terminal_responses,
            vec![Bytes::from_static(b"response")]
        );
    }

    #[test]
    fn appearance_transition_report_precedes_query_of_new_scheme() {
        let (actor_socket, mut peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        let owned = unsafe { OwnedFd::from_raw_fd(actor_socket.into_raw_fd()) };
        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (control_tx, control_rx) = std_mpsc::channel();
        let wake_pipe = fd::create_wake_pipe().expect("wake pipe");
        let controls = Arc::new(Mutex::new(SharedPtyControls::default()));
        let response_order = Arc::new(Mutex::new(()));
        let light = Arc::new(AtomicBool::new(false));
        let query_light = Arc::clone(&light);
        let runner = PtyIoActorRunner {
            pane_id: 1,
            file: Arc::new(std::fs::File::from(owned)),
            data_rx,
            control_rx,
            state: ActorState::Running,
            pending_writes: VecDeque::new(),
            current_write_offset: 0,
            active_submission: None,
            deferred_data_command: None,
            replayed_data_commands: VecDeque::new(),
            pending_handoff: None,
            wake_read_fd: wake_pipe.read_fd,
            controls: Arc::clone(&controls),
            response_order: Arc::clone(&response_order),
            input_gate: SyntheticInputGate::new(1),
            on_read: Box::new(move |_| PtyReadResult {
                terminal_responses: vec![if query_light.load(Ordering::Acquire) {
                    Bytes::from_static(b"query-light")
                } else {
                    Bytes::from_static(b"query-dark")
                }],
            }),
            on_reader_exit: None,
            poll_observer: None,
        };
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake: wake_pipe.writer,
            user_writes: Arc::new(Mutex::new(UserWriteGate { accepting: true })),
            controls,
            response_order,
            input_guard: crate::platform::PtyInputGuard::new(&runner.file),
            input_gate: SyntheticInputGate::new(1),
        };
        let (changed_tx, changed_rx) = std_mpsc::channel();
        let (continue_tx, continue_rx) = std_mpsc::channel();

        let appearance = std::thread::spawn(move || {
            handle.write_terminal_response(|| {
                light.store(true, Ordering::Release);
                changed_tx.send(()).expect("notify appearance change");
                continue_rx.recv().expect("continue appearance report");
                Some(Bytes::from_static(b"live-light"))
            });
        });
        changed_rx.recv().expect("appearance changed");
        peer.write_all(b"query").expect("write query");
        let reader = std::thread::spawn(move || {
            let mut runner = runner;
            assert!(runner.read_once());
            runner
        });
        continue_tx.send(()).expect("release appearance report");
        appearance.join().expect("appearance thread joins");
        let runner = reader.join().expect("reader thread joins");

        assert_eq!(
            runner.pending_writes,
            VecDeque::from([
                PendingWrite {
                    bytes: Bytes::from_static(b"live-light"),
                    boundary: None,
                    origin: InputOrigin::ActorInternal,
                    gate_epoch: 0,
                },
                PendingWrite {
                    bytes: Bytes::from_static(b"query-light"),
                    boundary: None,
                    origin: InputOrigin::ActorInternal,
                    gate_epoch: 0,
                },
            ])
        );
    }

    #[test]
    fn resize_writes_terminal_responses_after_applying_resize() {
        let (handle, mut peer, _read_rx) = actor_with_socket_pair(false);
        let response = Bytes::from_static(b"\x1B[48;40;100;720;900t");

        handle.resize(40, 100, 9, 18, vec![response.clone()]);

        let mut buf = vec![0; response.len()];
        peer.read_exact(&mut buf)
            .expect("peer receives resize response");
        assert_eq!(Bytes::from(buf), response);
        handle.shutdown();
    }

    #[test]
    fn handoff_control_is_not_blocked_by_full_data_queue() {
        let (data_tx, _data_rx) = mpsc::channel(1);
        let (control_tx, control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"fill"),
                origin: InputOrigin::UserAttach,
                gate_epoch: 0,
            })
            .expect("fill data queue");
        let (wake, _wake_read_fd) = test_wake_pair();
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate { accepting: true })),
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
            response_order: Arc::new(Mutex::new(())),
            input_guard: Default::default(),
            input_gate: SyntheticInputGate::new(1),
        };

        let handoff = std::thread::spawn(move || handle.begin_handoff(Duration::from_secs(1)));
        match control_rx
            .recv_timeout(Duration::from_secs(1))
            .expect("handoff control command")
        {
            PtyIoControlCommand::BeginHandoff(reply) => {
                reply.send(Ok(())).expect("handoff waiter alive");
            }
            _ => panic!("expected begin handoff command"),
        }

        handoff
            .join()
            .expect("handoff thread joins")
            .expect("handoff succeeds despite full data queue");
    }

    #[test]
    fn begin_handoff_drains_user_writes_already_in_command_queue() {
        let (actor_socket, mut peer) = UnixStream::pair().expect("socket pair");
        actor_socket
            .set_nonblocking(true)
            .expect("actor socket nonblocking");
        peer.set_read_timeout(Some(Duration::from_secs(1)))
            .expect("peer timeout");
        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (_control_tx, control_rx) = std_mpsc::channel();
        data_tx
            .try_send(PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"queued-before-ack"),
                origin: InputOrigin::UserAttach,
                gate_epoch: 0,
            })
            .expect("queued write");
        let mut runner = PtyIoActorRunner {
            pane_id: 1,
            file: Arc::new(std::fs::File::from(unsafe {
                OwnedFd::from_raw_fd(actor_socket.into_raw_fd())
            })),
            data_rx,
            control_rx,
            state: ActorState::Running,
            pending_writes: VecDeque::new(),
            current_write_offset: 0,
            active_submission: None,
            deferred_data_command: None,
            replayed_data_commands: VecDeque::new(),
            pending_handoff: None,
            wake_read_fd: fd::create_wake_pipe().expect("wake pipe").read_fd,
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
            response_order: Arc::new(Mutex::new(())),
            input_gate: SyntheticInputGate::new(1),
            on_read: Box::new(|_| PtyReadResult::empty()),
            on_reader_exit: None,
            poll_observer: None,
        };

        runner.begin_handoff().expect("handoff drains queued write");

        let mut buf = [0u8; 17];
        peer.read_exact(&mut buf)
            .expect("queued write reaches peer before quiesce ack");
        assert_eq!(&buf, b"queued-before-ack");
        assert_eq!(runner.state, ActorState::Quiesced);
    }

    #[test]
    fn release_after_commit_prevents_further_io() {
        let (handle, mut peer, read_rx) = actor_with_socket_pair(false);

        handle.release_after_commit().expect("actor released");
        assert!(handle
            .try_write_user_input(Bytes::from_static(b"blocked"), InputOrigin::UserAttach)
            .is_err());

        let _ = peer.write_all(b"ignored");
        assert!(read_rx.recv_timeout(Duration::from_millis(150)).is_err());
    }

    #[test]
    fn guard_barriers_stress_control_and_writer_channels() {
        let (handle, _peer, _read_rx) = actor_with_socket_pair(false);
        let barriers = handle.input_guard_barriers();
        for epoch in 0..10_000 {
            let started = Instant::now();
            let completion = barriers.activate("stress", epoch);
            completion
                .recv_timeout(Duration::from_millis(200))
                .expect("control barrier completes")
                .unwrap();
            assert!(barriers.writer_barrier_confirmed(Duration::from_millis(200)));
            assert!(started.elapsed() < Duration::from_millis(200));
        }
    }

    #[test]
    fn enqueue_guard_and_full_queue_are_distinct_and_nonblocking() {
        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        let (control_tx, _control_rx) = std_mpsc::channel();
        let (wake, _wake_read_fd) = test_wake_pair();
        let handle = PtyIoActorHandle {
            data_tx,
            control_tx,
            wake,
            user_writes: Arc::new(Mutex::new(UserWriteGate { accepting: true })),
            controls: Arc::new(Mutex::new(SharedPtyControls::default())),
            response_order: Arc::new(Mutex::new(())),
            input_guard: Default::default(),
            input_gate: SyntheticInputGate::new(1),
        };
        for _ in 0..ACTOR_COMMAND_BUFFER {
            handle
                .try_write_user_input(Bytes::from_static(b"x"), InputOrigin::UserAttach)
                .unwrap();
        }
        let started = Instant::now();
        assert!(matches!(
            handle.try_write_user_input(Bytes::from_static(b"s"), InputOrigin::Synthetic),
            Err(InputEnqueueError::Full(_))
        ));
        assert!(started.elapsed() < Duration::from_millis(200));
        handle.input_gate.update(|inner| inner.closed = true);
        assert!(matches!(
            handle.try_write_user_input(Bytes::from_static(b"s"), InputOrigin::Synthetic),
            Err(InputEnqueueError::GuardRejectedBeforeEnqueue)
        ));
        drop(data_rx);
        assert!(matches!(
            handle.try_write_user_input(Bytes::from_static(b"u"), InputOrigin::UserAttach),
            Err(InputEnqueueError::Closed(_))
        ));
    }

    #[test]
    fn stale_synthetic_tail_never_reopens_with_a_later_epoch() {
        let (mut runner, mut peer) = actor_runner_for_unit_test();
        peer.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        runner.enqueue_write(Bytes::from_static(b"old"), InputOrigin::Synthetic, 0);
        runner.input_gate.update(|inner| inner.closed = true);
        runner.input_gate.update(|inner| inner.closed = false);
        assert_eq!(runner.input_gate.snapshot().write_epoch, 2);
        runner.enqueue_write(Bytes::from_static(b"user"), InputOrigin::UserAttach, 0);
        runner.enqueue_write(Bytes::from_static(b"new"), InputOrigin::Synthetic, 2);

        runner.flush_pending_writes_once().unwrap();
        let mut bytes = [0; 7];
        peer.read_exact(&mut bytes).unwrap();
        assert_eq!(&bytes, b"usernew");
        assert!(runner.pending_writes.is_empty());
    }

    #[test]
    fn activate_cancels_awaiting_echo_without_enter() {
        let (mut runner, _peer) = actor_runner_for_unit_test();
        let (reply, completion) = std_mpsc::channel();
        runner.active_submission = Some(ActiveSubmission {
            text: Bytes::from_static(b"prompt"),
            enter: Bytes::from_static(b"\r"),
            delay: Duration::ZERO,
            echo: None,
            attempts: 1,
            phase: SubmissionPhase::AwaitingEcho(Instant::now() + Duration::from_secs(30)),
            reply,
            origin: InputOrigin::Synthetic,
            gate_epoch: 0,
        });
        runner.input_gate.update(|inner| inner.closed = true);
        let (barrier_reply, barrier_completion) = std_mpsc::sync_channel(1);
        runner.handle_input_guard_barrier(InputGuardBarrier::Activate {
            guard_id: "g".into(),
            epoch: 1,
            reply: barrier_reply,
            writer_reply: std_mpsc::sync_channel(1).0,
        });
        barrier_completion.recv().unwrap().unwrap();
        let err = completion.recv().unwrap().unwrap_err();
        assert!(crate::pty::input_guard::is_guard_cancelled_in_flight(&err));
        assert!(runner.active_submission.is_none());
        assert!(runner.pending_writes.is_empty());
        assert!(runner.deferred_data_command.is_none());
        let error = crate::api::schema::ErrorBody {
            code: "input_guard_cancelled_inflight".into(),
            message: err.to_string(),
        };
        let value = serde_json::to_value(error).unwrap();
        assert_eq!(
            value.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["code", "message"]
        );
    }

    #[test]
    fn activate_preserves_non_synthetic_fifo_and_user_submission() {
        let (mut runner, _peer) = actor_runner_for_unit_test();
        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        runner.data_rx = data_rx;
        let (synthetic_reply, synthetic_completion) = std_mpsc::channel();
        for command in [
            PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"drop"),
                origin: InputOrigin::Synthetic,
                gate_epoch: 0,
            },
            PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"user"),
                origin: InputOrigin::UserAttach,
                gate_epoch: 0,
            },
            PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"internal"),
                origin: InputOrigin::ActorInternal,
                gate_epoch: 0,
            },
            PtyIoDataCommand::SubmitUserInput {
                text: Bytes::from_static(b"drop-submission"),
                enter: Bytes::from_static(b"\r"),
                delay: Duration::ZERO,
                echo: None,
                reply: synthetic_reply,
                origin: InputOrigin::Synthetic,
                gate_epoch: 0,
            },
        ] {
            data_tx.try_send(command).unwrap();
        }
        runner.input_gate.update(|inner| inner.closed = true);
        let (reply, completion) = std_mpsc::sync_channel(1);
        runner.handle_input_guard_barrier(InputGuardBarrier::Activate {
            guard_id: "g".into(),
            epoch: 1,
            reply,
            writer_reply: std_mpsc::sync_channel(1).0,
        });
        completion.recv().unwrap().unwrap();
        assert!(crate::pty::input_guard::is_guard_cancelled_in_flight(
            &synthetic_completion.recv().unwrap().unwrap_err()
        ));
        assert_eq!(
            runner
                .pending_writes
                .iter()
                .map(|write| write.bytes.as_ref())
                .collect::<Vec<_>>(),
            [b"user".as_slice(), b"internal".as_slice()]
        );

        let (user_reply, user_completion) = std_mpsc::channel();
        runner.active_submission = Some(ActiveSubmission {
            text: Bytes::from_static(b"user"),
            enter: Bytes::from_static(b"\r"),
            delay: Duration::ZERO,
            echo: None,
            attempts: 1,
            phase: SubmissionPhase::AwaitingEcho(Instant::now() + Duration::from_secs(30)),
            reply: user_reply,
            origin: InputOrigin::UserAttach,
            gate_epoch: 1,
        });
        let (reply, completion) = std_mpsc::sync_channel(1);
        runner.handle_input_guard_barrier(InputGuardBarrier::Activate {
            guard_id: "g".into(),
            epoch: 1,
            reply,
            writer_reply: std_mpsc::sync_channel(1).0,
        });
        completion.recv().unwrap().unwrap();
        assert!(runner.active_submission.is_some());
        assert!(user_completion.try_recv().is_err());
    }

    #[test]
    fn activate_after_release_replays_fresh_synthetic_in_fifo() {
        let (mut runner, _peer) = actor_runner_for_unit_test();
        let (data_tx, data_rx) = mpsc::channel(ACTOR_COMMAND_BUFFER);
        runner.data_rx = data_rx;
        runner.input_gate.update(|inner| inner.closed = true);
        runner.input_gate.update(|inner| inner.closed = false);
        for command in [
            PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"old"),
                origin: InputOrigin::Synthetic,
                gate_epoch: 0,
            },
            PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"user"),
                origin: InputOrigin::UserAttach,
                gate_epoch: 2,
            },
            PtyIoDataCommand::WriteUserInput {
                bytes: Bytes::from_static(b"fresh"),
                origin: InputOrigin::Synthetic,
                gate_epoch: 2,
            },
        ] {
            data_tx.try_send(command).unwrap();
        }
        let (reply, completion) = std_mpsc::sync_channel(1);
        runner.handle_input_guard_barrier(InputGuardBarrier::Activate {
            guard_id: "g".into(),
            epoch: 2,
            reply,
            writer_reply: std_mpsc::sync_channel(1).0,
        });
        completion.recv().unwrap().unwrap();
        assert_eq!(
            runner
                .pending_writes
                .iter()
                .map(|write| write.bytes.as_ref())
                .collect::<Vec<_>>(),
            [b"user".as_slice(), b"fresh".as_slice()]
        );
    }
}
