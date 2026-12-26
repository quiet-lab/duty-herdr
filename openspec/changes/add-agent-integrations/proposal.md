# Proposal

## Why

OpenCode 2.2.0 с установленной интеграцией v13 загружает TUI- и server-плагины, но контракт интеграции выполняется не полностью: server plugin локального lifecycle (`run`, `mini --standalone`) не сообщает сессию с распознанным `session_start_source`, а установленная v13 считается актуальной, хотя ассеты должны быть обновлены. Общий серверный gate применения отчётов при активном нативном статусе программы исправляется в соседних изменениях `add-agent-session-authority` и `add-agent-program-status`; здесь фиксируется только внешний контракт интеграции OpenCode.

## What Changes

- Поднять версию интеграции OpenCode и маркеры затронутых ассетов так, чтобы прежняя установка v13 показывалась как `outdated`, а `herdr integration install opencode` переводил её в `current`; повторная установка идемпотентна, версии других целей не меняются.
- Сохранить установку, обновление и удаление с чужими плагинами, опциями и форматированием JSONC; при ошибке конфигурации файлы не меняются; 17 целей `IntegrationTarget` и формы CLI/API сохраняются.
- Зафиксировать контракт V2 TUI OpenCode 2.2.0: выбранная корневая сессия сообщается с `session_start_source=select`, lifecycle — отчётами состояния с возрастающим `seq`; повтор выбора идемпотентен, дочерняя сессия не заменяет корневую, без плагина или сессии остаётся экранный fallback.
- Исправить server plugin локального lifecycle: для `opencode run` и `opencode mini --standalone` сообщать сессию с распознанным `session_start_source` до или вместе с отчётами состояния; без плагина или сессии сохраняется экранный fallback. Применение и удержание сессии и authority определяются capability `agent-session-authority`.

## Capabilities

### New Capabilities

- `agent-integrations`: версия, статус, идемпотентная установка и удаление интеграции OpenCode с сохранением пользовательских конфигураций; отчёты V2 TUI и server plugin локального lifecycle OpenCode 2.2.0.

### Modified Capabilities

Нет: действующие спецификации workspace-hierarchy сохраняются без изменений.

## Impact

Затрагиваются OpenCode-ассеты в `src/integration/assets/opencode/`, константа версии и проверка статуса интеграции OpenCode, а также внешние проверки CLI/API интеграций и ассетов через fake Herdr Unix socket. Не меняются generation 1, codecs, `PROTOCOL_VERSION`, wire tags, JSON fixtures, обязательные поля и методы API, JSON-схема, ассеты Pi, OMP и Claude, загрузчик OpenCode и установленная раскладка, PATH/executable override и OMP manifest. `docs/next` в изменение не входит.

Установка, версии, сохранение конфигураций и fake-socket проверки независимы; удержание authority на реальном OpenCode 2.2.0 зависит от `add-agent-session-authority` и `add-agent-program-status`.
