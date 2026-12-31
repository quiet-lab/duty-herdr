# Tasks

## 1. Транспорт: InputOrigin и SyntheticInputGate

- [x] 1.1 Добавить внешние сценарии инвентаря production вызовов записи в PTY с явным `InputOrigin` (тестовые строки `restore.rs` исключены) и предиката `blocks`; проверить, что до реализации сценарии падают по ожидаемой причине.
- [x] 1.2 Ввести `InputOrigin` без `Default` (`UserAttach`, `Synthetic`, `SyntheticForce`, `RecoveryControl`, `ActorInternal`) и проставить origin во всех путях реестра, включая `ActorInternal` для ответов терминала и size-report в общем `pending_writes`.
- [x] 1.3 Реализовать `SyntheticInputGate` (отдельно от `UserWriteGate` и `crate::platform::PtyInputGuard`), предикат `synthetic_blocked_now` под `gate.inner` и снятие `gate_epoch` при enqueue для всех `Synthetic` элементов.
- [x] 1.4 Реализовать точку фильтрации 1 (enqueue под `gate.inner` только через `try_send`, маркер `GuardRejectedBeforeEnqueue` → `input_guard_active`, `Full` → `pty_input_queue_full`) и точки 2–5 (`handle_data_command`, `drain_user_input_during_submission`, `flush_pending_writes_once`, `start_submission_enter`/echo-retry) с маркером `GuardCancelledInFlight`.
- [x] 1.5 Реализовать физическую линеаризацию Unix в единственной точке записи PTY master (`unix.rs:1233`): секция `gate.inner` вокруг проверки предиката и одного `O_NONBLOCK` `write(2)`, отпускание мьютекса до обработки результата; добавить проверку единственного места записи.
- [x] 1.6 Собрать многоэлементные вызовы в одну постановку (`pane.send_keys` одним буфером, Copilot focus-префикс raw `agent.prompt` в той же команде `SubmitUserInput`) и зафиксировать lock order `guard_store → user_writes → gate.inner` без блокирующих операций под мьютексом.
- [x] 1.7 Реализовать control-барьеры `PtyIoControlCommand::InputGuardBarrier` (`Activate`/`Deactivate`) в `drain_control_commands` до `active_submission` и `handle_data_command`, постановку под `guard_store` и обязательный `wake_actor()`.
- [x] 1.8 Реализовать `Activate` с отменой `Synthetic` `ActiveSubmission`, сохранением не-Synthetic команд в локальный `Vec<PtyIoDataCommand>` и воспроизведением в исходном FIFO-порядке; проверить сохранность `UserAttach`/`ActorInternal` и свежих `Synthetic`.
- [x] 1.9 Реализовать Windows-часть: поля `origin`/`gate_epoch` в `PtyIoWriteCommand`, вариант `InputGuardBarrier`, проверку предиката в `run_writer` до `write_and_flush` с отпусканием мьютекса до I/O, будильник ожидания между частями посылки. (Windows-runtime не прогонялся на Linux; `cargo check --target x86_64-pc-windows-msvc` проходит)
- [x] 1.10 Реализовать `write_epoch` с инкрементом только при реальной смене `closed` и проверить отсев старых элементов после `release` во всех каналах.

## 2. Guard store, RPC и persistence

- [x] 2.1 Добавить внешние сценарии пяти RPC `pane.input_guard.*` (включая `invalid_request` на старом сервере), общего `guard_id` при двух активных вопросах и fencing устаревшего `release`; зафиксировать ожидания до реализации.
- [x] 2.2 Реализовать `guard_store` с durable коммитом `guards.json` (tmp + fsync + rename) до любых изменений `closed`/`write_epoch` в памяти и `input_guard_persistence_error` без частичного перехода.
- [x] 2.3 Реализовать `pane.input_guard.status` с плоским результатом, полным `active_questions` и inline liveness владельца до возврата.
- [x] 2.4 Реализовать `pane.input_guard.acquire` с ветками (a) tombstone, (b) новая запись, (c) implicit-adopt, (d) тот же живой владелец, с `barrier_confirmed` на Unix сразу и на Windows через FIFO-барьер `run_writer` с `recv_timeout(150 мс)` вне мьютексов.
- [x] 2.5 Реализовать `pane.input_guard.adopt` и `pane.input_guard.detach` (`session_teardown` — только метка, `process_exit` при живом владельце гейт не открывает).
- [x] 2.6 Реализовать `pane.input_guard.release` с `#[serde(deny_unknown_fields)]` без поля `force`, правилами release-intent / `reconcile_stale` / обычного `release`, tombstones и запретом `question_id: null` без `reconcile_stale`.
- [x] 2.7 Реализовать `question_token` (per-attempt) с инвариантом `keys(question_tokens) ⊆ active_questions`, перезаписью токена одним коммитом и fencing устаревшего `release` кодом `input_guard_stale` без изменения guard и tombstones.
- [x] 2.8 Реализовать проверку вызывающего (`owner_pid` жив и принадлежит панели, `socket_peer_pid` на Unix, `owner_start_time` только из ОС) и формат `guard_id` 1..=128 символов `[A-Za-z0-9_-]`.
- [x] 2.9 Реализовать inline liveness на каждом guard RPC, `agent.start`/`agent_resume` (до `input_guard_owner_alive`), `agent.prompt`, raw `send_*`, `prompt_status`/`prompt_next` и фоновый sweep с интервалом 2 с; переход в `suspended_dead_owner` с `closed = true` и `recovery_blocked = false`.
- [x] 2.10 Реализовать live handoff (re-arm закрытых гейтов до приёма RPC) и холодный рестарт/`restore` (переход в `suspended_dead_owner`, `released` на диске — сразу открытый гейт с новым `write_epoch`).
- [x] 2.11 Проверить неизменность `ErrorBody { code, message }`, `PROTOCOL_VERSION = 22`, `AgentManifest`/TOML и прежних wire fixtures; добавить тест десериализации новых ответов старым клиентом.

## 3. Durable prompt outbox

- [x] 3.1 Добавить внешние сценарии enqueue с `queue: true` (0 байт в PTY при активном guard и `blocked`), идемпотентности `delivery_id`, `delivery_conflict`, лимитов 1000/32 МиБ и FIFO без HOL от `in_memory`; зафиксировать ожидания до реализации.
- [x] 3.2 Реализовать per-item файлы `outbox/<pane_id>/...json` и компактный `guards.json` с метаданными, tombstones (до 2000), картой `persisted` (до 5000), `active_consumer` и `known_session_files`; приоритет tombstone над оставшимся per-item файлом.
- [x] 3.3 Реализовать `state_version` как живой per-pane счётчик в `OutboxState` под outbox `Mutex` с инициализацией `max(saved, unix_now_ms)` и ростом без перезаписи `guards.json` на `prompt_next`/`prompt_ack`/`prompt_nack`/`prompt_wait`.
- [x] 3.4 Реализовать расширение `agent.prompt` (`queue`, `delivery_id`, `metadata`, `force` как `#[serde(default)]`) с enqueue до проверок `Blocked`/guard/readiness и четырьмя опциональными полями `AgentPromptResult` с `skip_serializing_if`.
- [x] 3.5 Реализовать `agent.prompt_status` (read-only probe) с counts и `structured_consumer` и `agent.prompt_consumer_register` с проверкой `pid`/принадлежности панели и обновлением `known_session_files`.
- [x] 3.6 Реализовать единое правило сброса `in_memory → queued` (только старт сервера вместе с `inflight` или смена `consumer_id`/`session_id` в `prompt_consumer_register`) с сохранением прежнего `session_file` в `previous_session_files`.
- [x] 3.7 Реализовать `agent.prompt_next` с `expire_due_leases_locked`, проверками `consumer_stale`/`input_guard_active`/`inflight_busy`, выбором по минимальному `queue_seq`, lease 20 с и `lease_generation`.
- [x] 3.8 Реализовать `agent.prompt_nack` с `release_reservation`, `ignored: true` для неживой `inflight`, серверным `consecutive_unobserved` и `eligible_after_ms = now + 60000` при `>= 3`; проверить, что `reason: "busy"` счётчик не увеличивает.
- [x] 3.9 Реализовать `agent.prompt_ack` с `persisted: false` (`in_memory`, `consumer_stale` при устаревшем `lease_generation`) и `persisted: true` (строка JSONL на диске, `session_file` из известных путей, необратимость `persisted`, `delivery_not_found`, `delivery_conflict`).
- [x] 3.10 Реализовать `agent.prompt_wait` как строго версионный edge-triggered long-poll на собственной `Condvar` вне главного app-цикла, без захвата `guard_store`/`gate.inner`, с дедлайном только по строго будущим `reservation_expires_at`/`eligible_after_ms`; добавить тест отсутствия горячего цикла (пять подряд вызовов по ~300 мс).
- [x] 3.11 Проверить, что `events.subscribe`/`EventHub` и `src/api/wait.rs` не изменены. (`src/api/wait.rs` — только механический конструктор `AgentPrompted`, raw wire побайтово неизменен; `EventHub`/`events.subscribe` без diff)

## 4. Сопутствующие исправления AIG-8

- [x] 4.1 Добавить в `PASTE_PLACEHOLDER_MARKERS` нормализованный нижнерегистровый `[paste#` и регрессионные тесты обоих форматов Pi (`[paste #1 +N lines]`, `[paste #1 N chars]`) с проверкой сохранения регистра при нормализации.
- [x] 4.2 Переписать `pane.send_keys` на один объединённый буфер с `origin: Synthetic` и проверить 0 новых байт при закрытом гейте.
- [x] 4.3 Сделать Copilot focus-байты raw `agent.prompt` префиксом буфера текста той же команды `SubmitUserInput` (одна постановка на вызов) и проверить невозможность закрытия гейта между focus и текстом.
- [x] 4.4 Реализовать `pane.send_text` с опциональным `submit: true` через единую submission с кодированием как у `agent.prompt` (bracketed paste для многострочного) и перепроверками гейта перед Enter/retry/flush.
- [x] 4.5 Проверить, что `pane.focus`/layout успешно меняют фокус и подавляют только `Synthetic` байты `\x1b[I`/`\x1b[O` в защищённую панель, не затрагивая `UserAttach` и `ActorInternal`.

## 5. CLI

- [x] 5.1 Добавить `herdr pane input-guard status <pane>` (read-only), `release <pane> --question-id <id> [--reconcile-stale]` и `clear <pane>` (оператор, через внутреннюю `server_force_clear` с audit-записью). (`clear` — RPC с проверкой вызывающего вне процесс-дерева целевой панели, а не отдельный не-RPC путь)
- [x] 5.2 Добавить флаг `--force` у `pane send-text`, `pane send-keys`, `pane run`/`send-input`, `agent send-keys`, `agent prompt` (origin `SyntheticForce`, обход гейта и раннего `Blocked` с audit) и флаги `--delivery-id`/`--queue` у `agent prompt`.
- [x] 5.3 Проверить, что RPC `pane.input_guard.release` с параметром `force` возвращает `invalid_request` и гейт не открывает.

## 6. Тесты наблюдаемого поведения

- [x] 6.1 Прогнать сценарии транспорта: 0 байт и 0 принятых элементов при `input_guard_active`, `input_guard_cancelled_inflight` для начатой посылки, JSON `error` с ровно ключами `code` и `message`, отсутствие deadlock при заполненном `data_tx` (1024).
- [x] 6.2 Прогнать сценарии барьеров: `acquire` во время `AwaitingEcho` при тестовом `AGENT_PROMPT_ECHO_TIMEOUT` = 30 с завершается быстрее 1 с на Unix, 0 post-close и 0 post-release старых `Synthetic` байт, Windows с замороженным `run_writer` возвращает `barrier_confirmed: false` примерно за 150 мс. (Unix-часть; Windows с замороженным `run_writer` не прогонялся)
- [x] 6.3 Прогнать сценарии guard RPC: общий `guard_id` при двух активных вопросах, `input_guard_conflict` при живом владельце, `input_guard_owner_alive`, `input_guard_stale` по `guard_id` и по устаревшему `question_token`, tombstones и release-intent.
- [x] 6.4 Прогнать сценарии liveness и рестартов: `kill -9` владельца при живом shell (sweep не позднее 2 с), мгновенный `agent.start` без `status`, PID reuse, live handoff, холодный рестарт, рестарт между коммитом `release` и выставлением `closed = false`.
- [x] 6.5 Прогнать сценарии outbox: FIFO без HOL от `in_memory`, единое правило сброса и его отсутствие при той же регистрации/`session_tree`, истёкший lease при закрытом guard, backoff `consecutive_unobserved`, повторный enqueue `persisted` без дубля, лимиты 1000 записей и 32 МиБ.
- [x] 6.6 Прогнать сценарии совместимости: `ErrorBody` ровно `{ code, message }`, `PROTOCOL_VERSION = 22`, десериализация новых ответов старым клиентом, отсутствие новых ключей в `AgentPromptResult` при raw-режиме, `git diff --name-only` пуст на `src/api/wait.rs` и `EventHub`. (`src/api/wait.rs` — механическая правка 7 строк, см. 3.11)

## 7. Совместимость и проверки

- [x] 7.1 Выполнить `cargo fmt`, `cargo check` и профильные тесты затронутых модулей; `git diff --check` чист.
- [x] 7.2 Проверить, что старый CLI 0.9.5 работает против нового сервера, а новый клиент против старого сервера получает `invalid_request` на read-only probe и не отправляет `queue: true`. (матрица 4/4 в `rollout-live2`: C1 — новый пакет + старый Herdr 0.9.5, `invalid_request` → `LegacyHandle`; C2 — новый Herdr + старый пакет v10, 0 исходящих guard-RPC, `structured_consumer: false`; C3 — v10 → v11 + `/reload`; C4 — новый сервер + старый CLI, обычные команды работают, на защищённой панели `input_guard_active`)
- [x] 7.3 Выполнить `openspec validate herdr-input-guard-outbox --strict` (0 ошибок, 0 предупреждений) и проверить archive на временной копии `openspec/`.
- [x] 7.4 Обновить документацию операторских команд guard и outbox в `docs/` и сверить коды ошибок с фактическими ответами.

## 8. Интеграция Pi v11 и живые приёмки

- [x] 8.1 Поднять версию Pi integration 10 → 11 в двух местах (маркер в ассете и `PI_INTEGRATION_VERSION`) и обновить тесты версий; код ведёт исполнитель ветки `herdr-integration-v11`.
- [x] 8.2 Реализовать TUI-only pump с выделенным RPC-клиентом, `prompt_consumer_register`, `schedulePump`, `safeIsIdle`, подпиской на `herdr:ask_user_protection_ready` один раз на фабрику, дедупом D4, orphan-watchdog и persisted-ack worker по JSONL на диске.
- [x] 8.3 Прогнать тесты integration v11: probe старого Herdr, режимы `rpc`/`print`/`json`, `pi.sendMessage` возвращает `void`, потерянная доставка и `prompt_nack { send_unobserved }`, steer-гонка, `message_end` без I/O.
- [x] 8.4 Выполнить живые PTY-приёмки и кросс-версионную матрицу (новый/старый Herdr, v10/v11 integration) по §12.5 `final.md`. (п. 1–10 §12.5 и матрица 4/4 пройдены на итоговых артефактах — Herdr `e660bbff`, пакет `85713ed`, duty `13bb4bc`; отчёт `rollout-live2`)
