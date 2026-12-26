# Design

## Context

См. `proposal.md`. Серверный статус workspace уже собственный: `Workspace::aggregate_state` в `src/workspace/aggregate.rs` объединяет панели только самого workspace через `pane_attention_priority`, а `App::workspace_info` в `src/app/creation.rs` заполняет `WorkspaceInfo.agent_status` через `pane_agent_status`. Клиентский снимок копирует это значение (`src/server/client_shell.rs`), а `EndpointAgentPresentation::project_aggregate_status` в `src/client/shell/endpoint_agent_state.rs` пересчитывает статус workspace только по агентам с тем же `workspace_id`. Расхождение создаёт проекция Spaces: `sidebar::aggregate_statuses` в `src/client/shell/sidebar.rs` поднимает в строку узла максимум явных потомков postorder-обходом и отдельно объединяет статус корня worktree-группы со статусами её linked-worktree.

## Goals / Non-Goals

**Goals:**

- Показывать в строке Spaces собственный статус workspace из его панелей и вкладок.
- Исключить влияние явных потомков любого уровня и linked-worktree на строку другого workspace в раскрытом, свёрнутом и мобильном виде.
- Сохранить приоритет между собственными агентами одного workspace, группировку и порядок worktree-группы и существующий fallback узла без агента.
- Оставить неизменными API, события, снимок, generation 1 и остальные правила дерева.

**Non-Goals:**

- Не менять `WorkspaceInfo.agent_status`, `workspace get/list`, события и серверный расчёт статуса.
- Не вводить новые JSON-поля, методы API, codecs или значения статусов.
- Не менять группировку, порядок, глубину, сворачивание, токены и мышь Spaces.
- Не менять агрегирование вкладок и панелей внутри одного workspace.
- Не править `docs/next` и не выполнять release/install.

## Decisions

### 1. Собственный статус как единственный вход строки Spaces

Единственный источник статуса строки — `ClientShellWorkspace.agent_status`, который приходит из `WorkspaceInfo.agent_status` и уже учитывает собственные панели и вкладки workspace с приоритетом `blocked > done > working > idle > unknown`. Узел без агента сохраняет значение `unknown`, возвращаемое текущим `Workspace::aggregate_state`.

Из `sidebar.rs` удаляются `aggregate_statuses` и `max_status`: postorder-цикл по явным потомкам и объединение с linked-worktree больше не нужны. `WorkspaceEntry.status` заполняется непосредственно из `snapshot.workspaces[index].agent_status` в `workspace_entries` и `walk_children`. `project_tree` продолжает строить `explicit`, `grouped`, `parent_of`, `depth` и focused-потомка, поэтому обход, отступы, сворачивание, порядок linked-worktree и состав worktree-группы не меняются.

### 2. Worktree-группа сохраняет группировку, но не статус соседей

Корень worktree-группы и каждый её linked-worktree остаются отдельными строками с прежним порядком и отступами, но каждая строка показывает собственный статус своего workspace. Статус linked-worktree MUST NOT влиять на строку корня, а статус корня или явного потомка — на строку linked-worktree. Требование `Агрегирование worktree-группы сохраняется` переименовывается и заменяется в той же дельте.

### 3. События, снимок и generation 1 не меняются

Серверный `App::workspace_info` и `ClientShellSnapshot` уже передают собственный статус, а `project_aggregate_status` в `endpoint_agent_state.rs` обновляет статус workspace только по его агентам. Поэтому изменение ограничено клиентской проекцией Spaces; `PROTOCOL_VERSION`, codecs, generation 1, замороженные fixtures и формы методов не затрагиваются. Изменение или закрытие дочернего workspace или linked-worktree отправляет существующие события только для затронутых узлов и не меняет `WorkspaceInfo.agent_status` других workspace.

### 4. Проверка через внешние границы

Поведение строк проверяется через публичную клиентскую проекцию snapshot/input/frame и существующие API/CLI `workspace get/list` и события. Серверные unit-тесты `Workspace::aggregate_state` остаются регрессией собственного объединения панелей и вкладок и не подменяют внешние сценарии.

## Risks / Trade-offs

- [Родитель перестаёт показывать внимание потомков и linked-worktree] → это требуемое поведение; статус каждого workspace остаётся виден в его собственной строке, группировка и порядок worktree-группы сохраняются.
- [Рассинхрон между строкой Spaces и `WorkspaceInfo.agent_status`] → строка использует то же значение снимка, а внешние проверки сверяют `workspace get/list` и frame на одних данных.
- [Свёрнутый узел с сфокусированным потомком] → focused-потомок выводится со своим собственным статусом, промежуточные предки не добавляются, правило сворачивания не меняется.

## Migration Plan

Миграция данных и схем не требуется: поля снимка, API и сессии не меняются. Поведение применяется после обновления клиента; откат затрагивает только проекцию статусов Spaces.
