# agent-input-guard Specification

## Purpose

Определяет транспортный контракт защиты ввода в PTY панели Herdr: явный `InputOrigin` на каждом пути записи, отдельный `SyntheticInputGate` с предикатом блокировки и `write_epoch`, control-барьеры актора, физическую линеаризацию записи на Unix и FIFO-барьер `run_writer` на Windows, пять RPC `pane.input_guard.*` с tombstones и `question_token`, persistence `guards.json`, inline liveness со sweep 2 с и durable prompt outbox с RPC `prompt_*`. Поведение официальной Pi integration v11 описывает capability `pi-input-pump`.

## Requirements

### Requirement: AIG-1.1. InputOrigin без Default и предикат blocks
Herdr SHALL помечать каждый путь записи в PTY явным `InputOrigin` без `Default` (`UserAttach`, `Synthetic`, `SyntheticForce`, `RecoveryControl`, `ActorInternal`), а предикат `blocks` SHALL возвращать `closed` для `Synthetic`, `recovery_blocked` для `RecoveryControl` и `false` для остальных origin. Отсутствие явного origin у production вызова записи SHALL быть ошибкой компиляции.

#### Scenario: Все production вызовы записи в PTY указывают origin
- **GIVEN** инвентарь production вызовов внутренних функций записи в PTY (`try_send_bytes`, `try_send_paste`, `try_send_focus_event`, `try_write_user_input`, `queue_submission`, `queue_echo_confirmed_submission`, `queue_user_input_submission`, `enqueue_write`, `enqueue_submission_write`, `write_terminal_response` и их Windows-аналоги), тестовые строки `restore.rs` исключены
- **WHEN** исходники собираются и проверяются автоматическим инвентарём
- **THEN** каждый вызов передаёт явный `InputOrigin`, а `InputOrigin` не реализует `Default`

#### Scenario: Предикат blocks различает origin
- **GIVEN** гейт с `closed = true` и `recovery_blocked = true`
- **WHEN** вычисляется `blocks` для `UserAttach`, `Synthetic`, `SyntheticForce`, `RecoveryControl` и `ActorInternal`
- **THEN** `Synthetic` даёт `closed`, `RecoveryControl` — `recovery_blocked`, а остальные origin дают `false`

### Requirement: AIG-1.2. Реестр путей записи и неблокируемые origin
Ввод attach-клиента SHALL иметь `UserAttach`, ответы терминала и DEC 2048 size-report — `ActorInternal`; при активном guard (`closed == true`) оба origin SHALL проходить без задержки, отбрасывания и переписывания во всех очередях актора, включая общий `pending_writes`. Панели без активного guard SHALL работать как раньше.

#### Scenario: UserAttach при активном guard не задерживается и не отбрасывается
- **GIVEN** панель с активным guard (`closed == true`) и живым владельцем
- **WHEN** attach-клиент шлёт клавиатуру, paste, IME, мышь, удержание клавиши, Backspace, Escape, `Ctrl+C` и `Ctrl+V` с одним Enter
- **THEN** все байты доходят до PTY без задержки, отбрасывания и переписывания

#### Scenario: Ответы терминала и size-report не блокируются
- **GIVEN** панель с активным guard (`closed == true`)
- **WHEN** актор пишет ответы терминала DA/color/cell-size и DEC 2048 size-report через общий `pending_writes`
- **THEN** байты с `origin = ActorInternal` записываются в PTY, `blocks` для них равен `false`

#### Scenario: Claude blocked без guard и shell pane run работают
- **GIVEN** панели Claude в состоянии `blocked` и shell-панели без активного guard
- **WHEN** выполняются `send-keys` для Claude и `pane run` для shell
- **THEN** оба вызова успешны и поведение панелей не меняется

### Requirement: AIG-1.3. Происхождение байт фокуса панели
Программный фокус от RPC `pane.focus`, `pane.focus_direction` и layout SHALL успешно менять фокус панели, а байты `\x1b[I`/`\x1b[O` в защищённую панель SHALL иметь `origin = Synthetic` и не записываться; фокус от внешнего attach-клиента SHALL оставаться `UserAttach` и не подавляться.

#### Scenario: RPC фокуса меняет фокус и не пишет синтетические байты
- **GIVEN** панель с активным guard (`closed == true`)
- **WHEN** вызывается `pane.focus` или layout меняет фокус на эту панель
- **THEN** фокус панели меняется, RPC возвращает успех, а байты `\x1b[I`/`\x1b[O` в защищённую панель не записываются

#### Scenario: Фокус внешнего attach-клиента не подавляется
- **GIVEN** панель с активным guard (`closed == true`) и внешний attach-клиент
- **WHEN** внешний клиент присылает событие фокуса
- **THEN** байты фокуса с `origin = UserAttach` записываются в PTY без подавления

### Requirement: AIG-2.1. SyntheticInputGate и предикат синтетической блокировки
`SyntheticInputGate` SHALL быть отдельным от `UserWriteGate` и `crate::platform::PtyInputGuard`; предикат `synthetic_blocked_now` SHALL вычисляться под `gate.inner` и блокировать `Synthetic` при `inner.closed || cmd.gate_epoch != inner.write_epoch`, `RecoveryControl` — при `inner.recovery_blocked`, а остальные origin SHALL NOT блокироваться.

#### Scenario: Synthetic блокируется по closed и по устаревшему gate_epoch
- **GIVEN** гейт с `write_epoch = W` и `Synthetic` элемент с `gate_epoch = W`
- **WHEN** `closed` равен `true`, либо `closed` равен `false`, но `write_epoch` стал `W + 1`
- **THEN** в обоих случаях `synthetic_blocked_now` возвращает `true` и элемент не записывается

#### Scenario: RecoveryControl блокируется только при recovery_blocked
- **GIVEN** гейт с `recovery_blocked = true` и `RecoveryControl` элемент
- **WHEN** вычисляется предикат блокировки
- **THEN** элемент блокируется, а при `recovery_blocked = false` тот же элемент не блокируется

### Requirement: AIG-2.2. Точка фильтрации 1: отказ до постановки в очередь
Постановка `Synthetic` команды в `data_tx` SHALL выполняться под `gate.inner` только через `try_send`: при `closed` вызов SHALL отклоняться до постановки внутренним маркером `GuardRejectedBeforeEnqueue` с кодом `input_guard_active` и нулём принятых элементов, при `Full` — `pty_input_queue_full`. `send().await` и `blocking_send` под мьютексом MUST NOT использоваться.

#### Scenario: Закрытый гейт отклоняет синтетические вызовы с нулём байт в PTY
- **GIVEN** панель с активным guard (`closed == true`)
- **WHEN** вызываются `pane.send_keys`, `pane.send_text` и raw `agent.prompt`
- **THEN** каждый вызов получает `error.code == "input_guard_active"`, в PTY записано 0 байт и в очередь принято 0 элементов вызова

#### Scenario: Переполненный data_tx даёт pty_input_queue_full
- **GIVEN** открытый гейт и заполненный `data_tx` на 1024 элемента
- **WHEN** выполняется синтетический вызов записи
- **THEN** вызов получает `error.code == "pty_input_queue_full"` и 0 принятых элементов вызова

### Requirement: AIG-2.3. Точки фильтрации 2–5 и отмена принятой посылки
Уже принятые `Synthetic` элементы SHALL проверяться под `gate.inner` в `handle_data_command`, в `drain_user_input_during_submission` до `pending_writes`, в `flush_pending_writes_once` с ранним отбросом головы `PendingWrite` и отменой связанного `Synthetic` `ActiveSubmission`, а также в `start_submission_enter` и echo-retry. Отмена SHALL завершать ожидающий `reply` caller'а ошибкой `input_guard_cancelled_inflight`.

#### Scenario: Гейт закрылся после начала посылки — хвост не доходит
- **GIVEN** начатая raw-посылка `agent.prompt` в фазе `AwaitingEcho` с непустым `pending_writes`
- **WHEN** гейт закрывается и актор обрабатывает очереди
- **THEN** незаписанный хвост и `Enter` не доходят до PTY, 0 записей после закрытия, а caller получает `error.code == "input_guard_cancelled_inflight"`

#### Scenario: Caller начатой посылки не получает Ok и не agent_prompt_lost
- **GIVEN** начатая raw-посылка `agent.prompt`, отменённая закрытием гейта
- **WHEN** актор отменяет `ActiveSubmission` и отвечает caller'у
- **THEN** caller получает `input_guard_cancelled_inflight`, а не `Ok` и не `agent_prompt_lost`, и не ждёт echo-таймаута

#### Scenario: Enter и echo-retry после закрытия не ставятся
- **GIVEN** активный `Synthetic` `ActiveSubmission` и закрытый гейт
- **WHEN** наступает `start_submission_enter` или echo-retry
- **THEN** `Enter` не ставится в `pending_writes`, а `ActiveSubmission` отменяется с `input_guard_cancelled_inflight`

### Requirement: AIG-2.4. Физическая линеаризация записи в PTY на Unix
Каждый фактический `write` в PTY master SHALL выполняться только в единственной точке `unix.rs:1233` внутри секции `gate.inner` вместе с проверкой предиката на дескрипторе, открытом с `O_NONBLOCK`; `gate.inner` SHALL отпускаться сразу после системного вызова, до обработки результата, сдвига offset, очередей и `flush`.

#### Scenario: После closed=true ни один старый Synthetic байт не записан
- **GIVEN** открытый гейт и `Synthetic` `PendingWrite` с записанным `gate_epoch`
- **WHEN** сервер под `gate.inner` устанавливает `closed = true` и увеличивает `write_epoch`
- **THEN** ни один старый `Synthetic` байт физически не записывается в PTY после этой точки, независимо от планировщика потоков и `WouldBlock`

#### Scenario: Обработка результата write выполняется вне мьютекса
- **GIVEN** успешный или `WouldBlock` результат `write(2)` в защищённой секции
- **WHEN** актор обрабатывает результат, сдвигает offset, обновляет очереди и вызывает `flush`
- **THEN** `gate.inner` уже отпущен и не удерживается на этой обработке

### Requirement: AIG-2.5. Коды ошибок на проводе и запрет авто-повтора
`ErrorBody` SHALL оставаться ровно `{ code, message }` без дополнительных полей. `input_guard_active` SHALL возвращаться только при синхронном отказе до постановки команды, `input_guard_cancelled_inflight` — при отмене уже принятой посылки, и клиенты MUST NOT выполнять автоматический повтор по `input_guard_cancelled_inflight`.

#### Scenario: JSON ошибки содержит ровно ключи code и message
- **GIVEN** ответ сервера на отклонённый и на отменённый синтетический вызов
- **WHEN** ответ разбирается как JSON
- **THEN** объект `error` содержит ровно ключи `code` и `message`, без `data`, `partial` и других полей

#### Scenario: input_guard_active означает ноль записанных байт
- **GIVEN** вызов при уже закрытом гейте, отклонённый до постановки
- **WHEN** вызывающий читает `error.code == "input_guard_active"`
- **THEN** ни один байт запроса не записан в PTY и повтор после снятия guard безопасен

#### Scenario: Автоматический повтор по input_guard_cancelled_inflight запрещён
- **GIVEN** caller raw `agent.prompt`, получивший `input_guard_cancelled_inflight`
- **WHEN** клиент выбирает следующее действие
- **THEN** автоматический повтор не выполняется, а исход классифицируется как неопределённый

### Requirement: AIG-2.6. Один вызов — одна постановка и дисциплина мьютексов
Один синтетический RPC-вызов SHALL ставить в очередь не более одной команды, а порядок захвата мьютексов SHALL быть `guard_store → user_writes → gate.inner`. Внутри `gate.inner` MUST NOT захватываться другие мьютексы, выполняться `.await` или ожидаться каналы ответа, и отказ до постановки MUST NOT нарушать FIFO других команд.

#### Scenario: Многоэлементный вызов отклоняется целиком
- **GIVEN** закрытый гейт и вызов `pane.send_keys` с несколькими клавишами
- **WHEN** вызов собирает клавиши в один буфер и пытается поставить одну команду
- **THEN** весь вызов отклоняется с `input_guard_active` и 0 принятых элементов вызова

#### Scenario: Отказ до постановки не нарушает FIFO
- **GIVEN** очередь с принятыми `UserAttach` и `ActorInternal` командами и закрытый гейт
- **WHEN** синтетический вызов отклоняется до `try_send`
- **THEN** очередь не меняется, порядок и состав остальных команд сохраняются

### Requirement: AIG-2.7. Операторский force и fire-and-forget вызовы
Операторский `--force` SHALL переводить origin в `SyntheticForce`, обходить гейт и ранний отказ `Blocked` с audit-записью. Fire-and-forget `send_text`/`send_keys` без ожидающего `reply` при отбросе уже принятых элементов SHALL удаляться из очередей с диагностическим логом без повторного ответа RPC.

#### Scenario: Операторский force пишет в PTY с audit
- **GIVEN** панель с активным guard (`closed == true`)
- **WHEN** оператор выполняет `pane send-text --force` или `agent prompt --force`
- **THEN** байты с `origin = SyntheticForce` записываются в PTY, а в audit пишется запись о принудительном обходе

#### Scenario: Fire-and-forget без повторных ответов
- **GIVEN** принятый fire-and-forget `pane.send_text`, чей RPC-ответ уже возвращён
- **WHEN** гейт закрывается до фактического flush и актор отбрасывает остаток
- **THEN** элемент удаляется с логом, повторного ответа RPC не отправляется и новых байт после закрытия нет

### Requirement: AIG-3.1. Control-барьеры и порядок их обработки
`PtyIoControlCommand::InputGuardBarrier` SHALL обрабатываться в `drain_control_commands` до проверки `active_submission` и до `handle_data_command`; барьеры MUST NOT попадать в `deferred_data_command` и MUST NOT откладываться.

#### Scenario: Барьер обрабатывается раньше data-команд и не откладывается
- **GIVEN** актор с активным `active_submission` в фазе `AwaitingEcho` и барьером в `control_tx`
- **WHEN** начинается итерация цикла актора
- **THEN** барьер обрабатывается первым, до проверки `active_submission` и до `handle_data_command`, и не попадает в `deferred_data_command`

### Requirement: AIG-3.2. Постановка барьеров под guard_store и пробуждение актора
Сервер SHALL отправлять `Activate` и `Deactivate` в unbounded `control_tx` строго под `guard_store` неблокирующим `send` и MUST вызывать `wake_actor()` сразу после отправки, чтобы актор не спал до `ACTOR_IDLE_POLL_MS = 1000` мс. Ожидание ack барьера в `release` не выполняется никогда.

#### Scenario: Порядок барьеров соответствует порядку переходов
- **GIVEN** два конкурирующих серверных потока `acquire` и `release` одной панели
- **WHEN** переходы сериализуются `guard_store`
- **THEN** порядок `Activate` и `Deactivate` в `control_tx` совпадает с порядком переходов гейта

#### Scenario: Актор просыпается без ожидания ACTOR_IDLE_POLL_MS
- **GIVEN** актор, спящий в ожидании событий, и закрытие гейта сервером
- **WHEN** сервер отправляет `Activate` и вызывает `wake_actor()`
- **THEN** актор просыпается сразу и не ждёт `ACTOR_IDLE_POLL_MS`

### Requirement: AIG-3.3. gate_epoch и write_epoch
Все `Synthetic` элементы (`data_tx` команды, `PendingWrite.gate_epoch`, `ActiveSubmission.gate_epoch`, Windows `PtyIoWriteCommand` `Write`/`SubmissionPart`) SHALL нести `gate_epoch`, снятый под `gate.inner` при enqueue. `write_epoch` SHALL инкрементироваться сервером под `gate.inner` только при реальной смене значения `closed`.

#### Scenario: Повторный acquire при закрытом гейте не меняет write_epoch
- **GIVEN** гейт с `closed = true` и `write_epoch = W`
- **WHEN** тот же живой владелец повторяет `acquire` или приходит release-intent при уже открытом `closed`
- **THEN** `write_epoch` остаётся `W`, а `closed` не меняется

#### Scenario: Старый gate_epoch отбрасывается после release
- **GIVEN** `Synthetic` элемент с `gate_epoch = W`, принятый до закрытия гейта
- **WHEN** гейт закрывается и затем открывается, увеличивая `write_epoch`
- **THEN** элемент отбрасывается по `gate_epoch != write_epoch` и не «оживает» в открытом гейте

### Requirement: AIG-3.4. Обработка Activate и сохранение не-Synthetic команд
`Activate` SHALL отменять начатый `Synthetic` `ActiveSubmission` ошибкой `input_guard_cancelled_inflight`, не трогать `UserAttach` submission и при дренаже `data_rx` сохранять не-Synthetic команды в локальный `Vec<PtyIoDataCommand>` с воспроизведением в исходном FIFO-порядке через `handle_data_command`/`deferred_data_command` без потерь и перестановок.

#### Scenario: UserAttach и ActorInternal сохраняются при Activate
- **GIVEN** в `data_rx` стоят команды `UserAttach`, `ActorInternal` и заблокированные `Synthetic` команды
- **WHEN** актор обрабатывает `Activate`
- **THEN** не-Synthetic команды не теряются и воспроизводятся в исходном FIFO-порядке, а заблокированные `Synthetic` удаляются

#### Scenario: Свежие Synthetic после release воспроизводятся в FIFO
- **GIVEN** `Activate`, обработанный уже после `release`, и свежие `Synthetic` команды с `gate_epoch == write_epoch`
- **WHEN** актор дренирует `data_rx`
- **THEN** свежие `Synthetic` складываются в тот же локальный `Vec` и воспроизводятся в исходном порядке без перестановок и дублей

#### Scenario: Отменённый Synthetic caller получает input_guard_cancelled_inflight
- **GIVEN** начатый `Synthetic` `ActiveSubmission` с ожидающим `reply`
- **WHEN** `Activate` отменяет его
- **THEN** `reply` получает ошибку с кодом `input_guard_cancelled_inflight`, а `UserAttach` submission продолжает выполняться штатно

### Requirement: AIG-3.5. barrier_confirmed на Unix и Windows
На Unix `acquire` SHALL возвращать `barrier_confirmed: true` сразу после коммита sidecar и установки `closed = true` под `gate.inner`, без ожидания ack. На Windows сервер SHALL ставить `PtyIoWriteCommand::InputGuardBarrier` в unbounded `write_tx` под `guard_store` и ждать ack `run_writer` не более 150 мс вне мьютексов, иначе вернуть активный закрытый guard с `barrier_confirmed: false`.

#### Scenario: acquire во время AwaitingEcho завершается быстрее секунды на Unix
- **GIVEN** Unix, начатая посылка в `AwaitingEcho` при тестовом `AGENT_PROMPT_ECHO_TIMEOUT` = 30 с и остановленный актор
- **WHEN** вызывается `acquire`
- **THEN** вызов завершается быстрее 1 с с `barrier_confirmed: true`, caller начатой посылки получает `input_guard_cancelled_inflight`, а post-close и post-release старых `Synthetic` байт нет

#### Scenario: Windows с замороженным run_writer возвращает barrier_confirmed: false
- **GIVEN** Windows и поток `run_writer`, застрявший внутри блокирующего `write_and_flush`
- **WHEN** вызывается `acquire`
- **THEN** ответ приходит примерно за 150 мс без зависания, guard активен и закрыт, а `barrier_confirmed` равен `false`

#### Scenario: run_writer проверяет предикат до записи и не держит мьютекс на I/O
- **GIVEN** Windows `run_writer` с командой `Write` или `SubmissionPart`
- **WHEN** выполняется проверка предиката и затем `write_and_flush`
- **THEN** проверка выполняется под коротким `gate.inner` до `write_and_flush`, мьютекс отпущен до любого I/O, а заблокированная команда не пишется

### Requirement: AIG-3.6. Открытие гейта в release без ожидания ack
Открытие гейта в `release` SHALL выполняться одним durable коммитом `guards.json` с итоговым `state` и tombstones, затем под `gate.inner` выставляются `closed = false`, `recovery_blocked = false` и `write_epoch += 1` только при смене `closed`, после чего под `guard_store` отправляется `Deactivate` с `wake_actor()`, и ответ возвращается сразу. При ошибке диска гейт остаётся закрытым и возвращается `input_guard_persistence_error`.

#### Scenario: release не ждёт ack актора
- **GIVEN** активный guard с одним `question_id` и остановленный актор
- **WHEN** вызывается `release`
- **THEN** ответ возвращается сразу после коммита, `closed == false`, `Deactivate` отправлен и `wake_actor()` вызван

#### Scenario: Ошибка коммита не открывает гейт
- **GIVEN** активный guard и недоступный для записи state-каталог
- **WHEN** вызывается `release`
- **THEN** возвращается `error.code == "input_guard_persistence_error"`, гейт остаётся закрытым и частичного открытия нет

#### Scenario: Отсутствие deadlock при заполненном data_tx
- **GIVEN** заполненный `data_tx` на 1024 элемента и активный guard
- **WHEN** вызываются `acquire` и `release`
- **THEN** оба вызова завершаются без deadlock, так как под `gate.inner` используются только неблокирующие операции

### Requirement: AIG-3.7. Дисциплина актора и три статуса guard
Актор SHALL только читать общий `Arc<SyntheticInputGate>` под `gate.inner` и MUST NOT брать `guard_store` или `user_writes`, писать `closed`/`write_epoch` и удерживать `gate.inner` во время чистки коллекций или ожиданий. Персистируемых статусов guard SHALL быть ровно три: `active`, `suspended_dead_owner`, `released`.

#### Scenario: Актор не берёт внешние мьютексы и не держит gate.inner на чистке
- **GIVEN** актор, обрабатывающий `Activate` с чисткой `pending_writes` и `deferred_data_command`
- **WHEN** выполняется обработка барьера
- **THEN** актор не захватывает `guard_store` и `user_writes`, не пишет `closed`/`write_epoch` и отпускает `gate.inner` до чистки коллекций и ожиданий

#### Scenario: Персистируемых статусов guard ровно три
- **GIVEN** запись guard в `guards.json` в любом состоянии
- **WHEN** читается поле `state`
- **THEN** оно равно `active`, `suspended_dead_owner` или `released`, без промежуточных фаз

### Requirement: AIG-4.1. Набор из пяти агентских методов, операторский clear и wire-формат
Агентский API `pane.input_guard.*` SHALL включать ровно 5 методов (`acquire`, `adopt`, `release`, `detach`, `status`). Отдельный операторский `pane.input_guard.clear` SHALL требовать непустой `audit_reason` и отклонять вызывающего из процесс-дерева целевой панели с `input_guard_forbidden`; снаружи дерева и при недоступном peer pid вызов SHALL разрешаться. Wire: JSON-строка `{id, method, params}` и ответ `result`/`error` с тем же `id`; сервер 0.9.5 SHALL отвечать `invalid_request`.

#### Scenario: Белый список из пяти агентских методов
- **GIVEN** новый сервер Herdr
- **WHEN** вызываются `pane.input_guard.acquire`, `adopt`, `release`, `detach` и `status`
- **THEN** все пять агентских методов обслуживаются, а операторский `pane.input_guard.clear` не входит в агентский белый список

#### Scenario: Операторский clear из процесс-дерева панели запрещён
- **GIVEN** активный guard и вызывающий, чей socket peer pid принадлежит процесс-дереву целевой панели
- **WHEN** вызывающий выполняет `pane.input_guard.clear` с непустой `audit_reason`
- **THEN** возвращается `error.code == "input_guard_forbidden"`, guard остаётся активным и гейт закрытым

#### Scenario: Операторский clear снаружи панели или без peer pid разрешён
- **GIVEN** активный guard и вызывающий вне процесс-дерева целевой панели либо платформа без peer pid
- **WHEN** оператор выполняет `pane.input_guard.clear` с непустой `audit_reason`
- **THEN** guard снимается с audit-записью, а при недоступном peer pid действует граница доверия «локальный сокет»

#### Scenario: Старый сервер отвечает invalid_request
- **GIVEN** сервер Herdr 0.9.5 без новых RPC
- **WHEN** вызывается `pane.input_guard.status`
- **THEN** ответ содержит `error.code == "invalid_request"` и гейт не активируется

### Requirement: AIG-4.2. Контракт status и inline liveness
`status` SHALL возвращать `supported: true`, `state_version`, `guard` (`null` или `GuardSummary` с полным `active_questions: string[]`, `scope_key`, общим `guard_id`, `epoch`, `state` ∈ `active|suspended_dead_owner`, `owner_pid`, `owner_start_time`) и плоские `outbox_queued_count`, `structured_consumer`. Inline liveness записанного владельца SHALL выполняться до возврата `status`.

#### Scenario: Мёртвый владелец уже отражён в status
- **GIVEN** активная запись guard с мёртвым процессом владельца
- **WHEN** вызывается `pane.input_guard.status`
- **THEN** ответ содержит `guard.state == "suspended_dead_owner"` без отдельного вызова reconcile

#### Scenario: guard равен null при отсутствии активной записи
- **GIVEN** панель без записи guard или с записью в `state == "released"`
- **WHEN** вызывается `status`
- **THEN** `guard` равен `null`, а `outbox_queued_count` и `structured_consumer` присутствуют в корне `result`

#### Scenario: active_questions возвращается полным массивом
- **GIVEN** запись guard с двумя активными вопросами
- **WHEN** вызывается `status`
- **THEN** `guard.active_questions` содержит оба `question_id`, а `guard.guard_id` общий для них

### Requirement: AIG-4.3. acquire: параметры, результат и tombstone
`acquire` SHALL принимать `{ pane_id, scope_key, question_id, guard_id, owner_pid, question_token? }` и возвращать `{ guard_id, epoch, state, already_released, adopted?, barrier_confirmed, question_token? }`. Tombstone по `question_id` SHALL проверяться первым шагом и давать `already_released: true`, `barrier_confirmed: false` без закрытия гейта и без изменения `write_epoch`.

#### Scenario: Поздний acquire уже разрешённого вопроса не закрывает панель
- **GIVEN** панель с tombstone по `question_id` и открытым гейтом
- **WHEN** приходит поздний `acquire` этого `question_id`
- **THEN** ответ содержит `already_released: true` и `barrier_confirmed: false`, гейт не закрывается и `write_epoch` не меняется

#### Scenario: Успешный acquire возвращает общий guard_id и barrier_confirmed
- **GIVEN** панель без активной записи guard
- **WHEN** вызывается `acquire` с `question_token`
- **THEN** ответ содержит `state == "active"`, `already_released: false`, `barrier_confirmed: true` на Unix и эхо переданного `question_token`

### Requirement: AIG-4.4. Ветки acquire: adopt, чужой владелец, конфликт области
При мёртвом прежнем владельце `acquire` SHALL выполнять implicit-adopt с сохранением существующих `active_questions` и добавлением `question_id`. При живом владельце с другим `owner_pid` SHALL возвращаться `input_guard_owner_alive`, при другом `scope_key` — `input_guard_conflict`, а при том же живом владельце и `scope_key` — идемпотентное добавление `question_id` с общим `guard_id` записи.

#### Scenario: Implicit-adopt при мёртвом прежнем владельце
- **GIVEN** запись guard в `suspended_dead_owner` с одним `active_questions` и новый живой процесс панели
- **WHEN** новый процесс вызывает `acquire` с другим `question_id`
- **THEN** владение передаётся новому процессу, прежние `active_questions` сохраняются, `question_id` добавляется, а ответ содержит `adopted: true`

#### Scenario: Живой чужой владелец даёт input_guard_owner_alive
- **GIVEN** активная запись guard с живым владельцем и другой живой процесс панели
- **WHEN** другой процесс вызывает `acquire`
- **THEN** возвращается `error.code == "input_guard_owner_alive"`, guard не меняется и автоматического повтора нет

#### Scenario: Чужой scope_key даёт input_guard_conflict
- **GIVEN** активная запись guard с живым владельцем и `scope_key = A`
- **WHEN** тот же процесс вызывает `acquire` с `scope_key = B`
- **THEN** возвращается `error.code == "input_guard_conflict"` без изменения guard

#### Scenario: Идемпотентный повтор того же владельца
- **GIVEN** активная запись guard того же живого владельца и `scope_key`
- **WHEN** повторяется `acquire` с тем же `question_id` и тем же токеном
- **THEN** `active_questions` не меняется, `epoch` и `write_epoch` не меняются и файл не переписывается

### Requirement: AIG-4.5. question_token и fencing устаревшего release
Сервер SHALL хранить `question_tokens` с инвариантом `keys ⊆ active_questions`, переживающим implicit-adopt и рестарт. Каждая новая попытка того же живого владельца с новым токеном SHALL перезаписывать токен одним коммитом, а уже отправленный `release` со старым токеном, применённый после нового `acquire`, SHALL получать `input_guard_stale` без изменения guard и tombstones.

#### Scenario: Устаревший release после нового acquire получает input_guard_stale
- **GIVEN** живой владелец, `acquire(Q, T2)` применён, а ранее отправленный `release(Q, T1)` приходит по другому соединению
- **WHEN** сервер применяет `release(Q, T1)` после `acquire(Q, T2)`
- **THEN** возвращается `error.code == "input_guard_stale"`, `closed` остаётся `true`, `Q` остаётся в `active_questions` и tombstone не создаётся

#### Scenario: Токены сохраняются при implicit-adopt и рестарте
- **GIVEN** запись guard с `question_tokens` для двух активных вопросов
- **WHEN** выполняется implicit-adopt и затем рестарт сервера
- **THEN** токены сохраняются, ключи остаются подмножеством `active_questions`, а новый `question_id` получает свой токен

### Requirement: AIG-4.6. Параметры release и запрет force
`release` SHALL принимать `{ pane_id, question_id?, guard_id?, owner_pid, reconcile_stale?, question_token? }`. Поле `force` в RPC-структуре SHALL отсутствовать, а структура MUST использовать `#[serde(deny_unknown_fields)]`, так что передача `force` отклоняется `invalid_request`. `question_id: null` SHALL допускаться только с `reconcile_stale: true` и при мёртвом записанном владельце; при живом записанном владельце такой вызов SHALL отклоняться `invalid_request` даже при совпадающем `owner_pid`.

#### Scenario: Передача force отклоняется invalid_request
- **GIVEN** активный закрытый guard
- **WHEN** клиент вызывает `pane.input_guard.release` с параметром `force: true`
- **THEN** возвращается `error.code == "invalid_request"` и гейт не открывается

#### Scenario: question_id null без reconcile_stale отклоняется
- **GIVEN** активный guard живого владельца с непустыми `active_questions`
- **WHEN** вызывается `release` с `question_id: null` и без `reconcile_stale`
- **THEN** возвращается `error.code == "invalid_request"` и guard не меняется

#### Scenario: question_id null при живом владельце отклоняется
- **GIVEN** активный guard живого владельца с двумя вопросами
- **WHEN** тот же владелец вызывает `release { question_id: null, reconcile_stale: true }`
- **THEN** возвращается `error.code == "invalid_request"`, оба вопроса остаются активными и гейт закрытым

#### Scenario: Операторская очистка только из CLI с audit
- **GIVEN** активный закрытый guard и оператор вне процесс-дерева целевой панели
- **WHEN** оператор выполняет `herdr pane input-guard clear <pane>`
- **THEN** операторский RPC `pane.input_guard.clear` проверяет вызывающего, снимает guard, пишет audit-запись и открывает гейт по общим правилам

### Requirement: AIG-4.7. Правила release
Несовпадение переданного `guard_id` с записанным SHALL давать `input_guard_stale`. Release-intent при отсутствии `question_id` в `active_questions` SHALL создавать durable tombstone и открывать гейт только при пустом `active_questions`. `reconcile_stale` SHALL быть разрешён при мёртвом записанном владельце, а обычный `release` SHALL требовать `owner_pid == record.owner_pid` и совпадения `question_token`.

#### Scenario: Release-intent создаёт tombstone и не снимает чужой живой guard
- **GIVEN** активная запись с непустыми `active_questions` и живым чужим владельцем
- **WHEN** другой процесс вызывает `release` с `question_id`, отсутствующим в `active_questions`
- **THEN** возвращается `error.code == "input_guard_owner_alive"` без создания tombstone и без изменений guard

#### Scenario: reconcile_stale снимает вопрос мёртвого владельца
- **GIVEN** запись guard с мёртвым владельцем и одним `question_id` в `active_questions`
- **WHEN** живой процесс панели вызывает `release { question_id, reconcile_stale: true }`
- **THEN** вопрос снимается, пишется tombstone, а при пустом `active_questions` гейт открывается с `state == "released"`

#### Scenario: Обычный release с чужим owner_pid даёт input_guard_owner_alive
- **GIVEN** активная запись с живым владельцем
- **WHEN** другой живой процесс вызывает обычный `release` без `reconcile_stale`
- **THEN** возвращается `error.code == "input_guard_owner_alive"` и guard не меняется

#### Scenario: Обычный release при мёртвом владельце без reconcile_stale даёт input_guard_stale
- **GIVEN** запись guard с мёртвым владельцем и чужим `owner_pid` вызывающего
- **WHEN** вызывается обычный `release` без `reconcile_stale`
- **THEN** возвращается `error.code == "input_guard_stale"` без изменения guard, tombstones и `closed`

### Requirement: AIG-4.8. adopt и detach
`adopt` SHALL сначала проверять tombstone по `question_id` и при его наличии возвращать `already_released: true`, не меняя гейт и не удаляя tombstone. При отсутствии tombstone `adopt` SHALL применять ветки implicit-adopt и совпадающего живого владельца и MUST NOT вытеснять живого чужого владельца. `detach` с `reason: "session_teardown"` SHALL только писать наблюдаемую метку, а `detach` с `reason: "process_exit"` при живом pid MUST NOT открывать закрытый гейт.

#### Scenario: Поздний adopt соблюдает tombstone-first
- **GIVEN** панель с tombstone по `question_id` и открытым гейтом
- **WHEN** приходит явный `adopt` этого `question_id`
- **THEN** ответ содержит `already_released: true`, tombstone сохраняется, гейт остаётся открытым и `write_epoch` не меняется

#### Scenario: adopt не вытесняет живого чужого владельца
- **GIVEN** активная запись guard с живым владельцем и другой живой процесс панели
- **WHEN** другой процесс вызывает `pane.input_guard.adopt`
- **THEN** возвращается `error.code == "input_guard_owner_alive"` и guard не меняется

#### Scenario: detach не открывает гейт при живом владельце
- **GIVEN** активный закрытый guard с живым владельцем
- **WHEN** вызывается `detach` с `session_teardown`, затем с `process_exit`
- **THEN** `closed` остаётся `true`, `active_questions` не меняются, а `closed_gate` равен `true`

### Requirement: AIG-4.9. Проверка вызывающего и формат guard_id
`owner_pid` вызывающего SHALL быть живым процессом, принадлежащим процессам панели, иначе `input_guard_owner_not_pane_process`. На Unix `socket_peer_pid` SHALL совпадать с `owner_pid` при прямом сокетном вызове, `owner_start_time` SHALL читаться только из ОС, а `guard_id` SHALL быть строкой 1..=128 символов `[A-Za-z0-9_-]`.

#### Scenario: Чужой процесс панели получает input_guard_owner_not_pane_process
- **GIVEN** живой процесс, не принадлежащий процессам панели
- **WHEN** он вызывает `acquire` или `release` с этим `owner_pid`
- **THEN** возвращается `error.code == "input_guard_owner_not_pane_process"` и guard не меняется

#### Scenario: guard_id принимает не-UUID строку
- **GIVEN** клиент с детерминированным `guard_id` из `[A-Za-z0-9_-]` длиной до 128 символов
- **WHEN** вызывается `acquire`
- **THEN** `guard_id` принимается и возвращается в ответе без требования UUID

### Requirement: AIG-4.10. Совместимость протокола и условие GuardHandle
`PROTOCOL_VERSION` SHALL оставаться `22`, `AgentManifest` и TOML-конфиг MUST NOT меняться. Новые поля params SHALL иметь `#[serde(default)]`, новые поля ответов — `skip_serializing_if`, а условие защищённого режима пакета SHALL быть `state === "active" && !already_released && barrier_confirmed === true`.

#### Scenario: Старый клиент десериализует новые ответы
- **GIVEN** клиент 0.9.5 со старыми структурами ответа
- **WHEN** он получает ответы `status`, `acquire` и `release` нового сервера
- **THEN** десериализация успешна, а старые wire fixtures не меняются

#### Scenario: PROTOCOL_VERSION остаётся 22
- **GIVEN** новый сервер Herdr
- **WHEN** проверяется `PROTOCOL_VERSION` и файлы `AgentManifest`/TOML
- **THEN** версия равна 22, а манифесты не изменены

### Requirement: AIG-5.1. Множество active_questions и общий guard_id
Одна запись guard на панель и `scope_key` SHALL иметь один общий `guard_id` для всех `active_questions`. `release` одного из нескольких `question_id` SHALL оставлять гейт закрытым с `guard_still_active: true` и без изменения `write_epoch` и `closed`.

#### Scenario: Два question_id с общим guard_id
- **GIVEN** панель, где `acquire` вызван для двух разных `question_id` одного `scope_key`
- **WHEN** вызывается `status`
- **THEN** оба вопроса входят в `active_questions` одной записи с одним общим `guard_id`

#### Scenario: Release первого вопроса не открывает гейт
- **GIVEN** запись guard с двумя активными вопросами
- **WHEN** вызывается `release` первого `question_id`
- **THEN** ответ содержит `guard_still_active: true`, `closed` остаётся `true` и `write_epoch` не меняется

### Requirement: AIG-5.2. Конфликт области при живом владельце
При живом владельце чужой `scope_key` SHALL давать `input_guard_conflict` без изменения guard, `active_questions`, tombstones, `closed` и `write_epoch`; запись чужой области SHALL оставаться активной и закрытой.

#### Scenario: Конфликт области при живом владельце
- **GIVEN** активная запись guard с живым владельцем и `scope_key = A`
- **WHEN** приходит `acquire` или `adopt` с `scope_key = B`
- **THEN** возвращается `error.code == "input_guard_conflict"`, а запись области `A` остаётся активной с закрытым гейтом

### Requirement: AIG-6.1. Формат и атомарность guards.json
`guards.json` SHALL быть небольшим атомарным JSON (tmp + fsync + rename) с записью guard на панель, `question_tokens`, tombstones (до 2000, с `question_token?`), `active_consumer`, `known_session_files` и последним сохранённым `state_version`. Изменения `closed`/`write_epoch` SHALL применяться в памяти только после успешного коммита.

#### Scenario: Коммит sidecar выполняется до closed=true
- **GIVEN** панель без активной записи guard
- **WHEN** вызывается `acquire`
- **THEN** durable коммит `guards.json` завершается до установки `closed = true`, а порядок операций наблюдаем в файле состояния

#### Scenario: Сбой коммита не меняет состояние в памяти
- **GIVEN** активный guard и недоступный для записи state-каталог
- **WHEN** вызывается изменяющий guard RPC
- **THEN** возвращается `input_guard_persistence_error`, в памяти не применяется ни запрошенный переход, ни self-heal

### Requirement: AIG-6.2. Liveness владельца без TTL
TTL вопроса SHALL отсутствовать. Liveness `(owner_pid, process_start_time из ОС)` SHALL проверяться inline на каждом guard RPC, в `agent.start`/`agent_resume` до `input_guard_owner_alive`, в `agent.prompt`, raw `send_*`, `prompt_status`/`prompt_next` и фоновым sweep с фиксированным интервалом 2 с. При смерти владельца запись SHALL переходить в `suspended_dead_owner` с `closed = true` и `recovery_blocked = false`.

#### Scenario: kill -9 владельца при живом shell переводит запись не позднее 2 с
- **GIVEN** активный guard с живым владельцем и живым foreground shell
- **WHEN** процесс владельца убивается `kill -9`
- **THEN** фоновый sweep переводит запись в `suspended_dead_owner` не позднее чем через 2 с, `closed` остаётся `true`, а outbox удерживается

#### Scenario: agent.start работает сразу без предварительного status
- **GIVEN** запись guard в `suspended_dead_owner`
- **WHEN** вызывается `agent.start` или `agent_resume`
- **THEN** вызов разрешён немедленно, `input_guard_owner_alive` не возвращается, а `RecoveryControl` не блокируется

#### Scenario: PID reuse не считается живым владельцем
- **GIVEN** запись guard с `owner_pid` и `owner_start_time` умершего процесса, чей pid переиспользован другим процессом
- **WHEN** выполняется inline liveness
- **THEN** несовпадение `process_start_time` переводит запись в `suspended_dead_owner`

### Requirement: AIG-6.3. Live handoff сервера
При live handoff новый сервер SHALL до приёма RPC re-arm закрытые гейты с живыми владельцами, восстановить `active_questions` и `question_tokens`, перевести записи `inflight` и `in_memory` в `queued` и проверить регистрации consumer по liveness и `terminal_id`. Записи `released` SHALL создаваться сразу с `closed = false`.

#### Scenario: Live handoff сохраняет закрытый гейт
- **GIVEN** живой PTY, живой процесс владельца и смена сервера через `server.live_handoff`
- **WHEN** новый сервер загружает состояние до приёма RPC
- **THEN** гейт панели поднят закрытым с полным `active_questions` и `question_tokens`, а re-arm `Activate` отправлен в новые акторы

#### Scenario: inflight и in_memory возвращаются в queued
- **GIVEN** outbox с записями `inflight` и `in_memory` прежнего consumer
- **WHEN** новый сервер загружает outbox
- **THEN** обе записи переводятся в `queued`, их `session_file` добавляется в `previous_session_files`, а дедуп при доставке исключает дубли

### Requirement: AIG-6.4. Холодный рестарт и restore
При холодном рестарте или `restore` с переиспользованием `pane_id`, новым `terminal_id` и мёртвым владельцем запись SHALL переходить в `suspended_dead_owner`, при этом `agent start` и `UserAttach` MUST NOT блокироваться. Запись `released` на диске SHALL создавать гейт сразу открытым с новым `write_epoch`.

#### Scenario: Холодный рестарт переводит запись в suspended_dead_owner
- **GIVEN** сохранённая запись guard с мёртвым владельцем и пересозданная панель с новым `terminal_id`
- **WHEN** сервер восстанавливает состояние
- **THEN** запись переходит в `suspended_dead_owner`, `Synthetic` остаётся заблокированным, а `agent start` и `UserAttach` работают

#### Scenario: Рестарт между коммитом release и открытием гейта
- **GIVEN** коммит `state: "released"` на диске и рестарт до выставления `closed = false`
- **WHEN** сервер загружает состояние
- **THEN** гейт создаётся сразу открытым с новым `write_epoch`, а старые команды прежнего актора исчезли вместе с ним

### Requirement: AIG-7.1. Per-item файлы outbox и state_version
Durable outbox SHALL хранить по одному атомарному per-item файлу `outbox/<pane_id>/...json` на запись и компактный `guards.json` с метаданными. Живой `state_version` SHALL быть per-pane счётчиком в `OutboxState` под outbox `Mutex`, инициализироваться `max(saved, unix_now_ms)` и расти без перезаписи `guards.json` на `prompt_next`/`prompt_ack`/`prompt_nack`/`prompt_wait`.

#### Scenario: prompt_next не перезаписывает guards.json
- **GIVEN** outbox с записями и наблюдаемым `mtime` `guards.json`
- **WHEN** выполняются `prompt_next`, `prompt_nack` и `prompt_ack { persisted: false }`
- **THEN** перезаписываются только per-item файлы затронутых записей, а `guards.json` не меняется

#### Scenario: state_version монотонен после рестарта
- **GIVEN** сохранённый `state_version` и рестарт сервера
- **WHEN** новый процесс инициализирует `OutboxState`
- **THEN** `state_version` равен `max(saved, unix_now_ms)` и любой последующий `prompt_wait` клиента просыпается корректно

### Requirement: AIG-7.2. Идемпотентность delivery_id и лимиты outbox
Ключ `(pane_id, delivery_id)` SHALL быть идемпотентным с серверным `body_hash` (SHA-256 от `text`). Несовпадение `body_hash` SHALL давать `delivery_conflict`, `queue_seq` SHALL быть монотонным, а превышение 1000 незавершённых записей или 32 МиБ текста на панель SHALL давать `prompt_outbox_full` без приёма записи.

#### Scenario: Повторный enqueue того же delivery_id не создаёт дубля
- **GIVEN** принятая запись outbox с `delivery_id` и `body_hash`
- **WHEN** тот же `delivery_id` и тот же текст enqueue'ятся повторно
- **THEN** возвращается та же запись с её текущим статусом и тем же `queue_seq`, без новой записи и без повторной записи файла

#### Scenario: Другой текст даёт delivery_conflict
- **GIVEN** принятая запись outbox с `delivery_id`
- **WHEN** тот же `delivery_id` enqueue'ится с другим текстом
- **THEN** возвращается `error.code == "delivery_conflict"` и существующая запись не меняется

#### Scenario: Переполнение даёт prompt_outbox_full
- **GIVEN** панель с 1000 незавершённых записей или 32 МиБ текста в outbox
- **WHEN** выполняется новый enqueue
- **THEN** возвращается `error.code == "prompt_outbox_full"`, запись не принимается и место на диске не расходуется

### Requirement: AIG-7.3. Статусы outbox и lease
Запись outbox SHALL иметь статусы `queued`, `inflight`, `in_memory` и `persisted`. `inflight` SHALL нести lease 20 с (`reservation_expires_at`) и `lease_generation`, увеличиваемый при каждом захвате, а `in_memory` SHALL сохранять тело `text`, не ставить `persisted` и не блокировать FIFO.

#### Scenario: FIFO без HOL-блока от in_memory
- **GIVEN** две записи `queued`, первая выдана и подтверждена `prompt_ack { persisted: false }`
- **WHEN** вызывается следующий `prompt_next`
- **THEN** вторая запись выдаётся немедленно, а первая остаётся в `in_memory` с полным телом `text` и без `persisted`

#### Scenario: Просроченный lease возвращается в queued
- **GIVEN** запись `inflight` с `reservation_expires_at <= now`
- **WHEN** вызывается `prompt_next` или `prompt_wait`
- **THEN** запись один раз переводится в `queued` с очисткой `reservation_expires_at` и `consumer_id` выдачи и сохранением `queue_seq`

### Requirement: AIG-7.4. Единое правило сброса in_memory
`in_memory` SHALL возвращаться в `queued` только при старте сервера Herdr (вместе с `inflight`) или в `prompt_consumer_register` при смене `active_consumer.consumer_id` или `session_id`. При повторной регистрации с теми же `consumer_id` и `session_id` и при `session_tree` `in_memory` MUST NOT сбрасываться, а прежний `session_file` при сбросе SHALL сохраняться в `previous_session_files`.

#### Scenario: Сброс in_memory по смене consumer_id
- **GIVEN** запись в `in_memory` и активный consumer с `consumer_id = C1`
- **WHEN** приходит `prompt_consumer_register` с `consumer_id = C2`
- **THEN** запись переводится в `queued`, её прежний `session_file` добавляется в `previous_session_files`, а `state_version` увеличивается один раз

#### Scenario: Сброс in_memory по смене session_id
- **GIVEN** запись в `in_memory` и активный consumer с `consumer_id = C1`, `session_id = S1`
- **WHEN** приходит `prompt_consumer_register` с тем же `consumer_id` и `session_id = S2`
- **THEN** запись переводится в `queued`, а дубли исключаются обязательным дедупом по JSONL и активной ветви перед отправкой

#### Scenario: Повторная регистрация и session_tree не сбрасывают in_memory
- **GIVEN** запись в `in_memory` и активный consumer
- **WHEN** приходит повторная регистрация с теми же `consumer_id` и `session_id`, а также `session_tree`
- **THEN** запись остаётся в `in_memory`, а `counts.in_memory` в `prompt_status` не меняется

#### Scenario: Старт сервера сбрасывает inflight и in_memory
- **GIVEN** outbox с записями `inflight` и `in_memory`
- **WHEN** сервер Herdr перезапускается
- **THEN** обе записи переводятся в `queued` с сохранением `queue_seq`, `consecutive_unobserved` и `eligible_after_ms`

### Requirement: AIG-7.5. Выбор в prompt_next
`prompt_next` SHALL атомарно под outbox lock выполнять `expire_due_leases_locked(now_ms)`, затем проверки `consumer_stale`, `input_guard_active`, `inflight_busy` и выдавать кандидата с минимальным `queue_seq` среди `queued` с `eligible_after_ms <= now`, иначе `empty`. Выдача SHALL писать только per-item файл записи и делать один `state_version += 1` с `notify_all`.

#### Scenario: prompt_next при закрытом guard возвращает input_guard_active
- **GIVEN** панель с активным закрытым guard и записи в outbox
- **WHEN** вызывается `prompt_next`
- **THEN** ответ содержит `item: null` и `reason == "input_guard_active"`, уборка lease при этом уже выполнена

#### Scenario: Живая inflight блокирует выдачу
- **GIVEN** живая запись `inflight` с `reservation_expires_at > now` и следующая `queued`
- **WHEN** вызывается `prompt_next`
- **THEN** ответ содержит `item: null` и `reason == "inflight_busy"`, а следующая запись не обгоняет живую `inflight`

#### Scenario: Кандидат выбирается по минимальному queue_seq
- **GIVEN** несколько `queued` записей, включая возвращённую из просроченного lease
- **WHEN** вызывается `prompt_next`
- **THEN** выдаётся запись с минимальным `queue_seq` среди `queued` с `eligible_after_ms <= now`, а `in_memory` и `persisted` не участвуют в выборе

### Requirement: AIG-7.6. prompt_nack и серверный backoff
`prompt_nack` с `release_reservation: true` SHALL сначала выполнять `expire_due_leases_locked` и применяться только к живой `inflight` того же `consumer_id`, иначе `ignored: true`. При `reason == "send_unobserved"` `consecutive_unobserved` SHALL расти и при `>= 3` ставить `eligible_after_ms = now + 60000`; при прочих reason счётчик MUST NOT расти.

#### Scenario: Три send_unobserved подряд включают backoff 60 с
- **GIVEN** запись, трижды подряд получившая `prompt_nack { reason: "send_unobserved" }`
- **WHEN** вызывается `prompt_next`
- **THEN** запись остаётся `queued` с `eligible_after_ms > now`, не выдаётся, а остальные `queued` записи с `eligible_after_ms == 0` выдаются без задержки

#### Scenario: nack busy не увеличивает consecutive_unobserved
- **GIVEN** запись `inflight` и `prompt_nack { reason: "busy" }`
- **WHEN** сервер обрабатывает nack
- **THEN** запись возвращается в `queued`, `consecutive_unobserved` не растёт и `eligible_after_ms` равен 0

#### Scenario: Запоздалый nack получает ignored
- **GIVEN** запись, чей lease уже истёк и был убран в `queued`
- **WHEN** приходит `prompt_nack` прежнего владельца lease
- **THEN** ответ содержит `ignored: true` без изменения записи и без роста `state_version` от самого nack

### Requirement: AIG-7.7. prompt_ack и необратимость persisted
`prompt_ack { persisted: false }` SHALL требовать текущего `active_consumer` и совпадающего `lease_generation` (иначе `consumer_stale`) и переводить запись в `in_memory`. `prompt_ack { persisted: true }` SHALL приниматься только при прочитанной клиентом строке JSONL на диске с проверенным `body_hash`, непустым `entry_id` и `session_file` из известных путей. `persisted` SHALL быть необратимым.

#### Scenario: persisted:false переводит запись в in_memory
- **GIVEN** живая `inflight` запись и активный consumer
- **WHEN** приходит `prompt_ack { persisted: false }` с совпадающими `consumer_id` и `lease_generation`
- **THEN** запись переходит в `in_memory` с сохранением тела `text`, `consecutive_unobserved` и `eligible_after_ms` сбрасываются в 0, а `state_version` растёт

#### Scenario: Устаревший lease_generation даёт consumer_stale
- **GIVEN** запись `inflight` с текущим `lease_generation`, отличным от переданного
- **WHEN** приходит `prompt_ack { persisted: false }` со старым `lease_generation` или чужим `consumer_id`
- **THEN** возвращается `error.code == "consumer_stale"` и запись не переводится в `in_memory`

#### Scenario: persisted:true требует строку на диске
- **GIVEN** клиент, прочитавший строку JSONL с `entry.id` и `delivery_id` в известном `session_file`
- **WHEN** приходит `prompt_ack { persisted: true }` с `session_id` из заголовка файла
- **THEN** запись переходит в `persisted`, её per-item файл удаляется, а `session_file` вне известных путей или пустой `entry_id` дают `invalid_request`

#### Scenario: persisted необратим
- **GIVEN** запись в `persisted` tombstone-карте
- **WHEN** приходит `prompt_ack { persisted: false }` или повторный `persisted: true`
- **THEN** возвращается `status: "persisted"` с `already_acknowledged: true`, а запись не воскрешается и не выдаётся в `prompt_next`

### Requirement: AIG-7.8. agent.prompt с queue:true
`agent.prompt` с `queue: true` и обязательным `target` SHALL enqueue'иться до проверок `Blocked`, guard и readiness и возвращать `{ delivery_id, queue_status, queue_seq, state_version }` через опциональные поля `AgentPromptResult` с `skip_serializing_if`. В PTY при этом SHALL быть 0 байт, а автоматической конвертации outbox в raw PTY MUST NOT быть.

#### Scenario: queue:true при активном guard и blocked пишет 0 байт в PTY
- **GIVEN** панель с активным закрытым guard и состоянием `blocked`
- **WHEN** вызывается `agent.prompt` с `queue: true`, `delivery_id` и `target`
- **THEN** запись принимается в outbox со статусом `queued`, возвращаются `queue_seq` и `state_version`, а в PTY записано 0 байт

#### Scenario: raw-режим не меняет сериализацию ответа
- **GIVEN** вызов `agent.prompt` без `queue: true`
- **WHEN** сервер формирует `AgentPromptResult`
- **THEN** новые опциональные поля отсутствуют в JSON, а raw-путь по-прежнему проверяет гейт до `Blocked`

### Requirement: AIG-7.9. Версионный prompt_wait без горячего цикла
`agent.prompt_wait` SHALL быть строго версионным edge-triggered long-poll на собственной `Condvar` outbox store в потоке-waiter вне главного app-цикла. Предикат SHALL ждать только `state_version > after_version` или дедлайн по строго будущим `reservation_expires_at` и `eligible_after_ms`, а `{ changed: true }` SHALL даваться только при итоговом росте `state_version`. `events.subscribe`/`EventHub` и `src/api/wait.rs` MUST NOT меняться.

#### Scenario: Уборка истёкшего lease даёт один changed: true
- **GIVEN** панель под закрытым guard и одна `inflight` запись с истёкшим `reservation_expires_at`
- **WHEN** вызывается `prompt_wait { after_version: V, timeout_ms: 300 }`
- **THEN** запись один раз переводится в `queued`, `state_version` становится `V + 1` и возвращается `{ changed: true, state_version: V + 1 }`

#### Scenario: Пять подряд prompt_wait спят полные timeout_ms
- **GIVEN** состояние после уборки lease с `state_version = V + 1` и отсутствие будущих дедлайнов
- **WHEN** пять раз подряд вызывается `prompt_wait { after_version: V + 1, timeout_ms: 300 }`
- **THEN** каждый вызов длится около 300 мс и возвращает `{ changed: false, state_version: V + 1 }` без роста `state_version` и без повторной перезаписи per-item файла

#### Scenario: Конец backoff будит один раз с changed: false
- **GIVEN** `queued` запись с будущим `eligible_after_ms` и открытый гейт
- **WHEN** наступает `eligible_after_ms` и вызывается `prompt_wait`
- **THEN** возвращается `{ changed: false }` без изменения `state_version`, следующий `prompt_next` выдаёт запись, а повторный `prompt_wait` спит полные `timeout_ms`

#### Scenario: prompt_wait не берёт guard_store и gate.inner
- **GIVEN** спящий `prompt_wait` на `Condvar` outbox store
- **WHEN** параллельно вызываются `pane.input_guard.status` и другие RPC панели
- **THEN** они отвечают за миллисекунды, так как `prompt_wait` не захватывает `guard_store` и `gate.inner` и освобождает outbox mutex на время сна

### Requirement: AIG-7.10. Tombstone-карта persisted
Терминальные `persisted` записи SHALL храниться компактной картой последних 5000 `delivery_id` на панель в `guards.json` с вытеснением самых старых. Переход в `persisted` SHALL сначала коммитить tombstone, затем удалять per-item файл, а оставшийся per-item файл SHALL игнорироваться как менее приоритетный.

#### Scenario: Повторный enqueue persisted возвращает persisted без дубля
- **GIVEN** `delivery_id` в tombstone-карте `persisted`
- **WHEN** тот же `delivery_id` и тот же текст enqueue'ятся повторно, в том числе после перезапуска Herdr
- **THEN** возвращается `queue_status: "persisted"` без создания новой записи и без записи файла

#### Scenario: Падение между коммитом tombstone и удалением файла
- **GIVEN** коммит `persisted` tombstone выполнен, а per-item файл удалить не успели
- **WHEN** сервер загружает outbox
- **THEN** tombstone имеет приоритет над оставшимся per-item файлом, запись не выдаётся повторно и файл игнорируется или удаляется

### Requirement: AIG-8.1. Маркер вставки Pi в echo-зонде
`PASTE_PLACEHOLDER_MARKERS` SHALL распознавать нормализованный нижнерегистровый `[paste#`, покрывая оба формата Pi (`[paste #1 +N lines]` и `[paste #1 N chars]`). Нормализация echo-зонда MUST NOT менять регистр.

#### Scenario: Оба формата Pi распознаются
- **GIVEN** echo-зонд с текстом `[paste #1 +123 lines]` и `[paste #2 1234 chars]`
- **WHEN** выполняется нормализация и проверка маркеров
- **THEN** оба фрагмента распознаются как маркеры вставки

#### Scenario: Регистр при нормализации сохраняется
- **GIVEN** нормализация `input_echo.rs`, удаляющая только пробельные и box-drawing символы
- **WHEN** нормализуется строка с маркером Pi в нижнем регистре
- **THEN** регистр не меняется и маркер `[paste#` распознаётся

### Requirement: AIG-8.2. pane.send_keys одним буфером
`pane.send_keys` SHALL собирать все клавиши в один буфер и одну команду записи с `origin: Synthetic`, чтобы один RPC-вызов давал не более одной постановки в очередь и при закрытом гейте отклонялся целиком.

#### Scenario: send_keys одним буфером при открытом гейте
- **GIVEN** открытый гейт и вызов `pane.send_keys` с несколькими клавишами
- **WHEN** вызов выполняется
- **THEN** в очередь ставится ровно одна команда с одним непрерывным буфером, а ввод доходит до PTY без разрывов

#### Scenario: Закрытый гейт отклоняет весь вызов
- **GIVEN** закрытый гейт и вызов `pane.send_keys` с несколькими клавишами
- **WHEN** вызов выполняется
- **THEN** весь вызов отклоняется с `input_guard_active`, 0 принятых элементов и 0 новых байт в PTY

### Requirement: AIG-8.3. Copilot focus-префикс в той же команде
Copilot focus-байты raw `agent.prompt` SHALL становиться префиксом буфера текста той же команды `SubmitUserInput` (одна постановка на вызов), чтобы гейт не мог закрыться между focus и текстом.

#### Scenario: Focus и текст одной командой
- **GIVEN** raw `agent.prompt` для Copilot с focus-байтами `encode_focus(Gained)`
- **WHEN** вызов ставится в очередь
- **THEN** выполняется один `try_send` под одной секцией `gate.inner` с общим `origin` и `gate_epoch`, а focus-байты являются префиксом текста

#### Scenario: Закрытие гейта между focus и текстом невозможно
- **GIVEN** вызов raw `agent.prompt` для Copilot
- **WHEN** гейт закрывается
- **THEN** либо весь вызов принят целиком и при закрытии caller получает `input_guard_cancelled_inflight`, либо весь вызов отклонён с `input_guard_active`

### Requirement: AIG-8.4. pane.send_text с submit
`pane.send_text` с опциональным `submit: true` SHALL использовать единую submission с тем же кодированием текста, что `agent.prompt` (bracketed paste для многострочного), `PendingWrite.origin = Synthetic` и перепроверки гейта перед Enter, retry и flush. Без `submit` поведение SHALL остаться прежним.

#### Scenario: send_text submit:true одной submission
- **GIVEN** открытый гейт и вызов `pane.send_text` с `submit: true`
- **WHEN** вызов выполняется
- **THEN** ставится одна submission `SubmitUserInput`, а Enter и echo-retry проходят те же проверки гейта

#### Scenario: Многострочный текст не сабмитится преждевременно
- **GIVEN** многострочный текст с `\n` и `submit: true`
- **WHEN** текст кодируется и отправляется
- **THEN** используется bracketed paste и `\n` не вызывает преждевременный submit

### Requirement: AIG-8.5. Подавление синтетических байт фокуса
RPC `pane.focus`, `pane.focus_direction`, layout и state-driven focus-байты SHALL успешно менять фокус и подавлять только `Synthetic` байты `\x1b[I`/`\x1b[O` в защищённую панель, не затрагивая `UserAttach` и `ActorInternal`; подавление SHALL отражаться в диагностике.

#### Scenario: Фокус меняется, синтетические байты подавляются
- **GIVEN** панель с активным guard (`closed == true`)
- **WHEN** выполняется `pane.focus`, layout или `sync_focus_events_with_outer_event`
- **THEN** фокус панели меняется, байты `\x1b[I`/`\x1b[O` в защищённую панель не записываются, а подавление отражено в диагностике

#### Scenario: UserAttach и ActorInternal не подавляются
- **GIVEN** панель с активным guard (`closed == true`)
- **WHEN** фокус приходит от внешнего attach-клиента, а актор пишет ответы терминала
- **THEN** байты `UserAttach` и `ActorInternal` записываются без подавления
