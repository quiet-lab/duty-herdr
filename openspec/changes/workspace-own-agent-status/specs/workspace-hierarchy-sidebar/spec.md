# Spec Delta

## RENAMED Requirements

- FROM: `### Requirement: Статус агрегируется по всему поддереву`
- TO: `### Requirement: Статус отражает собственных агентов workspace`
- FROM: `### Requirement: Агрегирование worktree-группы сохраняется`
- TO: `### Requirement: Строки worktree-группы показывают собственный статус`

## MODIFIED Requirements

### Requirement: Статус отражает собственных агентов workspace
Отображаемый статус узла SHALL быть собственным статусом workspace — объединением статусов его собственных панелей и вкладок с приоритетом `blocked > done > working > idle > unknown` — и MUST NOT учитывать статусы других workspace, включая явных потомков любого уровня и linked-worktree. Узел без собственного агента SHALL сохранять fallback `unknown`. `WorkspaceInfo.agent_status` в `workspace get/list` и событиях SHALL совпадать с этим собственным статусом.

#### Scenario: Раскрытый узел с заблокированным внуком
- **GIVEN** узел `A` имеет собственный статус `working`, его ребёнок `B` — `done`, а внук `C` — `blocked`
- **WHEN** дерево раскрыто и рисуются строки `A`, `B` и `C`
- **THEN** строка `A` показывает `working`, строка `B` — `done`, строка `C` — `blocked`

#### Scenario: Свёрнутый узел с завершённым глубоким потомком
- **GIVEN** узел `A` имеет собственный статус `working`, а глубокий потомок `C` — `done`
- **WHEN** узел `A` свёрнут и рисуется без потомков
- **THEN** строка `A` показывает `working`, а `C` скрыт

#### Scenario: Неизвестные и работающие потомки
- **GIVEN** узел `A` без собственного агента имеет статус `unknown`, а его потомки — `idle` и `working`
- **WHEN** вычисляется строка `A`
- **THEN** `A` показывает `unknown` и не наследует `working` потомка

#### Scenario: Собственный idle или done при работающем дочернем workspace
- **GIVEN** workspace `A` имеет собственный статус `idle` или `done`, а его дочерний workspace `B` — `working`
- **WHEN** обе строки рисуются в Spaces
- **THEN** `A` показывает собственный `idle` или `done`, `B` — `working`

#### Scenario: Приоритет собственных агентов одного workspace сохраняется
- **GIVEN** в панелях и вкладках одного workspace собственные агенты имеют статусы `working` и `blocked`
- **WHEN** рисуется строка этого workspace
- **THEN** строка показывает `blocked` по существующему приоритету

#### Scenario: Независимые sibling сохраняют свои статусы
- **GIVEN** siblings `B` и `C` одного родителя имеют собственные статусы `blocked` и `working`
- **WHEN** строки `B` и `C` рисуются в Spaces
- **THEN** `B` показывает `blocked`, `C` показывает `working`, и статусы siblings не влияют друг на друга

#### Scenario: Изменение или закрытие потомка не меняет статус родителя
- **GIVEN** workspace `A` имеет собственный статус `idle`, а его дочерний workspace `B` — `working`
- **WHEN** статус `B` меняется на `blocked` или `B` закрывается
- **THEN** `workspace get/list` и строка `A` в Spaces продолжают показывать `idle`, а `A` не получает ложного изменения статуса

### Requirement: Строки worktree-группы показывают собственный статус
Каждая строка корня worktree-группы и её linked-worktree SHALL показывать собственный статус своего workspace; группировка и порядок linked-worktree сохраняются, а статусы других workspace группы MUST NOT влиять на строку. При свёрнутой группе видна только строка корня.

#### Scenario: Заблокирован linked-worktree
- **GIVEN** корень worktree-группы имеет собственный статус `working`, его linked-worktree — `blocked`, а явный потомок — `done`
- **WHEN** группа раскрыта
- **THEN** строки корня, linked-worktree и явного потомка показывают соответственно `working`, `blocked` и `done`, сохраняя группировку и порядок

#### Scenario: Свёрнутая worktree-группа показывает статус корня
- **GIVEN** корень worktree-группы имеет собственный статус `working`, его linked-worktree — `blocked`, а явный потомок — `done`
- **WHEN** группа свёрнута
- **THEN** видна только строка корня со статусом `working`, а скрытые linked-worktree и явный потомок на неё не влияют
