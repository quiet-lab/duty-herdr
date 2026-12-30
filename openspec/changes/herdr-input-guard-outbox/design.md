# Design

## Context

Herdr пишет в PTY панели из нескольких независимых путей: attach-клиент, ответы терминала актора, RPC `pane.send_*`/`send_keys`, raw `agent.prompt`, `agent.start`/`agent_resume`, alt-screen wheel и байты фокуса. Сегодня у этих путей нет общего признака происхождения, поэтому защитить открытый диалог `ask_user` от внешнего синтетического ввода на транспорте нельзя: единственная защита — эвристики пакета и флаг `Blocked`. Сообщения от `duty` доставляются через PTY и попадают в тот же редактор.

Проект (`final.md`, §3, §5, §6.1, §9, §10, §13) фиксирует: гейт должен жить в Herdr, проверяться в каждой точке записи и физически линеаризоваться вокруг единственного `write(2)` в PTY master; сообщения должны доставляться через durable outbox в idle, без записи в PTY. Этот change описывает только контракт (specs); код Rust ведёт параллельный исполнитель, код Pi integration — другой исполнитель.

## Goals / Non-Goals

**Goals:**

- Ввести явный `InputOrigin` на каждом пути записи и отдельный `SyntheticInputGate` с `write_epoch`, чтобы «ни одного `Synthetic` байта после закрытия гейта» было проверяемым утверждением.
- Сделать `acquire` быстрым и детерминированным: на Unix без ожидания ack актора, на Windows — не дольше 150 мс ожидания FIFO-барьера `run_writer`.
- Дать пять RPC guard с tombstones, общим `guard_id` на запись панели и per-attempt `question_token`, чтобы устаревший `release` не снимал защиту нового `acquire`.
- Дать durable outbox с per-item файлами, идемпотентностью по `(pane_id, delivery_id)` и версионным `prompt_wait` без горячего цикла.
- Сохранить совместимость: `PROTOCOL_VERSION = 22`, неизменный `ErrorBody { code, message }`, прежние wire fixtures.

**Non-Goals:**

- Не менять код Rust, ассеты Pi integration и тесты — это зона параллельных исполнителей.
- Не защищать от записи в `/dev/pts/<slave>` в обход Herdr, от инъекции уровня ОС и от осознанного операторского `--force`.
- Не вводить TTL вопроса, склейку сообщений (`coalesce_key`), четвёртый персистируемый статус guard и автоматическую конвертацию outbox в raw PTY.
- Не менять `events.subscribe`/`EventHub` и `src/api/wait.rs`.
- Не менять репозитории `duty` и `pi-ask-user`.

## Decisions

### 1. `InputOrigin` и реестр путей записи

`InputOrigin` не реализует `Default`, поэтому пропуск origin — ошибка компиляции, а тест-инвентарь перечисляет все production вызовы внутренних функций записи в PTY (`try_send_bytes`, `try_send_paste`, `try_send_focus_event`, `try_write_user_input`, `queue_submission`, `queue_echo_confirmed_submission`, `queue_user_input_submission`, `enqueue_write`, `enqueue_submission_write`, `write_terminal_response` и Windows-аналоги); тестовые строки `restore.rs` из инвентаря исключены.

| Путь | Origin | Поведение при `closed == true` |
|---|---|---|
| Attach: клавиатура, текст, paste, мышь, картинка из буфера клиента, фокус внешнего attach-клиента | `UserAttach` | Проходит всегда без изменений и задержек |
| Ответы терминала DA/color/cell-size, DEC 2048 size-report, служебные записи актора | `ActorInternal` | Проходит всегда, хотя пишется через общий `pending_writes` |
| `pane.send_text` (в т.ч. `submit: true`), `pane.send_input`/`pane run`, `pane.send_keys`, `agent.send_keys`, raw `agent.prompt` с Copilot focus-префиксом, alt-screen wheel | `Synthetic` | `input_guard_active` до постановки (0 байт) либо `input_guard_cancelled_inflight` для уже принятой посылки |
| Байты `\x1b[I`/`\x1b[O` от RPC `pane.focus`/`pane.focus_direction`/layout и state-driven фокуса | `Synthetic` | Не записываются; сам RPC фокуса успешен |
| `agent.start`, `agent_resume` | `RecoveryControl` | Сначала inline liveness владельца; при мёртвом владельце разрешены, при живом активном guard — `input_guard_owner_alive` |
| Операторский `--force` | `SyntheticForce` | Обходит гейт и ранний `Blocked` с audit-записью |
| Нейтральные операции (`pane.clear`, layout, `pane.link.*`, `pane.selection.read`, `pane.edit_scrollback`) | — | Как раньше |

### 2. `SyntheticInputGate`, предикат и `write_epoch`

```rust
struct SyntheticGateInner {
    closed: bool,            // гейт для Synthetic
    recovery_blocked: bool,  // гейт для RecoveryControl
    write_epoch: u64,        // +1 только при реальной смене значения closed
    scope_key: String,
    guard_id: String,
    epoch: u64,
    owner_pid: u32,
    owner_start_time: u64,   // всегда из ОС (process_start_token)
    active_questions: BTreeSet<String>,
}
struct SyntheticInputGate { inner: std::sync::Mutex<SyntheticGateInner> }

fn synthetic_blocked_now(gate_epoch_of_cmd: u64, inner: &SyntheticGateInner) -> bool {
    inner.closed || gate_epoch_of_cmd != inner.write_epoch
}
```

Гейт — отдельный объект: его нельзя смешивать с `UserWriteGate` и `crate::platform::PtyInputGuard`. `closed` и `write_epoch` пишет только сервер под `gate.inner` внутри `guard_store` после durable коммита sidecar. Актор только читает общий `Arc<SyntheticInputGate>`, не хранит локального кэша флага, не берёт `guard_store`/`user_writes` и не держит `gate.inner` во время чистки коллекций или ожиданий.

`write_epoch` инкрементируется только при реальной смене значения `closed` (`false → true` и `true → false`). Повторный `acquire` при уже закрытом гейте и release-intent при уже открытом `closed` эпоху не меняют. Благодаря этому старый `Synthetic` элемент с `gate_epoch < write_epoch` отбрасывается и после `release`, то есть открытие гейта не «оживляет» старые хвосты ни в одном канале (`data_rx`, `deferred_data_command`, `pending_writes`, `write_tx` Windows).

### 3. Дисциплина мьютексов и каналов

- `data_tx` — bounded tokio `mpsc` на 1024; `control_tx` — unbounded `std::sync::mpsc`; `write_tx` на Windows — unbounded `std::mpsc`.
- Постановка любой `Synthetic` команды — одна атомарная секция под `gate.inner`: проверка `!inner.closed`, снятие `gate_epoch = inner.write_epoch`, неблокирующий `try_send` (Unix) или `send` в unbounded (Windows), отпускание мьютекса. `TrySendError::Full` → `pty_input_queue_full` до принятия команды. `send().await` и `blocking_send` не используются нигде.
- Порядок захвата: `guard_store → user_writes → gate.inner`. `gate.inner` — всегда самый внутренний мьютекс: внутри него не захватываются другие мьютексы, не выполняются `.await` и не ожидаются каналы ответа. Единственное допустимое действие помимо чтения/установки флагов и неблокирующей постановки — один неблокирующий `write(2)` в единой точке Unix.
- `Activate`/`Deactivate` ставятся в `control_tx` строго под `guard_store` (неблокирующий `send` + обязательный `wake_actor()`), чтобы исключить инверсию порядка двух барьеров разными потоками. Все `recv_timeout` выполняются после полного отпускания `guard_store` и `gate.inner`.

Внутренние маркеры различают два класса отказа и никогда не смешиваются: `GuardRejectedBeforeEnqueue` (до постановки, на проводе `input_guard_active`) и `GuardCancelledInFlight` (после принятия, на проводе `input_guard_cancelled_inflight`). Отказ до постановки не трогает очередь и не нарушает FIFO других команд. Инвариант «один RPC-вызов = не более одной постановки в очередь» обеспечивается сборкой многоэлементных вызовов в один буфер: `pane.send_keys` — конкатенация энкодированных клавиш, `pane.send_input` и `pane.send_text --submit` — одна команда `SubmitUserInput`, Copilot focus-байты raw `agent.prompt` — префикс буфера текста той же команды. Поэтому `input_guard_active` означает 0 принятых элементов всего вызова, а не только последней части.

### 4. Точки фильтрации и физическая линеаризация на Unix

1. **Handle enqueue** (под `gate.inner`, до постановки): `Synthetic` при `closed` → `GuardRejectedBeforeEnqueue` → `input_guard_active`; `RecoveryControl` при `recovery_blocked` → `input_guard_recovery_blocked`. `UserAttach`/`ActorInternal`/`SyntheticForce` не ограничиваются.
2. **`handle_data_command`**: принятая команда проверяется под `gate.inner` перед `enqueue_write`; заблокированная не ставится в `pending_writes`, её ожидающий `reply` получает `GuardCancelledInFlight`, связанный `active_submission` отменяется.
3. **`drain_user_input_during_submission`**: проверка до `pending_writes`; заблокированная команда не откладывается, а завершает `active_submission` (или собственный `reply`) ошибкой `GuardCancelledInFlight`. Caller `agent.prompt` не висит до echo-таймаута и не получает `agent_prompt_lost`.
4. **`flush_pending_writes_once`**: ранний отброс головы `PendingWrite` с отменой всего `Synthetic` `active_submission` (включая хвост текста и будущий `Enter`), затем — физическая линеаризация.
5. **`start_submission_enter` и echo-retry** (`expire_submission_echo`): `Enter` ставится через `enqueue_submission_write` с тем же `origin`/`gate_epoch` и пишется только через защищённую секцию; при закрытом гейте `Enter` не ставится, а `active_submission` отменяется.

Физическая линеаризация: в `unix.rs` ровно одно место записи в PTY master — `self.file.as_ref().write(chunk)` в `flush_pending_writes_once` (`unix.rs:1233`; остальные обращения к `self.file` — `read`, `as_raw_fd`, `duplicate_cloexec_fd`). Хелпер `write_gated_locked` берёт `gate.inner`, вычисляет предикат для `(origin, gate_epoch)`; если заблокировано — отпускает мьютекс и возвращает `BlockedByGate` (вызывающий код уже вне мьютекса удаляет `PendingWrite` и отменяет `active_submission`), если не заблокировано — не отпуская `gate.inner` выполняет ровно один неблокирующий `write(2)` на дескрипторе с `O_NONBLOCK` (`fd::set_nonblocking`, `unix.rs:503`) и сразу отпускает мьютекс. Обработка `Ok(n)`, `WouldBlock`, `Interrupted`, прочих ошибок, сдвиг offset, перевод фазы `ActiveSubmission` и `flush` (на Unix no-op) выполняются после освобождения `gate.inner`.

**Доказательство отсутствия TOCTOU и мгновенности `acquire`.** `closed` и `write_epoch` пишет только сервер под `gate.inner`, и каждый физический `write(2)` происходит внутри секции `gate.inner` вместе с проверкой этих же полей — проверка и запись образуют одну неделимую критическую секцию по отношению к переходу `closed: false → true`. Пусть в `t0` сервер захватил `gate.inner` и установил `closed = true`, `write_epoch = W0 + 1`. Любой старый `Synthetic` `write(2)` с `gate_epoch = W0`: (а) если его секция началась до `t0` — он уже завершился в ядре до того, как сервер смог захватить мьютекс; (б) если его секция начнётся после — он увидит `closed == true` либо (если `release` уже открыл гейт) `gate_epoch != write_epoch` и выйдет без `write(2)`. Следовательно, ни один старый `Synthetic` байт физически не может быть записан после точки установки `closed = true`, независимо от планировщика, `WouldBlock` и последующего `release`. Поэтому на Unix `acquire` возвращает `barrier_confirmed: true` сразу после коммита sidecar и установки `closed = true`, без ожидания ack актора.

Фактические значения `AGENT_PROMPT_ECHO_TIMEOUT` (5 с в non-test, 30 с в `cfg(test)`) и `AGENT_PROMPT_ECHO_RETRIES = 1` задают лишь фоновую верхнюю границу `AwaitingEcho`; закрытие гейта сбрасывает ожидание через `wake_actor()` + `Activate` и через отмену в точках 2–5 за миллисекунды.

### 5. Control-барьеры актора

`PtyIoControlCommand::InputGuardBarrier` обрабатывается в `drain_control_commands()`, которая вызывается в начале каждой итерации цикла актора и после `wake_actor()`, до `handle_data_command` и до проверки фазы `active_submission`. Барьер никогда не откладывается (в отличие от `BeginHandoff`) и никогда не попадает в `deferred_data_command`.

`Activate { guard_id, epoch, reply }`:
1. Коротко под `gate.inner` прочитать снимок `(closed, recovery_blocked, write_epoch)` и отпустить мьютекс.
2. Отменить `active_submission` с `origin == Synthetic` (`cancelled_by_guard`): снять ожидание Enter и echo-retry, убрать его `PendingWrite`, завершить `reply` ошибкой `GuardCancelledInFlight`. `UserAttach` submission не трогается.
3. Вычистить `pending_writes` и `deferred_data_command` и дренировать `data_rx.try_recv()` до пустоты: удалить `Synthetic` по критерию `origin == Synthetic && (snapshot.closed || item.gate_epoch != snapshot.write_epoch)`. Не-Synthetic команды и свежие `Synthetic` (`gate_epoch == snapshot.write_epoch && !snapshot.closed`) складываются в локальный `Vec<PtyIoDataCommand>` и сразу воспроизводятся в исходном FIFO-порядке через `handle_data_command` (или `deferred_data_command` при живом `active_submission`) — без потерь, дублей и перестановок. Удалённые отдельные команды с собственным `reply` получают `GuardCancelledInFlight`; `PendingWrite` без `reply` удаляются без отправок; fire-and-forget удаляются с логом.
4. `reply.send(Ok(()))` в `sync_channel(1)`. Флаг `closed` актор не меняет. На Unix сервер этот `reply` в `acquire` не ждёт.

`Deactivate { guard_id, epoch, reply }` зачищает устаревшие элементы по `origin == Synthetic && item.gate_epoch != snapshot.write_epoch`, не трогая свежие; `reply` в `release` не ожидается.

### 6. Windows: `run_writer` и FIFO-барьер

`run_writer` (`src/pty/actor.rs:313-345`) синхронно исполняет `for command in write_rx` и только он пишет в ConPTY. В варианты `PtyIoWriteCommand` `Write` и `SubmissionPart` добавляются `origin` и `gate_epoch`, добавляется новый вариант `InputGuardBarrier { reply }` без байтов.

Постановка `Synthetic` в `write_tx` — строго под `gate.inner` (проверка `closed`, снятие эпохи, неблокирующий `send`). Барьер при `acquire` отправляется сервером в той же критической секции `guard_store` сразу после установки `closed = true` и отпускания `gate.inner`: пока держится `guard_store`, ни один другой поток не может открыть гейт, а новая `Synthetic` команда требует `gate.inner`, где уже стоит `closed = true` — значит между установкой флага и отправкой барьера новая `Synthetic` команда в `write_tx` попасть не может, а все старые стоят в FIFO строго раньше барьера.

В `run_writer` вариант `InputGuardBarrier` сразу отвечает `reply.send(())`: факт получения барьера означает, что все предшествующие `write_and_flush` завершены или отброшены. Для `Write`/`SubmissionPart` выполняется короткая секция под `gate.inner` с вычислением предиката, мьютекс отпускается **до** любого I/O; при `blocked` команда не пишется, а `SubmissionPart` передаёт `GuardCancelledInFlight` в канал завершения посылки (повторный `send` в уже отвечённый канал игнорируется, ошибка логируется один раз); при `!blocked` выполняется обычный `write_and_flush` вне мьютекса.

Граница гарантии: при `barrier_confirmed: true` (ack получен за 150 мс) после этой точки ни один старый `Synthetic` байт не попадёт в ConPTY — ни до, ни после последующего `release` (благодаря `write_epoch`). В промежутке от установки `closed = true` до ack уже начатый `write_and_flush` одной порции мог завершиться, поэтому защищённый overlay монтируется только после `barrier_confirmed: true`. При истечении 150 мс `acquire` возвращает активный закрытый guard с `barrier_confirmed: false`; вызывающий открывает незащищённый режим и делает фоновый `release`. Во `run_input_forwarder`/`write_submission_part` проверка `closed` выполняется до первой части посылки (`input_guard_active`), а перед каждой следующей частью — `!closed && gate_epoch == write_epoch`; при нарушении оставшиеся части не ставятся, а caller получает `input_guard_cancelled_inflight`. Уведомление о закрытии гейта будит ожидание между частями, чтобы не ждать искусственный `delay`.

### 7. Порядок `acquire`/`adopt`/`release`

Все изменения `closed`/`recovery_blocked`/`write_epoch` выполняются под `gate.inner` внутри секции `guard_store` сразу после успешного durable коммита `guards.json` (tmp + fsync + rename). Один коммит на вызов.

`acquire` (после inline liveness/self-heal и проверки принадлежности `owner_pid` панели):

- **(a) Tombstone первым делом:** `released_tombstones` содержит `question_id` → `{ guard_id: tombstone.guard_id, epoch, state: "released", already_released: true, barrier_confirmed: false }`; гейт не закрывается, `write_epoch` не меняется. Tombstone проверяется по `question_id` независимо от токена.
- **(b) Записи нет или `state == released`:** новая запись с `owner = (owner_pid, os_start_time)`, `guard_id`, `epoch = prev + 1`, `active_questions = { question_id }`, `question_tokens = { question_id: token? }`, `state = active`; коммит; затем `closed = true`, `recovery_blocked = true`, `write_epoch += 1` только если `closed` менялся `false → true`; `Activate` под `guard_store` + `wake_actor()`; `barrier_confirmed` — Unix сразу `true`, Windows через барьер и `recv_timeout(150 мс)` вне мьютексов.
- **(c) Прежний владелец мёртв:** implicit-adopt — новый владелец, `epoch += 1`, `question_id` добавляется, токены остальных вопросов сохраняются, `state = active`, коммит, затем те же действия с гейтом и барьером; ответ включает `adopted: true`.
- **(d) Прежний владелец жив:** чужой `owner_pid` → `input_guard_owner_alive`; чужой `scope_key` → `input_guard_conflict`; совпадение `owner_pid` и `scope_key` → идемпотентное добавление `question_id` и перезапись `question_tokens[question_id]` одним коммитом (при сбое коммита прежний токен сохраняется и возвращается `input_guard_persistence_error` без изменения `closed`/`write_epoch`/`active_questions`), `epoch` не меняется, `Activate` отправляется всегда, `barrier_confirmed` — по правилам (b).

`adopt` применяет (c) или (d) и не вытесняет живого чужого владельца. `detach` с `session_teardown` пишет только наблюдаемую метку; `detach` с `process_exit` при живом владельце ничего в гейте не меняет.

`release` (params `{ pane_id, question_id?, guard_id?, owner_pid, reconcile_stale?, question_token? }`, поле `force` отсутствует, структура с `#[serde(deny_unknown_fields)]`):

- Предварительная проверка `guard_id`: несовпадение с записанным → `input_guard_stale` без изменений.
- **Шаг 1 — release-intent** (`question_id` указан и отсутствует в `active_questions`, либо записи нет, либо `state == released`): при живой чужой записи с непустыми `active_questions` → `input_guard_owner_alive` без tombstone; иначе создаётся durable tombstone `{ question_id, guard_id, released_at_ms, question_token? }`. Если `active_questions` осталось непустым — гейт не открывается (`guard_still_active: true`, `closed` остаётся `true`, `write_epoch` не меняется, `Deactivate` не шлётся). Если пусто — коммит `state = released`, затем `recovery_blocked = false`, `closed = false`, `write_epoch += 1` только при смене `closed`, `Deactivate` + `wake_actor()` под `guard_store`, ответ `guard_still_active: false`. Release-intent по построению не может снять активный вопрос с другим токеном: ветка применяется только при `question_id ∉ active_questions`.
- **Шаг 2 — `reconcile_stale: true`:** разрешён только при мёртвом записанном владельце. Если записанный владелец жив и совпадает с вызывающим — трактуется как обычный `release` шага 3 с проверкой токена; если жив и чужой — `input_guard_owner_alive` без изменений. При мёртвом владельце снимается указанный `question_id` (или все при `question_id: null`), пишутся tombstones с `question_token` снятых вопросов, токены остальных сохраняются. Пустой результат → шаг 4; непустой → коммит `state = suspended_dead_owner`, гейт не трогаем, ответ `guard_still_active: true`.
- **Шаг 3 — обычный `release`** (`question_id ∈ active_questions`): при живом владельце чужой `owner_pid` → `input_guard_owner_alive`; при совпадении — сначала проверка токена: передан и `question_tokens[question_id]` существует и отличается → `input_guard_stale` без изменения guard и без tombstone (fencing, C-B2); иначе вопрос снимается, токен удаляется, пишется tombstone. При мёртвом владельце и чужом `owner_pid` без `reconcile_stale` → `input_guard_stale` без изменений.
- **Шаг 4 — полное снятие:** при ошибке коммита в памяти ничего не меняется, гейт остаётся закрытым, возвращается `input_guard_persistence_error`. После успешного коммита под `gate.inner` выставляются `recovery_blocked = false`, `closed = false` и `write_epoch += 1` только если `closed` был `true`; затем под `guard_store` отправляется `Deactivate` + `wake_actor()` без ожидания ack, и ответ возвращается сразу.
- **Шаг 5** — порядок мьютексов `guard_store → gate.inner`, никаких `.await`, `recv`/`recv_timeout` и ожиданий `reply`; `gate.inner` отпускается до отправки ответа клиенту.
- **Шаг 6** — операторская очистка: внутренняя функция `server_force_clear` вызывается только из локального CLI `herdr pane input-guard clear <pane>`, снимает guard целиком (tombstones со своими токенами, `question_tokens` очищается), коммитит `state: released`, открывает гейт по общим правилам, шлёт `Deactivate` + `wake_actor()` и пишет audit-запись. RPC `release` с `force` возвращает `invalid_request` и гейт не открывает.

`question_id: null` допустим только с `reconcile_stale: true`; при этом `owner_pid` вызывающего всё равно обязан принадлежать процессам панели.

### 8. `question_token` (per-attempt fencing, C-B2 / R5d-B1)

Токен — опциональное wire-поле `#[serde(default)]` в `acquire`/`adopt`/`release` (1..=64 символа `[A-Za-z0-9_-]`), в ответе — эхо с `skip_serializing_if`. Сервер хранит `question_tokens: BTreeMap<question_id, token>` в записи guard (sidecar `guards.json`, переживает implicit-adopt и рестарт) с инвариантом `keys ⊆ active_questions`: токен пишется при каждом добавлении/подтверждении вопроса (ветки (b)/(c)/(d)) и удаляется при любом снятии (шаги 1–3 и `server_force_clear`), копируясь в tombstone.

Токен — не секрет и не авторизация (авторизация — `owner_pid` + peer-pid + принадлежность панели); он лишь отличает попытки `acquire` одного вопроса. Клиент выдаёт новый токен на каждую попытку, поэтому уже отправленный по другому соединению `release(Q, T1)` прежней попытки, применённый сервером после нового `acquire(Q, T2)`, получает `input_guard_stale` без изменения guard и tombstones. Fencing выполняется сервером по записанному токену и не зависит от того, успел ли клиент удалить отложенную запись повтора. Токен не передаётся только там, где снимаются уже разрешённые вопросы прошлого поколения.

### 9. Persistence, liveness и рестарты

Каталог `input-guard-state-v1/` в state-директории Herdr:

- `guards.json` — небольшой атомарный JSON (tmp + fsync файла + rename) с записью guard на панель: `pane_id`, `terminal_id`, `scope_key`, `guard_id`, `epoch`, `owner_pid`, `owner_start_time`, `active_questions`, `question_tokens`, `state` (`active | suspended_dead_owner | released`), `released_tombstones` (последние 2000, поле `question_token` опционально для старых записей), `last_detach`, `next_epoch`, последнее сохранённое значение `state_version`, `active_consumer: { consumer_id, pid, process_start_time, terminal_id, session_id, session_file? } | null`, `known_session_files` (до 16 путей), `next_queue_seq`.
- `outbox/<pane_id>/<queue_seq>-<hash_prefix>.json` — отдельный атомарный файл на запись; при `persisted` файл удаляется после коммита tombstone в `guards.json`.

Liveness: `(owner_pid, process_start_time из ОС)` проверяется синхронно (a) в начале каждого из пяти guard RPC, (b) в `agent.start` и `agent_resume` **до** любой проверки `input_guard_owner_alive`, (c) в `agent.prompt` и raw `send_*` при наличии записи guard в памяти, (d) в `agent.prompt_status` и `agent.prompt_next`; плюс фоновый sweep с фиксированным интервалом 2 с (`GUARD_LIVENESS_SWEEP_INTERVAL`), не зависящий от `process_exited` foreground shell. Переход в `suspended_dead_owner`: `closed` для `Synthetic` остаётся `true`, `recovery_blocked = false`, `active_questions` и outbox сохраняются (outbox held). Self-heal на читающих путях коммитится best-effort, на изменяющих — входит в единственный коммит запроса.

Регистрация consumer проверяется по `(pid, process_start_time, terminal_id)`; при невалидной регистрации `structured_consumer: false`, а `prompt_next` возвращает `reason: "consumer_stale"`.

Рестарты:
- **Live handoff** (`server.live_handoff`): до приёма RPC новый сервер читает `guards.json` и сканирует `outbox/`; живой владелец → гейт с `closed = true, recovery_blocked = true`, полные `active_questions` и `question_tokens`, re-arm `Activate` в новые акторы; `released` → сразу `closed = false`; мёртвый владелец → `suspended_dead_owner`. Записи `inflight` и `in_memory` переводятся в `queued` (их `session_file` — в `previous_session_files`), дедуп при доставке исключает дубли.
- **Холодный рестарт / `restore`**: `terminal_id` новый, владельцы мертвы → `suspended_dead_owner`; `agent start` и `UserAttach` работают сразу, случайный старый `Synthetic` скрипт в новый shell не выстрелит. Записи `inflight`/`in_memory` → `queued`. Панель, которой больше нет, помечает свои записи `orphaned`. Запись `released` на диске (рестарт между коммитом и выставлением `closed = false`) создаёт гейт сразу открытым с новым `write_epoch`.

### 10. Durable outbox

Запись: `delivery_id`, `text`, серверный `body_hash` (SHA-256 от `text`; присланный клиентом несовпавший `body_hash` → `invalid_request`), `target_pane_id`, монотонный `queue_seq`, `status` (`queued | inflight | in_memory` в per-item файле, `persisted` — в tombstone-карте `guards.json`), `metadata`, `session_id`/`session_file`/`entry_id`, `previous_session_files`, `consumer_id`, `lease_generation` (+1 при каждом захвате), `inflight_since`, `reservation_expires_at` (lease 20 с), `attempts` (диагностика), `consecutive_unobserved`, `eligible_after_ms`, `created_at`, `persisted_at`. Полей `coalesce_key`, `complete_submission`, `cleaned_submission` в проекте нет.

Лимиты на панель: 1000 незавершённых записей и 32 МиБ текста; превышение → `prompt_outbox_full` без приёма записи и без расхода места на диске. Терминальные `persisted` — компактная карта последних 5000 `delivery_id` в `guards.json` с вытеснением самых старых по `persisted_at`; переход в `persisted` — сначала коммит tombstone, затем удаление per-item файла (оставшийся файл игнорируется как менее приоритетный). Обратный переход из `persisted` никогда не выполняется.

`state_version` — живой per-pane счётчик в `OutboxState` под outbox `Mutex`, инициализируется `max(saved, unix_now_ms)` и растёт в памяти без перезаписи `guards.json` на `prompt_next`/`prompt_ack`/`prompt_nack`/`prompt_wait`.

**Единое правило сброса `in_memory → queued`** (одинаково во всех местах): только (а) при старте сервера Herdr (вместе с `inflight`) или (б) в `prompt_consumer_register` при смене `active_consumer.consumer_id` (новый `consumer_id` выдаётся на каждый `session_start`, включая `reload` в том же процессе) или при смене `session_id` относительно `active_consumer.session_id`. Повторная регистрация с теми же `consumer_id` и `session_id` и `session_tree` `in_memory` не сбрасывают; при сбросе прежний `session_file` записи добавляется в `previous_session_files`, `consumer_id` выдачи очищается, `state_version` увеличивается один раз. Дубли исключены обязательным дедупом D4 перед отправкой.

`prompt_next` (атомарно под outbox lock, `now_ms = unix_now_ms()`): шаг 0 — `expire_due_leases_locked(now_ms)` (каждая `inflight` с `reservation_expires_at <= now_ms` один раз переводится в `queued` с очисткой `reservation_expires_at`/`consumer_id` выдачи и сохранением `queue_seq`, `consecutive_unobserved`, `eligible_after_ms`; перезаписываются только per-item файлы переведённых записей; при переводе ≥1 записи один `state_version += 1` и `notify_all`); шаг 1 — сверка `consumer_id`/`session_id` с `active_consumer` (`consumer_stale`); шаг 2 — `gate.closed` (`input_guard_active`, уборка шага 0 при этом уже выполнена); шаг 3 — живая `inflight` (`inflight_busy`), иначе кандидат с минимальным `queue_seq` среди `queued` с `eligible_after_ms <= now_ms` (`in_memory` пропускаются — нет HOL-блока), иначе `empty`; шаг 4 — выдача в `inflight` (`reservation_expires_at = now_ms + 20_000`, `lease_generation += 1`, `attempts += 1`, `eligible_after_ms = 0`), запись только её per-item файла, один `state_version += 1` + `notify_all`.

`prompt_nack` (`release_reservation: true`): сначала `expire_due_leases_locked`, затем применяется только к живой `inflight` с тем же `consumer_id` (иначе `ignored: true` без изменения записи и без роста `state_version`); переводит в `queued` без инкремента `attempts`. При `reason == "send_unobserved"` — `consecutive_unobserved += 1` (персистится в per-item файле) и при `>= 3` `eligible_after_ms = now + 60000`, иначе 0; при прочих `reason` (например `"busy"`) счётчик не растёт и `eligible_after_ms = 0`. Успешный `prompt_ack` сбрасывает оба поля в 0. Параметра `attempt` в протоколе нет.

`prompt_ack`: `persisted: false` — только от текущего `active_consumer` и при совпадающем `lease_generation` (иначе `consumer_stale`), переводит в `in_memory` с сохранением тела `text`, очисткой `reservation_expires_at`, сбросом backoff и одним `state_version += 1`; повтор с тем же `lease_generation` и `entry_id` идемпотентен. `persisted: true` — требует непустой `session_file` из `known_session_files` панели или `previous_session_files`/`session_file` записи (иначе `invalid_request`), непустой `entry_id`, непустой `session_id` из заголовка `type:"session"` файла; валидная строка на диске принимается независимо от устаревшего `lease_generation`. `body_hash` не совпал → `delivery_conflict`; запись не найдена → `delivery_not_found`. `persisted` необратим: повторный `persisted: false` возвращает `status: "persisted", already_acknowledged: true`.

`agent.prompt` с `queue: true`: `delivery_id` обязателен (1..=256), `text` непустой и `≤ 1 МиБ`; проверка существования `(pane_id, delivery_id)` и tombstone-карты идёт **до** проверок guard/`Blocked`/readiness. Существующая запись с тем же `body_hash` → текущий статус и `queue_seq` без нового enqueue; другой `body_hash` → `delivery_conflict`; новая → лимиты, атомарный per-item файл `queued`, `state_version += 1`, ответ `{ delivery_id, queue_status, queue_seq, state_version }` через четыре опциональных поля `AgentPromptResult` с `skip_serializing_if` (при raw `queue != true` все `None`, сериализация не меняется). В PTY при `queue: true` — 0 байт; автоматической конвертации outbox в raw PTY нет никогда. Raw-режим проверяет гейт (с inline liveness) до `Blocked`; `force: true` переводит origin в `SyntheticForce` и пропускает гейт и `Blocked` с audit.

`prompt_wait` — строго версионный edge-triggered long-poll на собственной `Condvar` outbox store в потоке-waiter вне главного app-цикла; `guard_active` кэшируется в `OutboxState` под outbox lock, поэтому `prompt_wait` никогда не берёт `guard_store` или `gate.inner`, а на время сна outbox mutex освобождается. На входе под outbox lock: `expire_due_leases_locked`, чтение `state_version`; если `sv > after_version` — немедленный `{ changed: true }`. Иначе `wait_ms` считается только по строго будущим дедлайнам (`reservation_expires_at > now_ms` у живых `inflight` и `eligible_after_ms > now_ms` у отложенных `queued`), `min` с `timeout_ms`, и выполняется `wait_timeout_while(..., |st| st.state_version <= after_version)`. После пробуждения под outbox lock снова вызывается `expire_due_leases_locked`, и `{ changed: true }` даётся только при итоговом `state_version > after_version`; иначе `{ changed: false }` **без** инкремента `state_version`.

**Доказательство отсутствия горячего цикла.** (1) Истёкший lease при закрытом guard: первый `prompt_wait` переводит `inflight → queued` (`reservation_expires_at = 0`), `state_version` растёт `V → V+1`, ответ `{ changed: true, state_version: V+1 }`. Следующие вызовы с `after_version = V+1` не находят запись среди `inflight` и не видят её в `future_deadlines` (её `eligible_after_ms <= now_ms`), поэтому каждый из пяти подряд `prompt_wait(timeout_ms = 300)` спит полные ~300 мс и возвращает `{ changed: false }` без роста `state_version`. (2) Конец серверного backoff: пробуждение по дедлайну `eligible_after_ms` возвращает `{ changed: false }` без изменения `state_version`; клиент запускает pump, `prompt_next` выдаёт запись (если `!guard.closed`); следующий `prompt_wait` с тем же `after_version` пересчитывает `future_deadlines` фильтром `eligible_after_ms > now_ms` — истёкший дедлайн в список не входит, поэтому вызов спит полные `timeout_ms`. (3) Никаких пробуждений по условию «есть свободная `queued` запись» и никаких `changed: true` по одному и тому же уже прошедшему дедлайну.

### 11. Wire-формат, примеры и коды ошибок

Запрос — одна строка JSON + `\n`: `{"id":"<id>","method":"<method.name>","params":{...}}`; поле `id` обязательно, handshake/`jsonrpc`/auth нет. Ответ — одна строка: `{"id":"...","result":{"type":"<variant>", ...}}` либо `{"id":"...","error":{"code":"...","message":"..."}}`. Одно соединение = один запрос → один ответ → закрытие (long-poll `prompt_wait` держит своё соединение). Неизвестный метод на старом сервере → `invalid_request`.

```json
{"id":"1","method":"pane.input_guard.status","params":{"pane_id":"p3"}}
{"id":"1","result":{"type":"input_guard_status","supported":true,"state_version":120,
 "guard":{"guard_id":"g-…","epoch":2,"scope_key":"ask-user","active_questions":["q1"],
          "active_question_count":1,"state":"active","owner_pid":4242,"owner_start_time":9918273},
 "outbox_queued_count":3,"structured_consumer":true}}

{"id":"2","method":"pane.input_guard.acquire","params":{"pane_id":"p3","scope_key":"ask-user",
 "question_id":"q1","guard_id":"g-…","owner_pid":4242,"question_token":"T2"}}
{"id":"2","result":{"type":"input_guard_acquire","guard_id":"g-…","epoch":2,"state":"active",
 "already_released":false,"barrier_confirmed":true,"question_token":"T2"}}

{"id":"3","method":"pane.input_guard.release","params":{"pane_id":"p3","question_id":"q1",
 "guard_id":"g-…","owner_pid":4242,"question_token":"T2"}}
{"id":"3","result":{"type":"input_guard_release","released":true,"guard_still_active":false,
 "state":"released","guard_id":"g-…"}}

{"id":"4","method":"pane.input_guard.adopt","params":{"pane_id":"p3","scope_key":"ask-user",
 "question_id":"q2","guard_id":"g-…","owner_pid":5151,"question_token":"T3"}}
{"id":"4","result":{"type":"input_guard_adopt","guard_id":"g-…","epoch":3,"state":"active",
 "already_released":false,"adopted":true,"barrier_confirmed":true,"question_token":"T3"}}

{"id":"5","method":"pane.input_guard.detach","params":{"pane_id":"p3","guard_id":"g-…",
 "reason":"session_teardown","owner_pid":4242}}
{"id":"5","result":{"type":"input_guard_detach","state":"active","closed_gate":true}}

{"id":"6","method":"agent.prompt_status","params":{"pane_id":"p3"}}
{"id":"6","result":{"type":"prompt_status","supported":true,"state_version":120,
 "structured_consumer":true,"counts":{"queued":2,"inflight":1,"in_memory":0}}}

{"id":"7","method":"agent.prompt_consumer_register","params":{"pane_id":"p3","consumer_id":"c-1",
 "pid":4242,"session_id":"s-1","session_file":"/tmp/s-1.jsonl","previous_session_file":"/tmp/s-0.jsonl"}}
{"id":"7","result":{"type":"prompt_consumer_register","ok":true,"state_version":121}}

{"id":"8","method":"agent.prompt_next","params":{"pane_id":"p3","consumer_id":"c-1","session_id":"s-1"}}
{"id":"8","result":{"type":"prompt_next","state_version":122,"item":{"delivery_id":"d-1",
 "text":"…","body_hash":"…","queue_seq":7,"lease_generation":1,
 "previous_session_files":[],"known_session_files":["/tmp/s-1.jsonl"]}}}

{"id":"9","method":"agent.prompt_ack","params":{"pane_id":"p3","delivery_id":"d-1","body_hash":"…",
 "persisted":true,"session_id":"s-1","session_file":"/tmp/s-1.jsonl","entry_id":"e-9",
 "consumer_id":"c-1","lease_generation":1}}
{"id":"9","result":{"type":"prompt_ack","ok":true,"status":"persisted","state_version":123}}

{"id":"10","method":"agent.prompt_nack","params":{"pane_id":"p3","delivery_id":"d-1",
 "consumer_id":"c-1","reason":"send_unobserved","release_reservation":true}}
{"id":"10","result":{"type":"prompt_nack","ok":true,"state_version":124}}

{"id":"11","method":"agent.prompt_wait","params":{"pane_id":"p3","after_version":124,"timeout_ms":30000}}
{"id":"11","result":{"type":"prompt_wait","changed":false,"guard_active":false,"state_version":124}}

{"id":"12","method":"agent.prompt","params":{"target":"p3","text":"…","queue":true,
 "delivery_id":"d-2","metadata":{"event_name":"task_done"}}}
{"id":"12","result":{"type":"agent_prompt","delivery_id":"d-2","queue_status":"queued",
 "queue_seq":8,"state_version":125}}
```

`ErrorBody` не меняется: ровно `code` и `message`, поля `data` нет. Повторяемые после снятия причины коды: `input_guard_active` (0 записанных байт), `pty_input_queue_full` (0 байт в канале), `agent_blocked`, `prompt_outbox_full`. `input_guard_owner_alive` означает живого владельца — автоматического повтора нет. Постоянные отказы: `invalid_request`, `delivery_conflict`, `input_guard_owner_mismatch`, `input_guard_conflict`. Прочие: `input_guard_stale` (несовпадение `guard_id`/владельца либо устаревший `question_token` — клиент один раз вызывает `status` и выбирает ветку по полям, не разбирая `message`), `input_guard_cancelled_inflight` (авто-повтор запрещён), `input_guard_persistence_error`, `input_guard_owner_not_pane_process`, `input_guard_dead_owner`, `input_guard_capability_unavailable`, `consumer_stale`, `delivery_not_found`. При `state == suspended_dead_owner` текст `message` для `input_guard_active` называет это состояние и подсказывает оператору `herdr pane input-guard clear <pane>`; код не меняется.

### 12. Совместимость и миграция

- `PROTOCOL_VERSION = 22`; `AgentManifest` и TOML-конфиг (`deny_unknown_fields`) не меняются; `src/api/schema/` не использует `deny_unknown_fields` для params, поэтому новые поля — только `#[serde(default)]`. Новые опциональные поля ответов — `#[serde(default, skip_serializing_if = "Option::is_none")]`, чтобы прежние wire fixtures не менялись.
- Новые RPC — новые варианты `Method` и `ResponseResult`; `ErrorBody` не меняется, поэтому все существующие конструкторы `ErrorBody { code, message }` компилируются без правок.
- Старый CLI 0.9.5 против нового сервера работает как раньше; новый клиент против старого сервера получает `invalid_request` на read-only probe (`pane.input_guard.status`, `agent.prompt_status`) и деградирует в legacy-режим, не попадая в ловушку игнорируемых полей старого сервера.
- Порядок выката (Herdr-часть): `InputOrigin` и `SyntheticInputGate` → барьеры и линеаризация → guard RPC + persistence + liveness → outbox RPC → сопутствующие исправления (`[paste#`, `send_keys`, Copilot focus, `send_text --submit`) → integration v11 asset. До появления нового `duty` в outbox просто нет записей; integration v11 можно включить сразу.
- Откат: записи `guards.json` и `outbox/` читаются только новым сервером; при откате на прежний Herdr панели работают как раньше, а накопленные записи outbox остаются на диске до следующего обновления.

### 13. Тест-план

Спецификационные сценарии покрывают наблюдаемое поведение; полный перечень — `final.md` §12.2 (Herdr), §12.3 (integration v11), §12.5 (живые приёмки). Ключевые группы: инвентарь origin; 0 байт и 0 принятых элементов при `input_guard_active`; `input_guard_cancelled_inflight` для начатой посылки; мгновенный `acquire` на Unix и `barrier_confirmed: false` на Windows за ~150 мс; отсутствие deadlock при заполненном `data_tx`; сохранность `UserAttach`/`ActorInternal` при `Activate`; fencing устаревшего `release`; `kill -9` владельца, PID reuse, live handoff и холодный рестарт; FIFO без HOL от `in_memory`; единое правило сброса `in_memory`; отсутствие горячего цикла `prompt_wait` (пять подряд вызовов по ~300 мс); backoff `consecutive_unobserved`; лимиты 1000/32 МиБ; неизменность `ErrorBody` и `PROTOCOL_VERSION`.

## Risks / Trade-offs

- [Граница гарантии — только транспорт Herdr] → прямая запись в `/dev/pts/<slave>` в обход Herdr, инъекция уровня ОС и осознанный операторский `--force` вне гарантии; формулировки требований говорят об «изоляции синтетического ввода на транспорте Herdr».
- [Fail-open при `barrier_confirmed: false` или недоступном Herdr] → диалог открывается в незащищённом режиме с индикацией; фоновый `release` запускается только при полученном активном ответе с `barrier_confirmed: false`, что пишет tombstone по ещё нерешённому вопросу и переводит повторный `acquire` в `already_released: true`.
- [At-least-once на рубеже «память сессии ↔ диск JSONL»] → `in_memory` снимает HOL-блок ценой возможного повтора при смерти Pi или смене сессии до персиста; для строк, уже попавших в JSONL, повторной отправки нет благодаря дедупу по `previous_session_files`/`known_session_files`.
- [Стоимость строгого порядка] → один `item` на проход и проверка idle перед каждым `sendMessage` замедляют разгребание большой очереди, но сохраняют точную атрибуцию `delivery_id`/`body_hash` и предсказуемый FIFO; склейки сообщений в проекте нет.
- [Серверный backoff ломает строгий FIFO] → после трёх подряд `send_unobserved` запись откладывается на 60 с и пропускается при выборе, чтобы одна сломанная запись не блокировала очередь; отступление намеренное, ограниченное и проверяемое.
- [Удержание outbox при `suspended_dead_owner`] → отложенные сообщения доставляются только после `session_start` нового владельца или операторского `clear`; состояние прозрачно отражается в `status` и в тексте `message` для `input_guard_active`.
- [Хранение tombstones 2000 и карты `persisted` 5000 на панель] → размер `guards.json` ограничен, но при вытеснении более 5000 записей между потерянным ответом и повтором возможен дубль; на практике требует > 5000 доставок в одну панель за время одного потерянного ответа.

## Migration Plan

Существующие сессии и панели работают без миграции: guard появляется только там, где клиент вызвал `acquire`, а outbox пуст до первого `agent.prompt` с `queue: true`. `guards.json` и каталог `outbox/` создаются лениво в state-директории Herdr; старые записи без `question_token` в tombstones и без `question_tokens` читаются как записи без токенов (fencing для них не применяется). При откате на прежний сервер накопленные файлы состояния не читаются и остаются на диске; повторное обновление подхватывает их как обычно.

## Resolved Questions

- Метрика подавленных state-driven байт фокуса: отдельный счётчик не вводился — подавление отражается только в существующем диагностическом логе (`InputOrigin::Synthetic` для state-driven переходов фокуса, `UserAttach` для внешнего attach-события терминала).
- Число одновременных `prompt_wait` waiter'ов на панель не ограничивается: каждый waiter обслуживается потоком своего соединения (модель server — thread-per-connection) и спит на `Condvar` без захвата `guard_store`/`gate.inner`; при необходимости лимит добавляется аддитивно.
- `herdr pane input-guard clear` не помечает outbox-записи панели: они остаются `queued` до следующего живого consumer (`prompt_consumer_register` той же панели). Операторский `clear` и операторский `release` (sentinel `owner_pid = 0`) доступны только вызывающему вне процесс-дерева целевой панели (`input_guard_forbidden`); на платформах без socket peer pid действует граница доверия «локальный сокет».
