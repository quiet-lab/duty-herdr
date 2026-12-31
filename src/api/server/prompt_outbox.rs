use std::sync::Arc;

use crate::{
    api::schema::{
        AgentPromptAckParams, AgentPromptAckResult, AgentPromptConsumerRegisterParams,
        AgentPromptNackParams, AgentPromptNackResult, AgentPromptNextParams, AgentPromptNextResult,
        AgentPromptStatusParams, AgentPromptStatusResult, AgentPromptWaitParams,
        AgentPromptWaitResult, PromptEnqueue, ResponseResult,
    },
    app::api::responses::{encode_error, encode_success},
    input_guard::{GuardError, InputGuardHub},
};

fn error(id: String, error: GuardError) -> String {
    encode_error(id, error.code, error.message)
}

pub(super) fn enqueue(
    hub: &Arc<InputGuardHub>,
    id: String,
    params: crate::api::schema::AgentPromptParams,
) -> String {
    let delivery_id = params.delivery_id.unwrap_or_default();
    let enqueue = PromptEnqueue {
        pane_id: params.target,
        delivery_id,
        text: params.text,
        metadata: params.metadata.unwrap_or_default(),
    };
    match hub.prompt_enqueue(enqueue) {
        Ok(result) => encode_success(
            id,
            ResponseResult::AgentPrompted {
                agent: None,
                queue_status: Some(result.queue_status),
                delivery_id: Some(result.delivery_id),
                queue_seq: Some(result.queue_seq),
                state_version: Some(result.state_version),
            },
        ),
        Err(error) => self::error(id, error),
    }
}

pub(super) fn status(
    hub: &Arc<InputGuardHub>,
    id: String,
    params: AgentPromptStatusParams,
) -> String {
    match hub.prompt_status(params) {
        Ok(AgentPromptStatusResult {
            supported,
            state_version,
            structured_consumer,
            counts,
            entry,
        }) => encode_success(
            id,
            ResponseResult::PromptStatus {
                supported,
                state_version,
                structured_consumer,
                counts,
                entry,
            },
        ),
        Err(error) => self::error(id, error),
    }
}

pub(super) fn register(
    hub: &Arc<InputGuardHub>,
    id: String,
    params: AgentPromptConsumerRegisterParams,
    peer_pid: Option<u32>,
) -> String {
    match hub.prompt_consumer_register(params, peer_pid) {
        Ok(state_version) => encode_success(
            id,
            ResponseResult::PromptConsumerRegistered {
                ok: true,
                state_version,
            },
        ),
        Err(error) => self::error(id, error),
    }
}

pub(super) fn next(hub: &Arc<InputGuardHub>, id: String, params: AgentPromptNextParams) -> String {
    match hub.prompt_next(params) {
        Ok(AgentPromptNextResult {
            state_version,
            item,
            reason,
        }) => encode_success(
            id,
            ResponseResult::PromptNext {
                state_version,
                item,
                reason,
            },
        ),
        Err(error) => self::error(id, error),
    }
}

pub(super) fn ack(hub: &Arc<InputGuardHub>, id: String, params: AgentPromptAckParams) -> String {
    match hub.prompt_ack(params) {
        Ok(AgentPromptAckResult {
            ok,
            status,
            already_acknowledged,
            state_version,
        }) => encode_success(
            id,
            ResponseResult::PromptAcked {
                ok,
                status,
                already_acknowledged,
                state_version,
            },
        ),
        Err(error) => self::error(id, error),
    }
}

pub(super) fn nack(hub: &Arc<InputGuardHub>, id: String, params: AgentPromptNackParams) -> String {
    match hub.prompt_nack(params) {
        Ok(AgentPromptNackResult {
            ok,
            ignored,
            state_version,
        }) => encode_success(
            id,
            ResponseResult::PromptNacked {
                ok,
                ignored,
                state_version,
            },
        ),
        Err(error) => self::error(id, error),
    }
}

pub(super) fn wait(hub: &Arc<InputGuardHub>, id: String, params: AgentPromptWaitParams) -> String {
    match hub.prompt_wait(params) {
        Ok(AgentPromptWaitResult {
            changed,
            guard_active,
            state_version,
        }) => encode_success(
            id,
            ResponseResult::PromptWaitResult {
                changed,
                guard_active,
                state_version,
            },
        ),
        Err(error) => self::error(id, error),
    }
}
