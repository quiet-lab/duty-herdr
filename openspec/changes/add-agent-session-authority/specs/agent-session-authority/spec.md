# Spec Delta

## Purpose

Определяет применение, удержание и публичные проекции session/state-отчётов интеграций полного lifecycle, а также сохранение и восстановление применённой сессии. Терминальный протокол нативного статуса и его приоритет определяет `agent-program-status`; установка, версии и ассеты OpenCode — `agent-integrations`.

## ADDED Requirements

### Requirement: Применение отчётов полного lifecycle независимо от порядка и нативного статуса (ASA-1)

Herdr SHALL применять session/state-отчёты полного lifecycle при наличии живого процесса в любом порядке отчёта/OSC, при нативном статусе и повторном запуске; нативный статус MUST NOT отменять их, а отчёт до обнаружения SHALL удерживаться до появления процесса (включая OpenCode `select` без `seq`).

#### Scenario: ASA-1.1 Pi startup при активном нативном статусе

- **GIVEN** панель с живым процессом Pi и активным нативным статусом программы
- **WHEN** агент отправляет `pane.report_agent_session` с `source=herdr:pi`, `agent=pi`, `session_start_source=startup`, путём сессии и `seq`, затем `pane.report_agent` с возрастающим `seq` и состоянием
- **THEN** после обработки событий `pane.get` и `agent.get` содержат эту `agent_session`, authority полного lifecycle активна и удерживается; пока активен нативный статус, эффективный `agent_status` определяется им, а последний валидный hook state сохраняется и определяет состояние после `clear` по общим правилам

#### Scenario: ASA-1.2 OpenCode select без seq

- **GIVEN** панель с живым процессом OpenCode и активным нативным статусом программы
- **WHEN** приходит `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `session_start_source=select`, идентификатором сессии и без `seq`, затем повторяется с тем же идентификатором
- **THEN** `agent_session` с этим идентификатором виден, authority полного lifecycle активна и удерживается, повтор не меняет результат и не сбрасывает authority; пока активен нативный статус, эффективный `agent_status` определяется им, а последующий `pane.report_agent` сохраняет последний валидный hook state, который определяет состояние после `clear` по общим правилам

#### Scenario: ASA-1.3 Отчёт до обнаружения и порядок state/session

- **GIVEN** панель без обнаруженного процесса и контролируемый процесс Pi, OMP или OpenCode в PATH
- **WHEN** startup-отчёт с `seq` или OpenCode `select` без `seq` приходит до обнаружения процесса, затем процесс появляется и остаётся жив; в другом порядке state-отчёт приходит раньше session-отчёта, а затем наоборот
- **THEN** до появления процесса authority не создаётся, отчёт удерживается; после появления соответствующего живого процесса `agent_session` и authority применяются и сохраняются, а оба порядка state/session дают одинаковый итог

#### Scenario: ASA-1.4 Повторный запуск того же агента

- **GIVEN** панель с ранее применённой сессией и authority Pi или OpenCode
- **WHEN** прежний процесс завершается и тот же агент запускается с новой сессией, отправив отчёт до или после обнаружения нового процесса
- **THEN** новая `agent_session` заменяет прежнюю, authority удерживается, а эффективный статус соответствует новой сессии

### Requirement: Публичные проекции сессии, состояния и событий (ASA-2)

При активной authority полного lifecycle проекции `pane.get`, `agent.get` и `agent.list` SHALL показывать применённые `agent_session` и `agent_status`; `agent.explain --json` MUST NOT заявлять экранный fallback и SHALL называть фактический источник. Переходы SHALL наблюдаться событиями и `agent.wait`.

#### Scenario: ASA-2.1 Проекции, события и agent.wait

- **GIVEN** панель с применённой сессией полного lifecycle и активной authority без перекрывающего нативного статуса
- **WHEN** приходят `pane.report_agent` с состояниями `working`, `blocked` и `idle` и возрастающим `seq`
- **THEN** после каждого события `pane.get`, `agent.get` и `agent.list` показывают соответствующее состояние и `agent_session`, `agent.get`/`agent.list` имеют `screen_detection_skipped=true`, `agent.explain --json` имеет `screen_detection_skipped=true`, `screen_detection_skip_reason="full_lifecycle_hook_authority"` и `fallback_reason=null`, событие `pane.agent_status_changed` публикует переход, а `agent.wait --until blocked` и `agent.wait --until idle` завершаются по отчётному состоянию

#### Scenario: ASA-2.2 Explain при активном нативном статусе

- **GIVEN** панель с применённой `agent_session` полного lifecycle и активным нативным статусом программы `idle`
- **WHEN** запрашивается `agent.explain --json`
- **THEN** `agent_session` остаётся видимым, `screen_detection_skipped=true`, `fallback_reason=null`, а `screen_detection_skip_reason` называет фактический неэкранный источник: `full_lifecycle_hook_authority`, когда состояние определяет hook authority, либо источник нативного статуса, когда он перекрывает состояние; экранный fallback не заявляется

### Requirement: Устаревшие и чужие отчёты не заменяют состояние, а `ok` означает асинхронное принятие (ASA-3)

Устаревший `seq`, заменённая сессия, чужой владелец, отчёт без живого процесса или после окончательного выхода MUST NOT создавать, восстанавливать или заменять `agent_session`, `agent_status` и `state_change_seq`. Ответ `ok` SHALL означать асинхронное принятие; ошибки валидации `resume_argv` синхронны.

#### Scenario: ASA-3.1 Устаревший seq и старая сессия

- **GIVEN** панель с применённой сессией B, текущим состоянием и `seq` для источника полного lifecycle
- **WHEN** приходит отчёт с меньшим или равным `seq` или отчёт, ссылающийся на ранее заменённую сессию A, и получает `ok`, после чего приходит следующий валидный отчёт с большим `seq`
- **THEN** `agent_session` остаётся B, событие и проекции отражают только следующий валидный отчёт, а устаревший отчёт не меняет состояние и `state_change_seq`

#### Scenario: ASA-3.2 Чужой владелец без подтверждённого перехода

- **GIVEN** панель с живым процессом Pi, применённой сессией и authority Pi
- **WHEN** `pane.report_agent_session` или `pane.report_agent` от другого `source`/`agent` без подтверждённого живым процессом перехода владения получает `ok`
- **THEN** `agent_session`, метка агента и authority остаются прежними, а следующий валидный отчёт текущего владельца применяется

#### Scenario: ASA-3.3 Применение после события, а не в ответе ok

- **GIVEN** подписка на события панели оформлена до отправки отчёта
- **WHEN** `pane.report_agent` или `pane.report_agent_session` возвращает `ok`
- **THEN** применение не требуется в момент ответа; изменение состояния наблюдаемо по событию `pane.agent_status_changed` и последующему API-чтению, которое выполняется после этого события

#### Scenario: ASA-3.4 Без соответствующего процесса и после окончательного выхода

- **GIVEN** пустая панель без соответствующего живого процесса или панель после окончательного выхода агента
- **WHEN** приходит устаревший или чужой `pane.report_agent_session`/`pane.report_agent` с сессией и/или состоянием и получает `ok`
- **THEN** `agent_session`, authority, метка агента, `agent_status` и `state_change_seq` не создаются, не восстанавливаются и не меняются; последующий валидный запуск с новым живым процессом и отчётом применяется

### Requirement: Session-only источники и Claude не получают authority полного lifecycle (ASA-4)

Session-only интеграции и reserved native state источники, включая `herdr:claude`, SHALL получать отчётом `pane.report_agent_session` только `agent_session` и MUST NOT получать authority полного lifecycle или менять состояние через `pane.report_agent`.

#### Scenario: ASA-4.1 Session-only интеграция

- **GIVEN** панель с экранным или нативным состоянием
- **WHEN** отправлены `pane.report_agent_session` от `source=herdr:hermes`, `agent=hermes` с идентификатором сессии и `pane.report_agent` от того же источника с состоянием `working`
- **THEN** `agent_session` отображается, `screen_detection_skipped=false`, `agent.explain --json` не заявляет authority полного lifecycle, а состояние панели не меняется от state-отчёта

#### Scenario: ASA-4.2 Claude как reserved native state источник

- **GIVEN** панель с экранным состоянием
- **WHEN** отправлены `pane.report_agent_session` от `source=herdr:claude`, `agent=claude` с идентификатором сессии и `pane.report_agent` от того же источника с состоянием `working`
- **THEN** `agent_session` отображается, `screen_detection_skipped=false`, `agent.explain --json` не заявляет `full_lifecycle_hook_authority`, а эффективное состояние остаётся экранным

### Requirement: Сохранение и восстановление применённой сессии (ASA-5)

Применённая `agent_session` SHALL сохраняться в снимке и восстанавливаться существующей командой resume Pi/OMP/OpenCode/Claude с приоритетом `resume_argv`. При `resume_agents_on_restore=false` или отсутствии сессии и команды resume агент MUST NOT запускаться. Новых полей снимка, API и команд MUST NOT вводиться.

#### Scenario: ASA-5.1 Восстановление встроенной командой и приоритет resume_argv

- **GIVEN** панель с применённой `agent_session` одного из источников Pi, OMP, OpenCode или Claude и изолированный сервер с исполняемым файлом-двойником агента, записывающим argv
- **WHEN** сервер останавливается и запускается restore с `resume_agents_on_restore=true`
- **THEN** двойник получает существующую команду resume: Pi `pi --session <path|id>`, OMP `omp --resume=<path|id>`, OpenCode `opencode --session <id>` или Claude `claude --resume <id>`; `agent.get` после старта содержит `agent_session`; при наличии валидного `resume_argv` двойник получает именно его аргументы

#### Scenario: ASA-5.2 Настройка false и отсутствие сессии

- **GIVEN** панель без сохранённой сессии и пригодной команды resume либо конфигурация с `resume_agents_on_restore=false`
- **WHEN** выполняется restore named session
- **THEN** агент не запускается, файл-отметка argv не создаётся, а панель остаётся в оболочке

#### Scenario: ASA-5.3 Ошибки resume_argv

- **GIVEN** отчёт с невалидным `resume_argv` либо `resume_argv` от пользовательского источника, не удерживающего панель
- **WHEN** вызывается `pane.report_agent` или `pane.report_agent_session`
- **THEN** возвращается соответственно `invalid_resume_argv` или `resume_not_accepted`, а отчёт и команда resume не применяются
