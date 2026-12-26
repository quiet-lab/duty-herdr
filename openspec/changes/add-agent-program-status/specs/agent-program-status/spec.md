# agent-program-status Specification

## ADDED Requirements

### Requirement: Запрос и разбор OSC 7501 (APS-1)
Herdr SHALL отвечать на `OSC 7501;?` строкой `\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth` с тем же завершителем BEL или ST. Herdr SHALL принимать корневой отчёт `OSC 7501;` и отображать `working`/`blocked` как `working`/`blocked`, `idle`/`done`/`error` как `idle`, `clear` как снятие статуса, а известный `app` — как метку агента в публичных `pane get`, `agent get`, `agent list`.

#### Scenario: Ответ на запрос с BEL и ST
- **GIVEN** в реальной панели запущен helper, читающий ответы PTY и записывающий их в файл-отметку
- **WHEN** helper пишет `\x1b]7501;?\x07`, а затем `\x1b]7501;?\x1b\\`
- **THEN** файл-отметка содержит два ответа с точной строкой `\x1b]7501;?:states=idle,working,done,blocked,error:kinds=permission,question,auth`, первый завершён BEL, второй — ST, и состояние панели не изменилось

#### Scenario: Валидные состояния, метка и clear
- **GIVEN** helper пишет `OSC 7501` с валидными отчётами
- **WHEN** helper последовательно отправляет `state=working:app=claude-code`, `state=blocked`, `state=done:app=pi`, `state=error:app=pi` и `state=clear`
- **THEN** `pane get`, `agent get` и `agent list` показывают соответственно `working` с меткой `claude-code`, `blocked`, `idle` с меткой `pi`, `idle` с меткой `pi`, а после `clear` нативный статус снят и состояние следует существующим правилам fallback без устаревшего `agent_status`

### Requirement: Невалидные отчёты OSC 7501 игнорируются (APS-2)
Отчёт `OSC 7501` с отсутствующим или неизвестным `state`, непустым `id`, слишком длинным ключом или `app`, управляющими символами либо payload сверх установленного лимита MUST игнорироваться без изменения состояния и метки агента и MUST NOT мешать применению следующих валидных отчётов.

#### Scenario: Невалидные state и id не меняют состояние
- **GIVEN** панель показывает валидное состояние `working` с меткой `pi`
- **WHEN** helper пишет `OSC 7501` с отсутствующим `state`, `state=bogus` и `state=clear:id=child`
- **THEN** `pane get`, `agent get` и `agent list` продолжают показывать `working` и метку `pi`

#### Scenario: Управляющие символы и превышение лимита не блокируют следующий отчёт
- **GIVEN** панель показывает валидное состояние `blocked`
- **WHEN** helper пишет `OSC 7501` с управляющим символом в payload, `app` длиннее 32 символов, ключом длиннее 16 символов и payload сверх лимита, затем валидный отчёт `state=idle:app=omp`
- **THEN** после невалидных отчётов состояние и метка не меняются, а после последнего валидного отчёта `agent get` и `pane get` показывают `idle` с меткой `omp`

### Requirement: Приоритет и сосуществование с отчётами интеграций (APS-3)
Пока нативный статус активен, он SHALL иметь приоритет над экранным fallback; экранное обнаружение MUST NOT перезаписывать его состояние и метку. Активный нативный статус MUST NOT отменять применение валидных отчётов полного жизненного цикла по правилам `agent-session-authority` и удалять `agent_session`. `clear` и выход процесса SHALL снимать статус и освобождать панель по общим правилам.

#### Scenario: Экранный fallback не перекрывает активный нативный статус
- **GIVEN** helper пишет `OSC 7501;state=blocked:app=pi`, а затем выводит на экран текст, который экранный fallback распознал бы как другое состояние
- **WHEN** события терминала и обнаружения обработаны
- **THEN** `pane get`, `agent get` и `agent list` показывают `blocked` с меткой `pi`, а после `state=clear` панель следует существующему fallback

#### Scenario: Валидный отчёт полного жизненного цикла применяется при активном нативном статусе
- **GIVEN** в панели активен `OSC 7501;state=idle:app=pi` и по правилам `agent-session-authority` передан валидный full-lifecycle session-отчёт
- **WHEN** отчёты доставлены и события обработаны
- **THEN** `pane get`, `agent get` и `agent list` одновременно показывают нативный `idle` и применённую `agent_session`, а нативный статус не удаляет её после установления события

#### Scenario: Clear и выход освобождают панель
- **GIVEN** панель с активным нативным статусом `state=working:app=omp`
- **WHEN** helper пишет `state=clear`, а затем процесс панели завершается
- **THEN** после `clear` нативный статус снят без устаревшего `agent_status`, а после выхода панель освобождена по существующим общим правилам без ложного удержания статуса или имени агента
