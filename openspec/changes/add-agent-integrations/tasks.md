# Tasks

## 1. Версия, статус и идемпотентная установка OpenCode

- [ ] 1.1 До реализации добавить внешние CLI/API-сценарии AIR-1 в изолированных `HOME`/`XDG_CONFIG_HOME`/`XDG_STATE_HOME`: подготовить установку v13 с маркерами v13 и другими установленными целями, проверить `herdr integration status`/`integration.list` (`outdated`), выполнить `herdr integration install opencode` (`current` с новой версией), повторить установку и проверить отсутствие дублей в `tui.jsonc`/`tui.json`/`cli.json` и неизменность версий и состояний Pi, OMP, Claude и остальных целей; до реализации сценарии должны падать по ожиданию новой версии и `outdated`.
- [ ] 1.2 До реализации добавить или дополнить внешние сценарии AIR-2: сохранение чужих плагинов, опций и JSONC в `tui.jsonc`/`tui.json`/`cli.json`, отложенная регистрация при `tui.json`/`kv.json`, удаление только записей и файлов Herdr, ошибки конфигурации (невалидный JSON, не-массив плагинов, жёсткая ссылка, отсутствующий каталог) без изменения байтов файлов; проверить неизменность 17 целей `IntegrationTarget`, трёх значений `IntegrationState`, CLI-целей, замороженных method shapes generation 1 и схемы API.
- [ ] 1.3 Реализовать согласованный подъём `OPENCODE_INTEGRATION_VERSION` с 13 до 14 и маркеров `HERDR_INTEGRATION_VERSION` во всех трёх OpenCode-ассетах (`herdr-agent-state.js`, `herdr-tui-session.js`, `tui.js`); расширить проверку версий на все три OpenCode-ассета и прогнать сценарии 1.1–1.2 и существующие проверки установки, версий и удаления.

## 2. V2 TUI OpenCode 2.2.0

- [ ] 2.1 До реализации добавить или сверить внешние fake-socket asset-проверки AIR-3 через Bun-двойник `node:net` и публичную точку входа плагинов: `pane.report_agent_session` выбранной корневой сессии с `session_start_source=select`, `pane.report_agent` для `idle`/`working`/`blocked` с возрастающим `seq`, идемпотентность повтора выбора и retry, отсутствие замены корневой сессии дочерней, отсутствие отчётов без плагина или сессии; проверить, что существующие V1 asset-тесты остаются зелёными.
- [ ] 2.2 Сохранить установленную раскладку и логику V2 TUI OpenCode 2.2.0 без переписывания загрузчика; изменять только маркер версии и, при выявленном расхождении с AIR-3, минимальный участок ассета; прогнать asset-тесты и проверку установленных файлов/регистраций.

## 3. Server plugin локального lifecycle

- [ ] 3.1 До реализации добавить внешние fake-socket проверки AIR-4 для `opencode run` и `opencode mini --standalone`: session-отчёт `pane.report_agent_session` с `source=herdr:opencode`, `agent=opencode`, `agent_session_id` и распознанным `session_start_source` до или вместе с первым state-отчётом, возрастающий `seq` у состояний, идемпотентность повтора, отсутствие отчётов и сохранение fallback без плагина или сессии; проверить, что `serve`, `web`, `attach` и TUI не попадают под локальный lifecycle.
- [ ] 3.2 Реализовать минимальное изменение server plugin: передавать `session_start_source=startup` в `reportSession` и сообщать сессию локального lifecycle при первом известном `sessionID` до первого state-отчёта, сохраняя защиту дочерних сессий и отказ от замены корневой сессии TUI; прогнать asset-тесты и fake-socket сценарии.

## 4. Live smoke OpenCode 2.2.0 и полный прогон

- [ ] 4.1 После реализации и готовности `add-agent-session-authority` и `add-agent-program-status` выполнить live smoke OpenCode 2.2.0 в disposable named session с изолированными `HOME`/`XDG`: V2 TUI на выбранной корневой сессии (`select`/`idle`) проверить через `pane get`, `agent get` и `agent explain --json`, а `mini --standalone`/`run` — на доступном публичном событии сессии; подтвердить fallback без плагина или сессии. Использовать полный путь к бинарю без PATH shim и executable override; model turns не выполнять, переходы `working`/`blocked` через turn вынести в отдельно разрешённый будущий smoke с фиксацией условия.
- [ ] 4.2 Подтвердить совместимость V1 существующими внешними asset-тестами V1 server hooks и TUI и существующими тестами install/status/uninstall; недоступный живой V1 probe не запускать.
- [ ] 4.3 Выполнить профильные проверки на изменённых входах: CLI/API интеграций, `just integration-assets-test`, тесты версий, установки и удаления; проверить неизменность 17 целей, `IntegrationState`, схемы API, замороженных method shapes и generation 1, `PROTOCOL_VERSION`, wire tags и JSON fixtures; затем один полный `just check` на итоговых входах и разбор непокрытых участков и мёртвого кода в отчёте реализации. Без правок `docs/next`, release и установки Herdr.
