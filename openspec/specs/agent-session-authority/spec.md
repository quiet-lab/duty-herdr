# agent-session-authority Specification

## Purpose

Определяет применение, удержание и публичные проекции session/state-отчётов интеграций полного lifecycle, а также сохранение и восстановление применённой сессии. Терминальный протокол нативного статуса, его приоритет и сбор доказательства процесса при активном нативном статусе определяет `agent-program-status`; установка, версии и ассеты OpenCode — `agent-integrations`.

## Requirements

### Requirement: Применение отчётов полного lifecycle независимо от порядка и нативного статуса (ASA-1)

Валидные отчёты полного lifecycle с допустимым `seq` (кроме OpenCode `select` без `seq`) SHALL применяться при живом процессе в любом порядке отчёта и OSC, включая OSC до обнаружения и активный нативный статус; устаревший `seq` — ASA-3.1. Session-отчёт задаёт `agent_session`; authority — с первым валидным state-отчётом. Нативный статус подавляет fallback, но MUST NOT отменять отчёты; пока активен, определяет `agent_status`, hook state сохраняется после `clear`. Доказательство процесса — APS-3.

#### Scenario: ASA-1.1 Pi startup при активном нативном статусе

- **GIVEN** панель с живым процессом Pi и активным нативным статусом программы
- **WHEN** агент отправляет `pane.report_agent_session` с `source=herdr:pi`, `agent=pi`, `session_start_source=startup`, путём сессии и `seq`, затем `pane.report_agent` с состоянием `working` и возрастающим `seq`
- **THEN** после обработки событий `pane.get` и `agent.get` содержат эту `agent_session`, authority полного lifecycle активна и удерживается; пока активен нативный статус, эффективный `agent_status` определяется им, а действие сохранённого hook state `working` после `state=clear` проверяет ASA-1.8

#### Scenario: ASA-1.2 OpenCode select без seq идемпотентен

- **GIVEN** панель с живым процессом OpenCode и активным нативным статусом программы
- **WHEN** приходит `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `session_start_source=select`, идентификатором сессии и без `seq`, затем повторяется с тем же идентификатором
- **THEN** `agent_session` с этим идентификатором виден, повтор не меняет `agent_session` и не заменяет сессию; authority полного lifecycle не создаётся до первого валидного state-отчёта (`screen_detection_skipped` отсутствует или равен `false`, см. ASA-1.9), а пока активен нативный статус, эффективный `agent_status` определяется им

#### Scenario: ASA-1.3 State-отчёт раньше session-отчёта

- **GIVEN** панель с живым процессом Pi и без применённой сессии
- **WHEN** сначала доставляется `pane.report_agent` от `herdr:pi`/`pi` с состоянием `working`, путём сессии и более поздним `seq`, затем `pane.report_agent_session` с `session_start_source=startup`, тем же путём сессии и более ранним `seq`
- **THEN** после обработки событий `agent_session` применена, authority полного lifecycle активна, а эффективный `agent_status` равен `working`

#### Scenario: ASA-1.4 Session-отчёт раньше state-отчёта

- **GIVEN** панель с живым процессом Pi и без применённой сессии
- **WHEN** сначала доставляется `pane.report_agent_session` от `herdr:pi`/`pi` с `session_start_source=startup`, путём сессии и более ранним `seq`, затем `pane.report_agent` с состоянием `working`, тем же путём сессии и более поздним `seq`
- **THEN** после обработки событий `agent_session` применена, authority полного lifecycle активна, а эффективный `agent_status` равен `working`

#### Scenario: ASA-1.5 Повторный запуск Pi: startup до обнаружения процесса

- **GIVEN** панель с ранее применённой сессией Pi и authority
- **WHEN** прежний процесс завершается, новый процесс Pi ещё не обнаружен, и до его обнаружения приходят `pane.report_agent_session` с `source=herdr:pi`, `agent=pi`, `session_start_source=startup`, новым путём сессии и `seq`, затем `pane.report_agent` с тем же путём сессии, состоянием `working` и большим `seq`; после этого новый процесс Pi появляется и распознаётся живым
- **THEN** удержанные отчёты применяются после распознавания процесса: новая `agent_session` заменяет прежнюю, authority полного lifecycle активна и удерживается, а эффективный `agent_status` равен `working`

#### Scenario: ASA-1.9 Первый state-отчёт после OpenCode select

- **GIVEN** панель с живым процессом OpenCode, активным нативным статусом программы `idle` и применённой сессией OpenCode из `select` без `seq`, authority полного lifecycle ещё нет
- **WHEN** приходит `pane.report_agent` с `source=herdr:opencode`, `agent=opencode`, тем же идентификатором сессии, состоянием `working` и `seq`
- **THEN** authority полного lifecycle активна и удерживается, `agent_session` сохраняется, эффективный `agent_status` остаётся `idle`, пока активен нативный статус, а действие сохранённого hook state `working` после `state=clear` проверяет ASA-1.8

#### Scenario: ASA-1.10 OpenCode startup после обнаружения процесса

- **GIVEN** панель с распознанным живым процессом OpenCode, ранее применённой сессией A (в том числе выбранной TUI через `select`) и authority полного lifecycle
- **WHEN** после обнаружения процесса приходят `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `session_start_source=startup`, новым идентификатором сессии B и `seq`, затем `pane.report_agent` с идентификатором сессии B, состоянием `working` и большим `seq`
- **THEN** новая `agent_session` B заменяет A, authority полного lifecycle активна и удерживается, а эффективный `agent_status` равен `working`

#### Scenario: ASA-1.12 Повтор OpenCode startup с тем же идентификатором идемпотентен

- **GIVEN** панель с распознанным живым процессом OpenCode, применённой сессией A и authority полного lifecycle
- **WHEN** приходит `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `session_start_source=startup`, тем же идентификатором A и валидным `seq`
- **THEN** `agent_session` остаётся A, сессия не заменяется, authority полного lifecycle остаётся активной и удерживается

### Requirement: Удержание отчёта до обнаружения соответствующего процесса (ASA-1A)

Валидный отчёт полного lifecycle с допустимым `seq` (кроме OpenCode `select` без `seq`), пришедший до обнаружения процесса, включая OSC до обнаружения, SHALL удерживаться до появления соответствующего живого процесса и применяться после него; устаревший `seq` — ASA-3.1. Session-отчёт даёт только `agent_session`; authority — с первым валидным state-отчётом. Без соответствующего живого процесса отчёт MUST NOT применяться и создавать `agent_session`/authority; API может отвечать `ok` (ASA-3.3).

#### Scenario: ASA-1.6 Startup с seq до обнаружения процесса

- **GIVEN** панель без обнаруженного процесса и контролируемый процесс Pi, который ещё не запущен
- **WHEN** до обнаружения процесса приходит `pane.report_agent_session` с `source=herdr:pi`, `agent=pi`, `session_start_source=startup`, путём сессии и `seq`, затем процесс Pi появляется и распознаётся живым
- **THEN** до появления процесса authority не создаётся, а отчёт удерживается; после распознавания процесса `agent_session` применяется и сохраняется, а authority полного lifecycle не создаётся до первого валидного state-отчёта

#### Scenario: ASA-1.7 OpenCode select без seq до обнаружения процесса

- **GIVEN** панель без обнаруженного процесса и контролируемый процесс OpenCode, который ещё не запущен
- **WHEN** до обнаружения процесса приходит `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `session_start_source=select` и идентификатором сессии без `seq`, затем процесс OpenCode появляется и распознаётся живым
- **THEN** до появления процесса authority не создаётся, а отчёт удерживается; после распознавания процесса `agent_session` применяется и сохраняется, а authority полного lifecycle не создаётся до первого валидного state-отчёта

#### Scenario: ASA-1.8 OSC активен до обнаружения процесса

- **GIVEN** панель без обнаруженного процесса и контролируемый процесс Pi, который ещё не запущен
- **WHEN** панель получает OSC 7501 с `state=blocked:app=pi` до обнаружения процесса, затем до появления процесса приходит `pane.report_agent_session` с `source=herdr:pi`, `agent=pi`, `session_start_source=startup`, путём сессии и `seq`; процесс Pi появляется и распознаётся, после чего приходит `pane.report_agent` с состоянием `working` и большим `seq`, затем helper пишет `state=clear`
- **THEN** до распознавания процесса authority не создаётся, а session-отчёт удерживается; после распознавания процесса `agent_session` применяется и удерживается, authority до первого state-отчёта не создаётся, а эффективный `agent_status` остаётся `blocked`, пока активен нативный статус; с приходом state-отчёта `working` authority применяется и удерживается, а после `state=clear` эффективный `agent_status` равен `working` (сохранённый hook state), и `agent_session` сохраняется

#### Scenario: ASA-1.11 OpenCode startup с seq до обнаружения нового процесса

- **GIVEN** панель с ранее применённой сессией OpenCode A и authority полного lifecycle, прежний процесс OpenCode завершился, а новый процесс ещё не обнаружен
- **WHEN** до обнаружения нового процесса приходят `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `session_start_source=startup`, новым идентификатором сессии B и `seq`, затем `pane.report_agent` с идентификатором сессии B, состоянием `working` и большим `seq`; после этого новый процесс OpenCode появляется и распознаётся живым
- **THEN** до распознавания процесса оба отчёта удерживаются; после распознавания процесса `agent_session` B заменяет A, authority полного lifecycle применяется первым валидным state-отчётом и удерживается, а эффективный `agent_status` равен `working`

### Requirement: Публичные проекции сессии, состояния и событий (ASA-2)

При активной authority полного lifecycle проекции `pane.get`, `agent.get` и `agent.list` SHALL показывать применённые `agent_session` и `agent_status`; `agent.explain --json` MUST NOT заявлять экранный fallback и при активной authority SHALL возвращать `screen_detection_skipped=true`, `screen_detection_skip_reason="full_lifecycle_hook_authority"` и `fallback_reason=null` независимо от перекрытия нативным статусом. Переходы SHALL наблюдаться событиями и `agent.wait`.

#### Scenario: ASA-2.1 Проекции, события и agent.wait

- **GIVEN** панель с применённой сессией полного lifecycle и активной authority без перекрывающего нативного статуса
- **WHEN** приходят `pane.report_agent` с состояниями `working`, `blocked` и `idle` и возрастающим `seq`
- **THEN** после каждого события `pane.get`, `agent.get` и `agent.list` показывают соответствующее состояние и `agent_session`, `agent.get`/`agent.list` имеют `screen_detection_skipped=true`, `agent.explain --json` имеет `screen_detection_skipped=true`, `screen_detection_skip_reason="full_lifecycle_hook_authority"` и `fallback_reason=null`, событие `pane.agent_status_changed` публикует переход, а `agent.wait --until blocked` и `agent.wait --until idle` завершаются по отчётному состоянию

#### Scenario: ASA-2.2 Explain при активном нативном статусе

- **GIVEN** панель с применённой `agent_session` полного lifecycle и активным нативным статусом программы `idle`
- **WHEN** запрашивается `agent.explain --json`
- **THEN** `agent_session` остаётся видимым, `screen_detection_skipped=true`, `screen_detection_skip_reason="full_lifecycle_hook_authority"`, `fallback_reason=null`, эффективный `agent_status` определяется нативным статусом, а экранный fallback не заявляется

### Requirement: Устаревшие и чужие отчёты не заменяют состояние, а `ok` не гарантирует применение (ASA-3)

Устаревший `seq`, заменённая сессия, чужой владелец, отчёт без живого процесса или после окончательного выхода MUST NOT создавать, восстанавливать или заменять `agent_session`, `agent_status` и `state_change_seq`. Ответ `ok` SHALL означать только приём запроса и MUST NOT гарантировать, что отчёт применён, а не удержан или отклонён машиной состояний; ошибки валидации `resume_argv` синхронны.

#### Scenario: ASA-3.1 Устаревший seq и старая сессия

- **GIVEN** панель с применённой сессией B, текущим состоянием и `seq` для источника полного lifecycle
- **WHEN** приходит отчёт с меньшим или равным `seq` или отчёт, ссылающийся на ранее заменённую сессию A, и получает `ok`, после чего приходит следующий валидный отчёт с большим `seq`
- **THEN** `agent_session` остаётся B, событие и проекции отражают только следующий валидный отчёт, а устаревший отчёт не меняет состояние и `state_change_seq`

#### Scenario: ASA-3.2 Чужой владелец без подтверждённого перехода

- **GIVEN** панель с живым процессом Pi, применённой сессией и authority Pi
- **WHEN** `pane.report_agent_session` или `pane.report_agent` от другого `source`/`agent` без подтверждённого живым процессом перехода владения получает `ok`
- **THEN** `agent_session`, метка агента и authority остаются прежними, а следующий валидный отчёт текущего владельца применяется

#### Scenario: ASA-3.3 Ответ ok не гарантирует применение

- **GIVEN** подписка на события панели оформлена до отправки отчёта
- **WHEN** `pane.report_agent` или `pane.report_agent_session` возвращает `ok`
- **THEN** применение не требуется в момент ответа; изменение состояния наблюдаемо по событию `pane.agent_status_changed` и последующему API-чтению, которое выполняется после этого события

#### Scenario: ASA-3.4 Без соответствующего процесса и после окончательного выхода

- **GIVEN** пустая панель без соответствующего живого процесса или панель после окончательного выхода агента
- **WHEN** приходит устаревший или чужой `pane.report_agent_session`/`pane.report_agent` с сессией и/или состоянием и получает `ok`
- **THEN** `agent_session`, authority, метка агента, `agent_status` и `state_change_seq` не создаются, не восстанавливаются и не меняются; последующий валидный запуск с новым живым процессом и отчётом применяется

### Requirement: Session-only источники и Claude не получают authority полного lifecycle (ASA-4)

Session-only интеграции и reserved native state источники, включая `herdr:claude`, SHALL получать отчётом `pane.report_agent_session` только `agent_session` и MUST NOT получать authority полного lifecycle или менять состояние через `pane.report_agent`. Отсутствие поля `screen_detection_skipped` в JSON-ответах эквивалентно `false`.

#### Scenario: ASA-4.1 Session-only интеграция

- **GIVEN** панель с экранным или нативным состоянием
- **WHEN** отправлены `pane.report_agent_session` от `source=herdr:hermes`, `agent=hermes` с идентификатором сессии и `pane.report_agent` от того же источника с состоянием `working`
- **THEN** `agent_session` отображается, `screen_detection_skipped` отсутствует или равен `false`, `agent.explain --json` не заявляет authority полного lifecycle, а состояние панели не меняется от state-отчёта

#### Scenario: ASA-4.2 Claude как reserved native state источник

- **GIVEN** панель с экранным состоянием
- **WHEN** отправлены `pane.report_agent_session` от `source=herdr:claude`, `agent=claude` с идентификатором сессии и `pane.report_agent` от того же источника с состоянием `working`
- **THEN** `agent_session` отображается, `screen_detection_skipped` отсутствует или равен `false`, `agent.explain --json` не заявляет `full_lifecycle_hook_authority`, а эффективное состояние остаётся экранным

### Requirement: Сохранение и восстановление применённой сессии (ASA-5)

Применённая `agent_session` SHALL сохраняться в снимке и восстанавливаться существующей командой resume Pi/OMP/OpenCode/Claude с приоритетом `resume_argv`. При `resume_agents_on_restore=false` или отсутствии сессии и команды resume агент MUST NOT запускаться. Новых полей снимка, API и команд MUST NOT вводиться.

#### Scenario: ASA-5.1 Восстановление встроенной командой

- **GIVEN** панель с применённой `agent_session` одного из источников Pi, OMP, OpenCode или Claude без записанного `resume_argv` и изолированный сервер с исполняемым файлом-двойником агента, записывающим argv
- **WHEN** сервер останавливается и запускается restore с `resume_agents_on_restore=true`
- **THEN** двойник получает существующую команду resume: Pi `pi --session <path|id>`, OMP `omp --resume=<path|id>`, OpenCode `opencode --session <id>` или Claude `claude --resume <id>`; `agent.get` после старта содержит `agent_session`

#### Scenario: ASA-5.1a Приоритет валидного resume_argv

- **GIVEN** панель с применённой `agent_session` и записанным валидным `resume_argv` и изолированный сервер с исполняемым файлом-двойником агента, записывающим argv
- **WHEN** сервер останавливается и запускается restore с `resume_agents_on_restore=true`
- **THEN** двойник получает именно аргументы `resume_argv`, а `agent.get` после старта содержит `agent_session`

#### Scenario: ASA-5.2 Настройка false и отсутствие сессии

- **GIVEN** панель без сохранённой сессии и пригодной команды resume либо конфигурация с `resume_agents_on_restore=false`
- **WHEN** выполняется restore named session
- **THEN** агент не запускается, файл-отметка argv не создаётся, а панель остаётся в оболочке

### Requirement: Синхронный отказ невалидного resume_argv и команды resume (ASA-5A)

Невалидный `resume_argv` SHALL отклоняться синхронно с `invalid_resume_argv` без постановки отчёта. Для применяемого отчёта `resume_argv` от source, не удерживающего панель, SHALL отклоняться с `resume_not_accepted` при сохранении правил владельца; для неофициального source идентификатор сессии не образует ссылку сессии. `pane.report_agent_session` с новым неприменённым `agent_session_id` от официального `herdr:<agent>` SHALL получать `ok` без записи команды resume, не заменяя сессию/authority.

#### Scenario: ASA-5.3 Невалидный resume_argv

- **GIVEN** панель с применённой `agent_session` и authority
- **WHEN** `pane.report_agent` или `pane.report_agent_session` получает невалидный `resume_argv`
- **THEN** ответ синхронно содержит ошибку `invalid_resume_argv`, отчёт не ставится, а `agent_session`, authority и состояние панели не меняются

#### Scenario: ASA-5.4 report_agent без нового идентификатора сессии

- **GIVEN** панель удерживается другим source/authority
- **WHEN** вызывается применяемый к панели `pane.report_agent` без нового идентификатора сессии с валидным `resume_argv` от source, который панель не удерживает
- **THEN** ответ содержит ошибку `resume_not_accepted`, команда resume не принимается, а остальные правила владельца сохраняются: `agent_session` и authority прежнего владельца не заменяются

#### Scenario: ASA-5.4a report_agent_session от неофициального source

- **GIVEN** панель удерживается другим source/authority
- **WHEN** вызывается применяемый к панели `pane.report_agent_session` от неофициального source, идентификатор которого не образует ссылку сессии, с валидным `resume_argv` от source, который панель не удерживает
- **THEN** ответ содержит ошибку `resume_not_accepted`, команда resume не принимается, а остальные правила владельца сохраняются: `agent_session` и authority прежнего владельца не заменяются

#### Scenario: ASA-5.5 Новый неприменённый session-отчёт не записывает resume_argv

- **GIVEN** панель удерживается другим source/authority с применённой сессией и authority
- **WHEN** вызывается `pane.report_agent_session` с новым идентификатором сессии, отличным от текущей сессии, и валидным `resume_argv` от официального source `herdr:<agent>` (например, `herdr:omp`, `agent=omp`), который панель не удерживает
- **THEN** ответ `ok`, переданный `resume_argv` не записывается как команда resume, а `agent_session` и authority прежнего владельца не заменяются
