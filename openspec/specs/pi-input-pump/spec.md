# pi-input-pump Specification

## Purpose

Определяет контракт официальной Pi integration Herdr версии 11 в части доставки записей durable prompt outbox в TUI-сессию: повышение версии, TUI-only pump с read-only probe, выделенный парсящий RPC-клиент, регистрацию consumer и единое правило сброса `in_memory`, планировщик проходов и очистку на `session_shutdown`, подписку на `herdr:ask_user_protection_ready`, триггеры и `prompt_wait`, дисциплину `safeIsIdle`, порядок дедупа D4, orphan-watchdog вместо `await` на `pi.sendMessage` и persisted-ack worker по JSONL на диске. Серверный контракт outbox и guard описывает capability `agent-input-guard`.

## Requirements

### Requirement: PIP-1. Версия Pi integration 11
Версия Pi integration SHALL быть повышена с 10 до 11 ровно в двух местах: маркер `// HERDR_INTEGRATION_VERSION=10` в области заголовка `src/integration/assets/pi/herdr-agent-state.ts` и константа `PI_INTEGRATION_VERSION: u32 = 10` в `src/integration/mod.rs`. Константы других агентов MUST NOT меняться, а тесты согласованности маркера и константы SHALL оставаться зелёными.

#### Scenario: Маркер и константа равны 11
- **GIVEN** репозиторий Herdr с ассетом Pi и модулем интеграций
- **WHEN** проверяются маркер версии в ассете и константа `PI_INTEGRATION_VERSION`
- **THEN** оба равны 11, а тесты версий и установки integration проходят

#### Scenario: Версии других агентов не меняются
- **GIVEN** константы версий Claude, Codex, OMP, Kimi и других агентов
- **WHEN** версия Pi integration повышается до 11
- **THEN** константы остальных агентов не меняются, а `integration.list` показывает Pi как v11

### Requirement: PIP-2. Pump только в TUI и поведение v10 при invalid_request
Pump, регистрация consumer, watchdog и `prompt_wait` SHALL создаваться только при `ctx.mode === "tui"`. При `invalid_request` на read-only probe `agent.prompt_status` integration SHALL не запускать pump и вести себя ровно как v10. Существующие `pane.report_agent` и `herdr:blocked:restore` MUST NOT меняться.

#### Scenario: Режимы rpc, print и json не создают pump
- **GIVEN** сессия Pi в режиме `rpc`, `print` или `json`
- **WHEN** integration загружается и обрабатывает `session_start`
- **THEN** pump, регистрация consumer, watchdog и `prompt_wait` не создаются, а исходящих RPC к outbox нет

#### Scenario: invalid_request на probe оставляет поведение v10
- **GIVEN** старый Herdr, отвечающий `invalid_request` на `agent.prompt_status`
- **WHEN** integration выполняет probe на `session_start`
- **THEN** `outboxSupported` равен `false`, число вызовов `prompt_next`, `prompt_consumer_register` и `prompt_wait` равно нулю, а `pane.report_agent` и восстановление `herdr:blocked:restore` работают как в v10

### Requirement: PIP-3. Выделенный парсящий RPC-клиент
Integration SHALL использовать выделенный RPC-клиент: отдельный сокет на запрос, накопление буфера до `\n`, сверка `id`, разбор `error`/`result`, таймаут через `socket.setTimeout` с `socket.destroy`. Существующий `sendRequestAttempt` MUST NOT переиспользоваться для pump и ack, а `socketEndpoint` SHALL строиться дословно как в integration (named pipe на `win32`).

#### Scenario: Ответ разбирается только по полной строке
- **GIVEN** сокет к Herdr, отвечающий несколькими кусками `data`
- **WHEN** клиент читает ответ на запрос
- **THEN** ответ разбирается только после получения первой полной строки до `\n`, `resp.id` сверяется с `reqId`, а `resp.error` и `resp.result` различаются

#### Scenario: Таймаут уничтожает сокет
- **GIVEN** запрос к Herdr, на который сервер не отвечает
- **WHEN** истекает `socket.setTimeout`
- **THEN** сокет уничтожается через `socket.destroy()`, а запрос завершается ошибкой без зависания

#### Scenario: sendRequestAttempt не используется для pump
- **GIVEN** integration с существующим `sendRequestAttempt` для fire-and-forget отчётов
- **WHEN** выполняются вызовы pump и ack
- **THEN** они идут через выделенный клиент, а `sendRequestAttempt` остаётся только для прежних отчётов статуса

### Requirement: PIP-4. Регистрация consumer и правило сброса in_memory
`prompt_consumer_register` SHALL вызываться на `session_start` с `pid`, новым `consumer_id` на каждый `session_start` этого экземпляра, `session_id`, `session_file` и `previousSessionFile`. `in_memory` этой панели переводятся обратно в `queued` только когда меняется `active_consumer.consumer_id` или меняется `session_id` при том же `consumer_id`; при повторной регистрации с тем же `consumer_id` и тем же `session_id` `in_memory` не сбрасываются.

#### Scenario: Новый consumer_id на каждый session_start
- **GIVEN** экземпляр integration в режиме `tui` с поддерживаемым outbox
- **WHEN** приходит `session_start`, включая `reload` в том же процессе
- **THEN** генерируется новый `consumer_id` и выполняется `prompt_consumer_register` с `pid`, `session_id`, `session_file` и `previousSessionFile`

#### Scenario: Сброс in_memory только при смене consumer_id или session_id
- **GIVEN** запись outbox в статусе `in_memory` и активный consumer
- **WHEN** приходит регистрация с новым `consumer_id` или с тем же `consumer_id` и новым `session_id`
- **THEN** запись переводится в `queued`, а дубли исключаются обязательным дедупом D4 перед `pi.sendMessage`

#### Scenario: Повторная регистрация с тем же consumer_id и session_id не сбрасывает in_memory
- **GIVEN** запись в `in_memory` и активный consumer
- **WHEN** приходит повторная регистрация для уточнения появившегося `session_file` или событие `session_tree`
- **THEN** `consumer_id` и `session_id` не меняются и `in_memory` не сбрасывается

### Requirement: PIP-5. Планировщик проходов, safeIsIdle и очистка на session_shutdown
`schedulePump` SHALL ставить проход без `await` сетевых RPC внутри обработчиков `pi.on`. После каждого `await` прохода SHALL проверяться `gen === sessionEpoch && !stopped && !pumpDisposed`, а `safeIsIdle()` SHALL возвращать `false` при любом исключении. На каждом `session_shutdown` любого `reason` SHALL очищаться `sentTracking`, `inMemoryUnpersisted`, `pendingPersistedAcks`, закрываться сокет `prompt_wait` и вызываться `clearInterval` watchdog.

#### Scenario: Обработчики pi.on не ждут сеть
- **GIVEN** обработчики `agent_settled`, `agent_end`, `turn_end`, `session_compact` и `session_tree`
- **WHEN** они вызываются Pi
- **THEN** они синхронно ставят флаги и вызывают `schedulePump()`, не возвращая промис сетевой работы

#### Scenario: Устаревший проход не отправляет sendMessage
- **GIVEN** проход pump, захвативший `gen`, и смена поколения во время `await`
- **WHEN** проход продолжает работу после `await`
- **THEN** проверка `gen === sessionEpoch && !stopped && !pumpDisposed` завершает проход без `pi.sendMessage` и без `prompt_ack`

#### Scenario: session_shutdown очищает состояние и таймеры
- **GIVEN** работающий pump с watchdog, `prompt_wait` и накопленными картами
- **WHEN** приходит `session_shutdown` с любой из пяти причин
- **THEN** `stopped` и `pumpDisposed` ставятся в `true`, карты очищаются, сокет `prompt_wait` закрывается и `clearInterval` вызывается

### Requirement: PIP-6. Подписка на protection_ready и grace ожидания
Подписка `pi.events.on("herdr:ask_user_protection_ready", ...)` SHALL ставиться ровно один раз на верхнем уровне фабрики extension, а не внутри `session_start`. Асинхронный grace ожидания SHALL быть не более 800 мс с `unref` и досрочным resolve по событию текущего `sessionEpoch`, внутри первой pump-задачи, не блокируя `session_start` и старт Pi.

#### Scenario: Одна подписка на фабрику
- **GIVEN** несколько `session_start` в одном экземпляре extension
- **WHEN** integration создаётся и обрабатывает события
- **THEN** подписка на `herdr:ask_user_protection_ready` создаётся ровно один раз на верхнем уровне фабрики и не накапливается между `session_start`

#### Scenario: Grace не блокирует session_start
- **GIVEN** пакет, ещё не завершивший reconcile, и integration на `session_start`
- **WHEN** запускается первая pump-задача
- **THEN** она ждёт не более 800 мс или до события текущего `sessionEpoch`, а обработчик `session_start` возвращается мгновенно

### Requirement: PIP-7. Триггеры pump и версионный prompt_wait
Триггерами pump SHALL быть `agent_settled`, `agent_end`, `turn_end`, `session_compact`, `session_tree`, watchdog не реже 2 с и версионный `prompt_wait` с обновлением `lastSeenVersion = res.state_version` до `schedulePump()`. На `session_tree` `consumer_id` и `session_id` MUST NOT меняться.

#### Scenario: session_compact и session_tree пробуждают pump
- **GIVEN** сессия с `isCompacting` или построением сводки ветви
- **WHEN** приходят `session_compact` и `session_tree` и `ctx.isIdle()` становится `true`
- **THEN** pump забирает ожидающий `item` без ожидания 30-секундного таймаута `prompt_wait`

#### Scenario: prompt_wait обновляет lastSeenVersion до schedulePump
- **GIVEN** активный цикл `prompt_wait` с `after_version: lastSeenVersion`
- **WHEN** приходит ответ с полем `state_version`
- **THEN** `lastSeenVersion` обновляется из ответа до вызова `schedulePump()` и следующей итерации цикла

#### Scenario: session_tree не меняет consumer_id и session_id
- **GIVEN** активная регистрация consumer и событие `session_tree`
- **WHEN** integration обрабатывает событие
- **THEN** перерегистрация с новым `consumer_id` не выполняется, а `in_memory` на сервере не сбрасывается

### Requirement: PIP-8. Дисциплина safeIsIdle вокруг prompt_next и sendMessage
Проход SHALL проверять `safeIsIdle()` до вызова `prompt_next` и повторно синхронно без `await` внутри `try/catch` перед `pi.sendMessage`, вместе с повторным `getBranch().find` и `!ctx.hasPendingMessages()`. При не-idle SHALL отправляться `prompt_nack { reason: "busy" }`; при смене поколения, `stopped`, `pumpDisposed` или исключении проход SHALL выходить без `sendMessage` и без `nack`.

#### Scenario: На agent_end при не-idle нет ни prompt_next, ни nack
- **GIVEN** `ctx.isIdle() === false` и десять подряд событий `agent_end` и `turn_end`
- **WHEN** integration обрабатывает события
- **THEN** ни одного вызова `prompt_next` и ни одного `prompt_nack` не выполняется

#### Scenario: Steer-гонка даёт nack busy без sendMessage
- **GIVEN** `prompt_next` вернул `item`, а во время чтения файлов `ctx.isIdle()` стал `false`
- **WHEN** выполняется финальный синхронный блок
- **THEN** `pi.sendMessage` не вызывается, отправляется `prompt_nack { reason: "busy" }`, а `consecutive_unobserved` на сервере не увеличивается

#### Scenario: Смена поколения выходит без sendMessage и без nack
- **GIVEN** проход, у которого `gen !== sessionEpoch`, либо `stopped`, либо `pumpDisposed`, либо исключение `assertActive`
- **WHEN** выполняется финальный синхронный блок
- **THEN** проход завершается без `pi.sendMessage` и без `prompt_nack`

### Requirement: PIP-9. Порядок дедупа D4
Дедуп D4 SHALL выполняться строго в порядке: (1) чтение JSONL на диске по `known_session_files`/`previous_session_files`/`getSessionFile()` с `prompt_ack { persisted: true }` без `sendMessage`; (2) `getBranch()` активной ветви с `prompt_ack { persisted: false }` без `sendMessage`; (3) `sentTracking` — ожидание orphan-watchdog; (4) только при отсутствии везде — синхронный финальный блок и `pi.sendMessage`.

#### Scenario: Строка на диске даёт только persisted ack
- **GIVEN** `delivery_id` найден в JSONL одного из известных файлов сессии
- **WHEN** выполняется проход pump
- **THEN** вызывается `prompt_ack { persisted: true }` с `session_id` из заголовка `type:"session"` этого файла и `entry_id`, а `pi.sendMessage` не вызывается

#### Scenario: Запись в getBranch даёт только in_memory ack
- **GIVEN** `delivery_id` не найден на диске, но найден в `ctx.sessionManager.getBranch()`
- **WHEN** выполняется проход pump
- **THEN** вызывается `prompt_ack { persisted: false }`, запись попадает в `inMemoryUnpersisted`, а `pi.sendMessage` не вызывается

#### Scenario: sentTracking предотвращает параллельный дубль
- **GIVEN** `delivery_id` уже отправлен в этой сессии и ещё не виден ни на диске, ни в `getBranch()`
- **WHEN** выполняется проход pump
- **THEN** проход завершается без `sendMessage` и без сетевых вызовов, а запись остаётся `inflight` под управлением orphan-watchdog

#### Scenario: После одного sendMessage проход завершается
- **GIVEN** `delivery_id` не найден нигде и отсутствует в `sentTracking`
- **WHEN** финальный синхронный блок подтверждает idle и отсутствие записи
- **THEN** `pi.sendMessage` вызывается ровно один раз, проход сразу завершается и `pumpAgain` не выставляется

### Requirement: PIP-10. pi.sendMessage возвращает void и orphan-watchdog
`pi.sendMessage` в `ExtensionAPI` возвращает `void` и глотает async-ошибку в `emitError`, поэтому спецификация MUST NOT требовать `await` или `.catch` на `sendMessage`, а SHALL требовать orphan-watchdog по `sentTracking` с grace не менее 5 с, синхронной проверкой `ctx.isIdle() === true`, повторным поиском в памяти и файлах и `prompt_nack { reason: "send_unobserved" }`.

#### Scenario: sendMessage вызывается без await и catch
- **GIVEN** исходник integration и вызов `pi.sendMessage`
- **WHEN** проверяется сигнатура и структура вызова
- **THEN** `pi.sendMessage` возвращает `undefined`, вызов не оборачивается в `await` и `.catch`, а запись в `sentTracking` выполняется до вызова

#### Scenario: Потерянная доставка возвращается через nack send_unobserved
- **GIVEN** `sendMessage` молча ничего не доставил и прошло не менее 5 с при `ctx.isIdle() === true`
- **WHEN** срабатывает orphan-watchdog
- **THEN** запись удаляется из `sentTracking` и отправляется `prompt_nack { reason: "send_unobserved", release_reservation: true }`, а сервер возвращает её в `queued`

#### Scenario: Синхронный throw sendMessage не роняет integration
- **GIVEN** `pi.sendMessage`, бросающий синхронно
- **WHEN** вызов выполняется внутри `try/catch`
- **THEN** исключение перехватывается, запись остаётся в `sentTracking` и через grace уходит в `prompt_nack`, а integration не падает

#### Scenario: Позднее появление записи после nack не создаёт дубля
- **GIVEN** запись появилась в `getBranch()` или на диске уже после `prompt_nack`
- **WHEN** выполняется следующий проход с `prompt_next`
- **THEN** D4 обнаруживает запись и вызывает только `prompt_ack`, а повторного `sendMessage` не происходит

### Requirement: PIP-11. Persisted-ack worker вне message_end
Persisted-ack worker SHALL выполняться вне `message_end` — по макрозадаче `setImmediate` после `message_end`, на lifecycle-событиях и на тике watchdog. Он SHALL читать строку с `entry.id` и `delivery_id` из session JSONL на диске через `fs.promises`, затем выполнять best-effort async `open(..., "r+")` + `sync()` + `close` и `agent.prompt_ack { persisted: true }`.

#### Scenario: message_end не делает I/O
- **GIVEN** обработчик `pi.on("message_end")`
- **WHEN** он вызывается напрямую
- **THEN** ни одного вызова `fs` или `fs.promises` не выполняется, а чтение JSONL происходит позже в задаче `setImmediate`

#### Scenario: persisted:true только после чтения строки с диска
- **GIVEN** запись в `inMemoryUnpersisted` и строка с её `entry.id` и `delivery_id` в session JSONL
- **WHEN** worker читает файл с диска
- **THEN** после чтения строки выполняется best-effort `sync()` и вызывается `agent.prompt_ack { persisted: true }` с `session_id` из заголовка файла, `session_file` и `entry_id`

#### Scenario: При getSessionFile() === undefined persisted ack не вызывается
- **GIVEN** свежая сессия, для которой Pi ещё не создал файл
- **WHEN** worker обрабатывает запись из `inMemoryUnpersisted`
- **THEN** `prompt_ack { persisted: true }` не вызывается, а FIFO не блокируется благодаря статусу `in_memory` на сервере
