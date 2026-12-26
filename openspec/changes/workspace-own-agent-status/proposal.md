# Proposal

## Why

В Spaces родительский workspace показывает прогресс или блокировку потомков и linked-worktree, хотя его собственный агент ждёт ввода; строка workspace должна отражать только собственных агентов этого workspace. `workspace get/list` и снимок уже публикуют собственный статус узла, поэтому расхождение возникает в агрегации строки Spaces.

## What Changes

- Заменить в `workspace-hierarchy-sidebar` требование агрегации статуса по всему явному поддереву требованием о собственном статусе workspace.
- Убрать в Spaces влияние статусов явных потомков любого уровня и linked-worktree на строку любого другого workspace; сохранить объединение статусов собственных панелей и вкладок workspace и существующий fallback узла без агента.
- Заменить агрегирование статуса worktree-группы сохранением её группировки и порядка: каждая строка корня и linked-worktree показывает собственный статус своего workspace.
- Сохранить `agent_status` в `workspace get/list`, событиях, клиентском снимке и Spaces собственным статусом workspace без новых полей и методов.

## Capabilities

### New Capabilities

Нет.

### Modified Capabilities

- `workspace-hierarchy-sidebar`: агрегация статуса по явному поддереву заменяется собственным статусом узла; агрегирование worktree-группы заменяется собственным статусом каждой строки при сохранении группировки.

## Impact

Затрагиваются проекция статусов строк Spaces в `src/client/shell/sidebar.rs` и её внешние client/frame-проверки; серверное вычисление собственного статуса workspace (`src/workspace/aggregate.rs`, `src/app/creation.rs`) сохраняется как источник `WorkspaceInfo.agent_status`. Формы API, JSON-схема, `PROTOCOL_VERSION`, generation 1, codecs, tree grouping, ordering, сворачивание, токены и мышь не меняются. `docs/next` не затрагивается.
