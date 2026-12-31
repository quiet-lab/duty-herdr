# Proposal

## Why

Внешний синтетический ввод (`send-text`, `send-keys`, `agent prompt`, байты фокуса) попадает в PTY панели, пока в ней открыт диалог `ask_user`, и отвечает за пользователя или ломает черновик редактора. Сегодня защита держится только на эвристиках пакета и на `Blocked`, а сообщения от `duty` приходится доставлять через PTY. Нужен транспортный гейт в самом Herdr и durable-очередь сообщений, которая доставляется в idle без записи в PTY.

## What Changes

- Ввести `InputOrigin` без `Default` на каждом пути записи в PTY и отдельный `SyntheticInputGate` с предикатом блокировки, `write_epoch` и control-барьерами `Activate`/`Deactivate`.
- Линеаризовать физическую запись: на Unix — единственный `write(2)` под `gate.inner`, на Windows — FIFO-барьер `run_writer` с ожиданием ack не дольше 150 мс.
- Добавить пять RPC `pane.input_guard.*` (`acquire`, `adopt`, `release`, `detach`, `status`) с tombstones, `question_token` и запретом `force` в RPC; операторская очистка — только через CLI с audit.
- Добавить persistence `guards.json`, per-item durable prompt outbox и RPC `agent.prompt_status`, `prompt_consumer_register`, `prompt_next`, `prompt_ack`, `prompt_nack`, `prompt_wait`; `agent.prompt` получает `queue: true` с `delivery_id`.
- Ввести inline liveness владельца и фоновый sweep 2 с без TTL вопроса.
- Исправить сопутствующее: маркер `[paste#` в echo-зонде, `pane.send_keys` одним буфером, Copilot focus-префикс в той же команде, `pane.send_text --submit`.
- Описать требования официальной Pi integration v11 в отдельной capability `pi-input-pump`; код integration ведёт другой исполнитель.

## Capabilities

### New Capabilities

- `agent-input-guard`: `InputOrigin`, `SyntheticInputGate`, барьеры, физическая линеаризация, RPC guard, persistence, liveness, durable outbox и сопутствующие исправления Herdr.
- `pi-input-pump`: контракт официальной Pi integration v11 — pump в TUI, выделенный RPC-клиент, регистрация consumer, дедуп D4, orphan-watchdog и persisted-ack worker.

### Modified Capabilities

Нет: существующие main specs (`agent-integrations` и др.) не меняются, все новые требования оформлены как `ADDED` в двух новых capability.

## Impact

- `PROTOCOL_VERSION` остаётся `22`; `ErrorBody` остаётся `{ code, message }` без новых полей; `AgentManifest` и TOML-конфиг не меняются.
- Старый CLI и старые клиенты продолжают работать: новые поля params — только `#[serde(default)]`, новые поля ответов — `skip_serializing_if`, прежние wire fixtures не меняются.
- Старый Herdr 0.9.5 отвечает на новые методы `invalid_request`; пакет и `duty` деградируют в legacy-режим по read-only probe.
- Код Rust в этом change не поставляется; интеграция Pi (`src/integration/**`, `tests/cli/integrations.rs`) и репозитории `duty`/`pi-ask-user` — вне scope.
- Риски: fail-open UI при `barrier_confirmed: false`, at-least-once на рубеже «память сессии ↔ диск JSONL», удержание outbox при `suspended_dead_owner`, стоимость последовательной доставки по одному `item` на проход.
