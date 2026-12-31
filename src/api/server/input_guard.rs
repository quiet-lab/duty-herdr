use std::sync::Arc;

use crate::{
    api::schema::{
        InputGuardAcquireResult, InputGuardDetachResult, InputGuardReleaseResult, InputGuardStatus,
        PaneInputGuardAcquireParams, PaneInputGuardClearParams, PaneInputGuardDetachParams,
        PaneInputGuardReleaseParams, ResponseResult,
    },
    app::api::responses::{encode_error, encode_success},
    input_guard::{GuardError, InputGuardHub},
};

fn error(id: String, error: GuardError) -> String {
    encode_error(id, error.code, error.message)
}

fn acquired(result: InputGuardAcquireResult) -> ResponseResult {
    ResponseResult::InputGuardAcquired {
        guard_id: result.guard_id,
        epoch: result.epoch,
        state: result.state,
        already_released: result.already_released,
        adopted: result.adopted,
        barrier_confirmed: result.barrier_confirmed,
        question_token: result.question_token,
    }
}

fn released(result: InputGuardReleaseResult) -> ResponseResult {
    ResponseResult::InputGuardReleased {
        released: result.released,
        guard_still_active: result.guard_still_active,
        state: result.state,
        guard_id: result.guard_id,
        already_released: result.already_released,
    }
}

pub(super) fn status(hub: &Arc<InputGuardHub>, id: String, pane_id: String) -> String {
    match hub.status(&pane_id) {
        Ok(InputGuardStatus {
            supported,
            state_version,
            guard,
            outbox_queued_count,
            structured_consumer,
        }) => encode_success(
            id,
            ResponseResult::InputGuardStatus {
                supported,
                state_version,
                guard,
                outbox_queued_count,
                structured_consumer,
            },
        ),
        Err(err) => error(id, err),
    }
}

pub(super) fn acquire(
    hub: &Arc<InputGuardHub>,
    id: String,
    params: PaneInputGuardAcquireParams,
    peer_pid: Option<u32>,
    adopt: bool,
) -> String {
    match hub.acquire(params, peer_pid, adopt) {
        Ok(result) => encode_success(id, acquired(result)),
        Err(err) => error(id, err),
    }
}

pub(super) fn release(
    hub: &Arc<InputGuardHub>,
    id: String,
    params: PaneInputGuardReleaseParams,
    peer_pid: Option<u32>,
) -> String {
    match hub.release(params, peer_pid) {
        Ok(result) => encode_success(id, released(result)),
        Err(err) => error(id, err),
    }
}

pub(super) fn detach(
    hub: &Arc<InputGuardHub>,
    id: String,
    params: PaneInputGuardDetachParams,
    peer_pid: Option<u32>,
) -> String {
    match hub.detach(params, peer_pid) {
        Ok(InputGuardDetachResult { state, closed_gate }) => encode_success(
            id,
            ResponseResult::InputGuardDetached { state, closed_gate },
        ),
        Err(err) => error(id, err),
    }
}

pub(super) fn clear(
    hub: &Arc<InputGuardHub>,
    id: String,
    params: PaneInputGuardClearParams,
    peer_pid: Option<u32>,
) -> String {
    match hub.clear(params, peer_pid) {
        Ok(result) => encode_success(id, released(result)),
        Err(err) => error(id, err),
    }
}
