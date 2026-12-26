# Spec Delta

## Purpose

Определяет внешний контракт интеграции OpenCode 2.2.0: актуальность и идемпотентную установку, сохранение пользовательской конфигурации, отчёты V2 TUI и server plugin локального lifecycle. Применение и удержание session-отчётов и authority при активном нативном статусе определяет capability `agent-session-authority`; терминальный протокол нативного статуса — `agent-program-status`.

## ADDED Requirements

### Requirement: AIR-1. Версия и статус интеграции OpenCode
После изменения ассетов OpenCode прежняя установка v13 SHALL показываться как `outdated`, а `herdr integration install opencode` SHALL переводить её в `current`; повторная установка MUST быть идемпотентной. Версии и состояния остальных целей MUST NOT изменяться.

#### Scenario: Установка v13 становится outdated
- **GIVEN** изолированные `HOME`, `XDG_CONFIG_HOME` и `XDG_STATE_HOME` содержат установленную интеграцию OpenCode v13 и другие цели со своими версиями
- **WHEN** выполняются `herdr integration status` и запрос `integration.list`
- **THEN** OpenCode имеет состояние `outdated`, а версии и состояния остальных целей не меняются

#### Scenario: Установка переводит v13 в current и идемпотентна
- **GIVEN** в изолированном окружении установлена интеграция OpenCode v13
- **WHEN** выполняется `herdr integration install opencode`, затем он повторяется
- **THEN** после первого вызова `status` и `integration.list` показывают `current` с актуальной версией, файлы содержат актуальные маркеры, а повторный вызов не дублирует регистрации в `tui.jsonc`/`tui.json`/`cli.json`, не меняет чужие файлы и оставляет состояние `current`

### Requirement: AIR-2. Сохранение конфигурации и форм контракта интеграций
`herdr integration install|uninstall opencode` и обновление установки SHALL изменять только принадлежащие Herdr плагины и записи, сохраняя чужие плагины, опции и форматирование JSONC; при ошибке конфигурации файлы ассетов и конфигурации MUST NOT изменяться. Набор из 17 целей `IntegrationTarget`, три значения `IntegrationState` и формы CLI/JSON API интеграций MUST сохраняться.

#### Scenario: Чужие плагины, опции и JSONC сохраняются
- **GIVEN** изолированный конфигурационный каталог OpenCode содержит `tui.jsonc` или `tui.json` с комментариями, чужими плагинами и опциями, `cli.json` с чужими плагинами и настройками, а при наличии `tui.json`/`kv.json` действует отложенная регистрация V2
- **WHEN** выполняются установка актуальной версии, обновление прежней установки и `herdr integration uninstall opencode`
- **THEN** чужие записи, опции и комментарии сохраняются, записи Herdr добавляются, заменяются или удаляются без дублей, отложенная регистрация сохраняется, а удаление убирает только принадлежащие Herdr плагины и записи

#### Scenario: Ошибка конфигурации не меняет файлы
- **GIVEN** в изолированном каталоге уже лежат ассеты прежней установки и конфигурация с ошибкой: невалидный JSON, не-массив `plugin`/`plugins`, жёсткая ссылка файла конфигурации или отсутствующий каталог OpenCode
- **WHEN** выполняются `install` или `uninstall` интеграции OpenCode
- **THEN** команда завершается ошибкой, а байты файлов ассетов и конфигурации не меняются и новые управляемые файлы не создаются

#### Scenario: Формы API и CLI сохраняются
- **GIVEN** изолированное окружение с установленной интеграцией OpenCode
- **WHEN** выполняются `herdr integration status`, `install`, `uninstall` и запрос `integration.list`
- **THEN** CLI принимает прежние 17 встроенных целей и экспериментальную `letta`, JSON-ответы сохраняют обязательные поля и значения состояний, а замороженные формы generation 1 и схема API не изменяются

### Requirement: AIR-3. V2 TUI OpenCode 2.2.0 сообщает корневую сессию и lifecycle
Установленные актуальные ассеты OpenCode SHALL загружаться OpenCode 2.2.0 без ручной правки конфигурации; V2 TUI SHALL сообщать выбранную корневую сессию через `pane.report_agent_session` с `session_start_source=select` и состояния `working`/`blocked`/`idle` через `pane.report_agent` с возрастающим `seq`. Повторный отчёт того же выбора MUST быть идемпотентным, выбор дочерней сессии MUST NOT заменять корневую, а существующий V1-контракт плагинов MUST сохраняться.

#### Scenario: V2 TUI сообщает выбранную корневую сессию и lifecycle
- **GIVEN** OpenCode 2.2.0 с установленными актуальными ассетами в изолированном конфигурационном каталоге, корневой и дочерней сессиями и fake Herdr Unix socket
- **WHEN** V2 TUI открывает корневую сессию и переходит между состояниями `idle`, `working` и `blocked`
- **THEN** fake socket получает `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `agent_session_id` корневой сессии и `session_start_source=select`, а также `pane.report_agent` с этими состояниями и возрастающим `seq`; повтор выбора и retry сохраняют ту же корневую сессию, а дочерняя сессия не отправляет заменяющую корневую идентичность

#### Scenario: Отсутствие плагина или сессии сохраняет fallback
- **GIVEN** OpenCode 2.2.0 без установленного плагина или без выбранной сессии
- **WHEN** запускается TUI и выполняются его обычные переходы
- **THEN** session-отчёт OpenCode не отправляется, `agent_session` не устанавливается, и Herdr использует экранный fallback

#### Scenario: Существующий V1-контракт сохраняется
- **GIVEN** установленные ассеты OpenCode
- **WHEN** выполняются существующие внешние asset-тесты V1 server hooks и TUI с двойником `node:net`
- **THEN** прежние методы, поля и переходы V1 остаются совместимыми; живой V1 probe не требуется

### Requirement: AIR-4. Server plugin локального lifecycle OpenCode
Установленный server plugin OpenCode SHALL для `opencode run` и `opencode mini --standalone` сообщать сессию через `pane.report_agent_session` с распознанным `session_start_source` до или вместе с отчётами состояния; при отсутствии плагина или сессии MUST сохраняться экранный fallback. Применение и удержание сессии и authority определяются capability `agent-session-authority`.

#### Scenario: Локальный lifecycle сообщает сессию с распознанным источником
- **GIVEN** OpenCode 2.2.0 с установленным актуальным server plugin, изолированным окружением и fake Herdr Unix socket
- **WHEN** запускается `opencode run` или `opencode mini --standalone` и возникает публичное событие сессии
- **THEN** fake socket получает `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `agent_session_id` сессии и распознанным `session_start_source` до или вместе с первым отчётом состояния этой сессии, без требования TUI-плагина; повтор того же session id идемпотентен

#### Scenario: Отсутствие плагина или сессии сохраняет fallback
- **GIVEN** server plugin не установлен или публичное событие сессии отсутствует
- **WHEN** запускается `opencode run` или `opencode mini --standalone`
- **THEN** session-отчёт OpenCode не отправляется, `agent_session` не устанавливается, и Herdr сохраняет экранный fallback
