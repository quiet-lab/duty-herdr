# Proposal

## Why

OpenCode 2.2.0 с установленной интеграцией v13 загружает TUI- и server-плагины, но контракт интеграции выполняется не полностью: server plugin локального lifecycle не проходит argv-gate для `mini --standalone` и не адаптирован к фактически поддерживаемой в 2.2.0 публичной поверхности событий, поэтому локальный lifecycle не сообщает сессию с распознанным `session_start_source`, а установленная v13 считается актуальной, хотя ассеты должны быть обновлены. Общий серверный gate применения отчётов при активном нативном статусе программы исправляется в соседних изменениях `add-agent-session-authority` и `add-agent-program-status`; здесь фиксируется только внешний контракт интеграции OpenCode.

## What Changes

- Поднять версию интеграции OpenCode и маркеры трёх bundled-ассетов так, чтобы прежняя установка v13 показывалась как `outdated`, а `herdr integration install opencode` переводил её в `current`; повторная установка идемпотентна, версии других целей не меняются; `integration.list` сообщает только `state`, версии показывает `herdr integration status` и маркеры файлов, новые поля API не добавляются.
- Сохранить установку и обновление с чужими плагинами, опциями и форматированием JSONC, при ошибке конфигурации установка и обновление не меняют файлы; удаление при валидной конфигурации убирает только записи Herdr, сохраняя чужие; 17 целей CLI/API и формы API/CLI сохраняются.
- Зафиксировать контракт V2 TUI OpenCode 2.2.0: выбранная корневая сессия сообщается с `session_start_source=select`, lifecycle — отчётами состояния с возрастающим `seq`; повтор выбора идемпотентен, дочерняя сессия не заменяет корневую, без плагина или сессии остаётся экранный fallback.
- Исправить server plugin локального lifecycle: добавить argv-gate для `mini --standalone`, адаптировать его к поддерживаемой публичной поверхности событий OpenCode 2.2.0 и для `opencode run`/`opencode mini --standalone` сообщать сессию с `session_start_source=startup` на любом поддерживаемом событии плагина с идентификатором сессии не позже первого state-отчёта этой сессии; без плагина или сессии сохраняется экранный fallback. Применение и удержание сессии и authority определяются capability `agent-session-authority`.

## Capabilities

### New Capabilities

- `agent-integrations`: версия, статус, идемпотентная установка и удаление интеграции OpenCode с сохранением пользовательских конфигураций; отчёты V2 TUI и server plugin локального lifecycle OpenCode 2.2.0.

### Modified Capabilities

Нет: действующие спецификации workspace-hierarchy сохраняются без изменений.

## Impact

Затрагиваются OpenCode-ассеты в `src/integration/assets/opencode/`, константа версии и внутренний тест bundled-версий, server plugin и внешние проверки CLI/API интеграций и ассетов через публичные точки входа плагинов, управляемый двойник публичного API и событий OpenCode 2.2.0 и fake Herdr Unix socket (Bun-двойник `node:net`, `mock.module("node:net")`). Не меняются generation 1, codecs, `PROTOCOL_VERSION`, wire tags, JSON fixtures, обязательные поля и методы API, JSON-схема, ассеты Pi, OMP и Claude, загрузчик OpenCode и установленная раскладка, поведение uninstall, PATH/executable override и OMP manifest. `docs/next` в изменение не входит.

Установка, версии, сохранение конфигураций и fake-socket проверки независимы; удержание authority на реальном OpenCode 2.2.0 зависит от `add-agent-session-authority` и `add-agent-program-status`.
