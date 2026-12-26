# agent-integrations Specification

## Purpose

Определяет внешний контракт интеграции OpenCode 2.2.0: актуальность и идемпотентную установку, сохранение пользовательской конфигурации, отчёты V2 TUI и server plugin локального lifecycle. Применение и удержание session-отчётов и authority при активном нативном статусе определяет capability `agent-session-authority`; терминальный протокол нативного статуса — `agent-program-status`.

## Requirements

### Requirement: AIR-1. Версия и статус интеграции OpenCode
После изменения ассетов OpenCode прежняя установка v13 SHALL показываться как `outdated`, а `herdr integration install opencode` SHALL переводить её в `current`; повторная установка MUST быть идемпотентной. Версии и состояния остальных целей MUST NOT изменяться. Новые поля JSON API MUST NOT добавляться: `integration.list` сообщает состояние в поле `state`, а установленную и ожидаемую версии показывает `herdr integration status` и маркеры файлов ассетов.

#### Scenario: Установка v13 становится outdated
- **GIVEN** изолированные `HOME`, `XDG_CONFIG_HOME` и `XDG_STATE_HOME` содержат установленную интеграцию OpenCode v13 и другие цели со своими версиями
- **WHEN** выполняются `herdr integration status` и запрос `integration.list`
- **THEN** `integration.list` сообщает для OpenCode `state="outdated"`, `herdr integration status` показывает установленную версию v13 и ожидаемую v14, а версии и состояния остальных целей не меняются

#### Scenario: Установка переводит v13 в current и идемпотентна
- **GIVEN** в изолированном окружении установлена интеграция OpenCode v13
- **WHEN** выполняется `herdr integration install opencode`, затем он повторяется
- **THEN** после первого вызова `integration.list` сообщает для OpenCode `state="current"`, `herdr integration status` показывает `current (v14)`, файлы трёх ассетов содержат маркер версии v14, а повторный вызов не дублирует регистрации в `tui.jsonc`/`tui.json`/`cli.json`, не меняет чужие файлы и оставляет состояние `current`

### Requirement: AIR-2. Сохранение конфигурации и форм контракта интеграций
Установка и повторная установка `herdr integration install opencode` поверх прежней установки OpenCode SHALL сохранять чужие плагины, опции и JSONC и при ошибке конфигурации MUST NOT менять байты файлов ассетов и конфигурации; удаление при валидной конфигурации SHALL убирать только записи и файлы Herdr; 17 целей CLI/API, три значения `state`, обязательные поля ответов и замороженные формы API/CLI MUST сохраняться.

#### Scenario: Чужие плагины, опции и JSONC сохраняются при установке и повторной установке
- **GIVEN** изолированный конфигурационный каталог OpenCode содержит `tui.jsonc` или `tui.json` с комментариями, чужими плагинами и опциями, `cli.json` с чужими плагинами и настройками, а при наличии `tui.json`/`kv.json` действует отложенная регистрация V2
- **WHEN** выполняется `herdr integration install opencode`, затем повторный `herdr integration install opencode` поверх прежней установки
- **THEN** чужие записи, опции и комментарии сохраняются, записи Herdr добавляются или заменяются без дублей, а отложенная регистрация сохраняется

#### Scenario: Удаление при валидной конфигурации убирает только записи Herdr
- **GIVEN** изолированный конфигурационный каталог OpenCode содержит валидные `tui.jsonc` или `tui.json` и `cli.json` с записями Herdr, чужими плагинами, опциями и комментариями
- **WHEN** выполняется `herdr integration uninstall opencode`
- **THEN** удаляются только принадлежащие Herdr плагины, записи и управляемые файлы, а чужие записи, опции и комментарии сохраняются

#### Scenario: Ошибка конфигурации не меняет файлы установки
- **GIVEN** в изолированном каталоге уже лежат ассеты прежней установки и конфигурация с ошибкой: невалидный JSON, не-массив `plugin`/`plugins`, жёсткая ссылка файла конфигурации или отсутствующий каталог OpenCode
- **WHEN** выполняется `herdr integration install opencode` или повторный `herdr integration install opencode` поверх прежней установки
- **THEN** команда завершается ошибкой, байты файлов ассетов и конфигурации не меняются и новые управляемые файлы не создаются

#### Scenario: Формы API и CLI сохраняются
- **GIVEN** изолированное окружение с установленной интеграцией OpenCode
- **WHEN** выполняются `herdr integration status`, `install`, `uninstall` и запрос `integration.list`
- **THEN** CLI принимает прежние 17 встроенных целей и экспериментальную `letta`, JSON-ответы сохраняют обязательные поля и три значения `state`, а замороженные формы generation 1 и схема API не изменяются

### Requirement: AIR-3. V2 TUI OpenCode 2.2.0 сообщает корневую сессию и lifecycle
Установленные актуальные ассеты OpenCode SHALL загружаться OpenCode 2.2.0 без ручной правки конфигурации; V2 TUI SHALL сообщать выбранную корневую сессию через `pane.report_agent_session` с `session_start_source=select` и состояния `working`/`blocked`/`idle` через `pane.report_agent` с возрастающим `seq`. Повтор выбора и retry MUST быть идемпотентны, выбор дочерней сессии MUST NOT заменять корневую, а существующий V1-контракт плагинов MUST сохраняться.

#### Scenario: V2 TUI сообщает выбранную корневую сессию и lifecycle
- **GIVEN** установленные актуальные ассеты OpenCode, управляемый двойник публичного API и событий OpenCode 2.2.0 с корневой сессией и fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`)
- **WHEN** публичная точка входа V2 TUI-плагина выбирает корневую сессию и получает управляемые события состояний `idle`, `working` и `blocked`
- **THEN** fake socket получает `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `agent_session_id` корневой сессии и `session_start_source=select`, а также `pane.report_agent` с этими состояниями и возрастающим `seq`

#### Scenario: Повтор выбора и retry идемпотентны
- **GIVEN** установленные актуальные ассеты OpenCode, управляемый двойник публичного API и событий OpenCode 2.2.0 с корневой сессией и fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), и V2 TUI-плагин уже сообщил выбранную корневую сессию
- **WHEN** публичная точка входа V2 TUI-плагина повторяет выбор той же корневой сессии и retry отчёта выбора
- **THEN** fake socket получает отчёты только с `agent_session_id` той же корневой сессии, session-отчёты несут `session_start_source=select`, а корневая сессия остаётся выбранной и не заменяется

#### Scenario: Выбор дочерней сессии не заменяет корневую
- **GIVEN** установленные актуальные ассеты OpenCode, управляемый двойник публичного API и событий OpenCode 2.2.0 с корневой и дочерней сессиями и fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), и V2 TUI-плагин выбрал корневую сессию
- **WHEN** публичная точка входа V2 TUI-плагина получает выбор дочерней сессии
- **THEN** session-отчёт дочерней сессии не заменяет корневую: fake socket получает отчёты с `agent_session_id` корневой сессии, а не с дочерним идентификатором

#### Scenario: Отсутствие плагина или сессии сохраняет fallback
- **GIVEN** управляемый двойник публичного API и событий OpenCode 2.2.0 без установленного плагина или без выбранной сессии и fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`)
- **WHEN** публичная точка входа TUI и обычные переходы не дают выбранной сессии
- **THEN** session-отчёт OpenCode не отправляется, `agent_session` не устанавливается, и Herdr использует экранный fallback

#### Scenario: Существующий V1-контракт сохраняется
- **GIVEN** установленные ассеты OpenCode
- **WHEN** выполняются существующие внешние asset-тесты V1 server hooks и TUI с Bun-двойником `node:net` (`mock.module("node:net")`)
- **THEN** прежние методы, поля и переходы V1 остаются совместимыми, включая последовательности state-only отчётов V1 server hooks без предварительного session-отчёта; живой V1 probe не требуется

### Requirement: AIR-4. Server plugin локального lifecycle OpenCode
V2 server plugin SHALL для `opencode run`, `mini --standalone` и их приватного сервера `serve --stdio` без `--service` на первом state-bearing событии с идентификатором сессии сообщать корневую сессию через `pane.report_agent_session` (`session_start_source=startup`, `seq` меньше `seq` первого state-отчёта). Legacy `--mini` — V1 compatibility без V2-гарантий. V1 hooks MUST сохранять state-only отчёты; без плагина или сессии — fallback. Применение/authority — `agent-session-authority`.

#### Scenario: Локальный lifecycle сообщает сессию с распознанным источником
- **GIVEN** установленный актуальный server plugin, управляемый двойник публичного API и событий OpenCode 2.2.0, fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), и процесс с argv `opencode run` или `opencode mini --standalone`
- **WHEN** публичная точка входа V2 server plugin получает первое поддерживаемое событие плагина новой сессии, несущее состояние (state-bearing) и идентификатор сессии
- **THEN** fake socket получает `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `agent_session_id` корневой сессии, `session_start_source=startup` и `seq`, меньшим `seq` первого state-отчёта этой сессии, раньше `pane.report_agent` с первым state-отчётом этой сессии, без требования TUI-плагина

#### Scenario: Повтор события той же сессии идемпотентен
- **GIVEN** установленный актуальный server plugin, управляемый двойник публичного API и событий OpenCode 2.2.0, fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), процесс с argv `opencode run` или `opencode mini --standalone` и обработанное первое state-bearing событие новой сессии
- **WHEN** публичная точка входа V2 server plugin получает повторное поддерживаемое state-bearing событие с тем же идентификатором сессии
- **THEN** fake socket содержит один `pane.report_agent_session` с идентификатором корневой сессии и `session_start_source=startup`, повторное событие не отправляет новый session-отчёт и не заменяет сессию

#### Scenario: Приватный сервер serve --stdio входит в локальный lifecycle
- **GIVEN** установленный актуальный server plugin, управляемый двойник публичного API и событий OpenCode 2.2.0, fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), и процесс с argv `["bun","/$bunfs/root/opencode","serve","--stdio","--port","0"]` — приватный локальный сервер 2.2.0 без `--service` для `opencode run` или `opencode mini --standalone`
- **WHEN** публичная точка входа V2 server plugin получает первое поддерживаемое state-bearing событие новой сессии с идентификатором сессии
- **THEN** fake socket получает `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `agent_session_id` корневой сессии, `session_start_source=startup` и `seq`, меньшим `seq` первого state-отчёта этой сессии, раньше `pane.report_agent` с первым state-отчётом этой сессии, как в AIR-4

### Requirement: AIR-4A. Дочерняя сессия в локальном lifecycle
Для state-bearing события дочерней сессии V2 server plugin SHALL сообщать корневую сессию: session-отчёт MUST содержать `agent_session_id` корневой сессии, `session_start_source=startup` и `seq` общего счётчика меньше `seq` первого state-отчёта; дедупликация MUST идти по входящему идентификатору; повтор MUST NOT создавать session-отчёт, дочерняя сессия MUST NOT заменять корневую. State-отчёт SHALL быть только для события с состоянием. При неизвестном корне оба отчёта MUST NOT отправляться.

#### Scenario: Событие дочерней сессии сообщает корневую
- **GIVEN** установленный актуальный server plugin, управляемый двойник публичного API и событий OpenCode 2.2.0 с корневой и дочерней сессиями, fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), процесс с argv `opencode run` или `opencode mini --standalone`, корневая сессия уже сообщена отчётом `pane.report_agent_session` с `session_start_source=startup` и обработано её первое state-bearing событие
- **WHEN** публичная точка входа V2 server plugin получает state-bearing событие дочерней сессии с новым входящим идентификатором, затем повтор того же события дочерней сессии
- **THEN** session- и state-отчёты дочернего события содержат `agent_session_id` корневой сессии, а не дочерний идентификатор, session-отчёт несёт `session_start_source=startup` и `seq`, меньший `seq` первого state-отчёта этой сессии, первое событие дочерней сессии добавляет session-отчёт с идентификатором корневой сессии, повтор события той же дочерней сессии новый session-отчёт не создаёт, а корневая сессия не заменяется

#### Scenario: Неизвестный корень дочерней сессии не отправляет отчёты
- **GIVEN** установленный актуальный server plugin, управляемый двойник публичного API и событий OpenCode 2.2.0 с корневой и дочерней сессиями, fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), процесс с argv `opencode run` или `opencode mini --standalone` и дочерняя сессия, корень которой не определяется
- **WHEN** публичная точка входа V2 server plugin получает state-bearing событие этой дочерней сессии
- **THEN** fake socket не получает session- и state-отчётов для этого события, а дочерний идентификатор не сообщается

#### Scenario: Общие серверы и TUI не входят в локальный lifecycle
- **GIVEN** установленный актуальный server plugin, управляемый двойник публичного API и событий OpenCode 2.2.0, fake Herdr Unix socket, реализованный Bun-двойником `node:net` (`mock.module("node:net")`), и процесс: общий `serve` без `--stdio`, `serve --service`, `web`, `attach` или TUI-worker
- **WHEN** публичная точка входа V2 server plugin получает поддерживаемые события сессии
- **THEN** server plugin не отправляет session- и state-отчёты, а выбор корневой сессии остаётся у TUI-плагина

#### Scenario: Отсутствие плагина или сессии сохраняет fallback
- **GIVEN** server plugin не установлен или поддерживаемое state-bearing событие плагина с идентификатором сессии отсутствует
- **WHEN** запускается `opencode run` или `opencode mini --standalone`
- **THEN** session-отчёт OpenCode не отправляется, `agent_session` не устанавливается, и Herdr сохраняет экранный fallback
