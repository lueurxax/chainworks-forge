# P117 · Аудит реализации R9

**Partial / Not Ready.** Код P117 слит с новым main и проходит все поведенческие проверки, ответы API укладываются в файловый предел во всех окнах. Перевести весь контур на API пока нельзя: полные маршруты не доходят до выпуска, поиск при десяти запусках в серии не подтверждён, удалённый интерфейс и сравнение на Muse на этой сборке не проверены.

| Параметр | Результат |
|---|---|
| Проверка | `proposal-implementation-audit`, implementation-readiness, 2026-12-28 |
| Контракт | [P117](117-versioned-forge-api-without-intermediate-files.md), Active, 117 физических строк |
| Сравнение | Ветка `claude/p117-finish`, `4d7f58876`, локальные коммиты без push. Слита с `2cf4a6421` из main. Более поздние коммиты main не входят |
| Область | macOS, SwiftUI, Rust, публичные API, запуск исполнителей, фоновая очередь, PostgreSQL, хранилище объектов и развёртывание |
| Регистрация | [1 583 входа](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/source-manifest.json), SHA-256 `4d9e811b04787d7280e2da11f24057f1849d6cf83a6df77ef167116191b21101` |
| Бинарник | Релизная сборка, SHA-256 `6c96fb685401d6b41423191bcded7d9a8d8bce728bf13ec387cbd2168f51d66e` |
| Overall Conformance | Partial |
| Overall Implementation Readiness | Not Ready |
| Решение | [Приёмочная серия](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/trials.json) завершена с кодом 1: 25 испытаний из 30. [Сводная проверка](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/assessment.json) вернула hold: 12 условий из 20 |

## Основание и выбор проверяющих

**Not reused.** Помощник discover_prior_review не нашёл отдельного ревью предложения. Роли выбраны заново по изменениям и правилам скилла. Из [аудита R8](117-versioned-forge-api-without-intermediate-files_IMPLEMENTATION_AUDIT_R8.md) взяты номера требований и замечаний, оценки пересмотрены по данным этой сборки. Строки, которые опираются на запись R7, помечены в реестре.

Сервис определяет принятые поколения и владельца работы. Для нового запуска промежуточные результаты передаются только через API. Исходники, сборка, внутреннее хранилище и явно опубликованный материал для человека остаются файлами. Файловый режим нужен для старых снимков и контрольного сравнения.

### Пять потоков

1. Оператор запускает поставляемый пресет. Компилятор проверяет привязки и способ обмена до выдачи задания.
2. Агент читает закреплённые входы и публикует согласованный комплект. Повтор после сбоя сохраняет поколение, конфликт не перезаписывает принятое.
3. Оператор открывает «Файлы», выбирает версию и читает её с проверкой прав.
4. После согласования исполнитель получает точную редакцию. При потере ответа о выпуске Forge сверяет результат с независимым получателем.
5. Во время записи оператор применяет retry и approve, затем сервис перезапускается, и команды, версии, поиск и эффекты сверяются.

### Матрица покрытия

Семь отдельных проходов только на чтение выполнены агентами, не писавшими код: пять до серии R8, два после слияния с новым main. Замечания основного аудитора отмечены отдельно. [Сводка проходов](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/reviews.json).

| Роль | Направления и проход | Чего не хватает |
|---|---|---|
| rust_reliability_reviewer | reliability, performance, architecture. Три прохода: перезапуски, границы транзакций, слитый код executor, orchestrator, command_handler, preflight, `executor/record_release.rs`, выпуск и новая модель записи | Неизменённые части пяти крупных файлов. Последнее слияние с `2cf4a6421` отдельным проходом не читалось |
| rust_security_reviewer | security, api-contract. Три прохода: полномочия, переходы, черновики, хранение и правка выходов, восстановление, резервная копия | Может ли агент получить токен Operator без ограничения по запуску, не прослежено |
| observability_rollout_reviewer | observability-rollout. Проход по стенду, гейту и сводной проверке | Генераторов трёх обязательных записей нет |
| macos_ui_reviewer | apple-ui-ux. Основной аудитор: слияние границы чтения и тесты Swift | Удалённый прогон, VoiceOver, локализации |

Близкие роли iOS, Go и продуктовых метрик отклонены: таких поверхностей в контракте нет. chainworks_execution_truth_reviewer отдельно не назначался, владение состоянием проверено в проходах надёжности.

### Проверка безопасности

Независимая проверка обязательна: изменения затрагивают полномочия, хранение и внешние вызовы.

- Пять модулей, которые в R8 остались непрочитанными, прочитаны целиком. Critical и Major в них не найдено.
- Исправлены две находки уровня Minor: SEC-002 и SEC-003. Для обеих сначала написан падающий тест.
- Открыта одна находка уровня Minor, SEC-001: предсказуемые общие временные каталоги без проверки владельца. Она была до слияния.
- Открытых Critical и Major по безопасности нет.
- Открытый вопрос: MCP submit и amend берут идентификаторы этапа и исполнения из тела запроса и связывают вызывающего только с запуском. Есть ли у агента путь к токену Operator без ограничения, не прослежено.

## Соответствие контракту

### Matches

- Оба поставляемых пресета создают запуски в режиме versioned_api, старый план сохраняет свой способ обмена.
- На четырёх архивных API-сценариях, в том числе с аварией и перезапуском, трасса без пропусков показывает ноль обращений за обменом. Тот же наблюдатель видит 1 901 обращение в файловом контроле.
- Перезапуск под нагрузкой, участок выпуска, потеря ответа и адресный повтор P070-R4 прошли с независимым получателем.
- DB1: во всех шести окнах API p95 и p99 обеих команд ниже файлового предела.
- Объём WAL и затраты измерены во всех окнах и укладываются в порог.

### Divergences

- DB2. При десяти запусках проверка поиска в серии не засчитана: за 5,2 с не принят ни один результат.
- Ни один из четырёх полных маршрутов не дошёл до state_12.

### Ambiguities / Evidence Gaps

- Запас DB1 завышен: файловый контроль сам замедлился относительно R8, медиана при десяти запусках выросла с 88 до 241 мс. Причина на чистом main не проверялась.
- Сбой поиска при десяти запусках воспроизводится посторонней нагрузкой в семь ядер внутри той же машины Docker: 0 из 3. Без добавленной нагрузки прошли 20 повторов из 22. [Разбор](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/db2-diagnosis.json).
- Один из этих повторов не закончил работу за 180 с, причина неизвестна.
- Удалённый интерфейс проверен только до слияния с main.

## Реестр подтверждений

Коды указывают первичные источники для строк REQ. Пометка «запись R7» означает, что на этой сборке проверка не повторялась.

| Код | Материалы | Проверка |
|---|---|---|
| F | [Выбор транспорта](../../control-plane/crates/domain/src/run.rs), [шаблон](../../examples/workflows/full-mvp-live.yaml), [второй пресет](../../examples/workflows/workflow.yaml), [пауза](../../control-plane/crates/daemon/src/main.rs), [приём](../../control-plane/crates/engine/src/command_handler.rs), [статус](../../control-plane/crates/engine/src/p117_readback.rs) | frozen-transport, admission, rollback, legacy-transport-recovery |
| B | [загрузка и приём](../../control-plane/crates/db/src/repos/workflow_outputs/proofs.rs), [перенос](../../control-plane/crates/db/src/repos/workflow_outputs/submissions/recovery.rs), [HTTP](../../control-plane/crates/mcp-server/src/server/workflow_proofs.rs), [регистрация](../../control-plane/crates/db/src/repos/human_files/attachments.rs), [тест HTTP](../../control-plane/crates/mcp-server/src/server/workflow_proofs/tests.rs), [Схема PostgreSQL](../../control-plane/crates/db/src/session_store/relational/catalog.json#L1682), [behavior.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/behavior.json) | workflow-output-store, proof-http-boundary, proof-recovery |
| D | [Закрепление заданий](../../control-plane/crates/engine/src/workflow_records.rs), [атомарный приём](../../control-plane/crates/db/src/repos/workflow_outputs.rs), [проверка повтора](../../control-plane/crates/db/src/repos/workflow_outputs/submissions.rs), [MCP](../../control-plane/crates/mcp-server/src/tools/workflow_outputs.rs), [фрагмент](../../control-plane/crates/mcp-server/src/tools/review_context.rs), [токены](../../control-plane/crates/engine/src/executor/review_context_measurements.rs) | versioned-engine, retained-draft-store, retained-draft-executor, mcp-versioned-read-write, review-context-receipts |
| H | [выборка](../../control-plane/crates/db/src/repos/human_files/list.sql), [права и поток](../../control-plane/crates/db/src/repos/human_files.rs), [выдача и отчёты](../../control-plane/crates/graphql-server/src/human_files.rs), [финализатор](../../control-plane/crates/engine/src/workflow_records.rs), [Схема PostgreSQL](../../control-plane/crates/db/src/session_store/relational/catalog.json#L1613) | publication-release, publication-store, human-http-boundary, human-daemon-revocation, postgres-approval |
| U | [Вкладка](../../Chainworks%20Forge/Views/RunsHomeView.swift), [состояния](../../Chainworks%20Forge/Views/P117HumanFilesView.swift), [загрузка](../../Chainworks%20Forge/Support/P117HumanFiles.swift), [запросы](../../Chainworks%20Forge/Support/P031ThinGraphQLReadBoundary.swift), [remote-ui.json, запись R7](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-24-p117-r7/remote-ui.json) | proposal-117-swift на этих исходниках. proposal-117-ui только на прежних |
| M | [Новый запуск](../../control-plane/crates/workflow/src/compiler.rs), [возможности адаптеров](../../control-plane/crates/workflow/src/versioned_admission.rs), [матрица](../../control-plane/crates/workflow/examples/p117_profiles.rs), [тест поставщика](../../control-plane/crates/engine/tests/p117_profile_adapters.rs), [profiles.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/profiles.json) | profile-inventory, profile-adapters, escalation-authority |
| R | [Ограничение времени](../../control-plane/crates/engine/src/release/supervision.rs), [завершение процессов](../../control-plane/crates/engine/src/release/process.rs), [фиксация](../../control-plane/crates/engine/src/executor/record_release.rs), [P113](../../control-plane/crates/engine/src/executor/review_context_receipt.rs), [Git](../../control-plane/crates/engine/src/release/git_recovery.rs), [Connect](../../control-plane/crates/engine/src/release/connect_recovery.rs), [гонка](../../control-plane/crates/engine/tests/support/p117_release_supervision.rs), [receipts.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/receipts.json) | receiver-delivery, release-recovery, mcp-force-reconcile, graphql-force-reconcile |
| G | [Алиасы](../../scripts/test-gate.sh), [драйвер](../../scripts/p117-gate.py), [source-manifest.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/source-manifest.json), [behavior.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/behavior.json), [attempts.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/attempts.json) | состав исходников, предикаты и все попытки запуска |
| O | [Протокол и ограничения](../../scripts/p117_observation.py), [трасса](../../scripts/p117_file_trace.py), [file-trace.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/file-trace.json), [negative-controls.json, запись R7](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-24-p117-r7/negative-controls.json) | непрерывная трасса пяти архивных маршрутов, файловый контроль даёт 1 901 обращение |
| A | [Сценарии](../../scripts/p117_acceptance.py), [Архив](https://github.com/lueurxax/chainworks-forge/blob/1eee5cfc43de4a1b80c54b8acf321847046711c7/docs/evidence/2026-12-08-p117/native-cutover/archive.py), [receipts.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/receipts.json) | архивные наборы и повтор после отказа |
| T | [управляемая доставка](../../scripts/p117_acceptance.py), [registration.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/registration.json), [trials.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/trials.json) | регистрация и все исходы, включая ошибки |
| Q | [Протокол DB1](../../scripts/p117_workload.py), [след команд](../../scripts/p117_load_trace.py), [метка поиска](../../scripts/p117_load_search.py), [windows.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/windows.json), [вывод при одном запуске](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/gate-1-verdict.json), [вывод при десяти](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/gate-10-verdict.json), [costs.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/costs.json), [разбор поиска](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/db2-diagnosis.json) | 12 окон из 12, 480 команд. Диагностические повторы поиска в зачёт не идут |
| S | [Восстановление](../../control-plane/crates/db/src/review_storage/recovery.rs), [объекты](../../control-plane/crates/db/src/review_storage/recovery/proof_files.rs), [архив принятых выходов](../../control-plane/crates/db/src/review_storage/recovery_accepted.rs), [База хранения](../reference/review-storage.md), [behavior.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/behavior.json), [costs.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/costs.json) | proof-recovery и все четыре замера затрат |
| K | [Снимки плана](../../control-plane/crates/workflow/src/compiler/snapshot_cache.rs), [очередь](../../control-plane/crates/db/src/repos/scheduler.rs), [подготовленная публикация](../../control-plane/crates/db/src/repos/workflow_outputs.rs), [тесты кэша](../../control-plane/crates/workflow/src/compiler/snapshot_plan_cache_tests.rs), [Публикация индекса](../../control-plane/crates/db/src/repos/artifacts.rs), [behavior.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/behavior.json) | frozen-plan-cache, scheduler-refresh, declared-file-index, startup-replay |
| V | [Открытие UI](../../Chainworks%20Forge/Views/P117FilesProofSurface.swift), [проверка запроса и ответа](../../control-plane/crates/graphql-server/src/server/tests/human_files/mixed_ui.rs), [remote-ui.json, запись R7](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-24-p117-r7/remote-ui.json) | запросы и планы PostgreSQL при разных объёмах |
| W | [Квитанция и поколение](../../control-plane/crates/db/src/repos/workflow_outputs/submissions/receipt.rs), [диагностика](../../control-plane/crates/engine/src/workflow_records/retry_diagnostics.rs), [конкурирующий автор](../../scripts/p117_trial_peer.py), [разрыв доставки](../../scripts/p117_reply_loss.py), [Привязка попытки](../../control-plane/crates/db/src/repos/runs.rs), [receipts.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/receipts.json) | postgres-receipt, p070-r4-repair, reply-loss |
| X | [калибровка](../../scripts/p117_observer_calibration.py), [observer.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/observer.json) | непрерывная последовательность на локальном Mac. На SMacBook не повторялась |
| Y | [Условия сравнения](../../scripts/p117_study.py), [study.json, запись R7](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-24-p117-r7/study.json) | на этом кандидате сравнение не запускалось |
| Z | [census.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/census.json) | сверка пустого списка активных запусков после отмены |
| I | [Выбор установки](../../control-plane/crates/acp/src/xcode_headless_host.rs), [контракт](../../control-plane/crates/domain/src/xcode_contract.rs), [согласование](../../control-plane/crates/acp/src/xcode_headless_transport.rs), [additional-checks.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-22-p117-pg/additional-checks.json) | согласование протокола с установленной службой Xcode, отдельная проверка предыдущего кандидата |
| C | [Привязка](../../control-plane/crates/engine/src/run_carry_forward/approval.rs), [проверка происхождения](../../control-plane/crates/engine/src/run_carry_forward/inputs.rs), [хранилище](../../control-plane/crates/db/src/repos/run_continuation_approvals.rs), [компилятор](../../control-plane/crates/workflow/src/carry_forward.rs), [регрессии](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/workspace.json) | P039 и P113. Вспомогательные прогоны более ранних изменений |
| N | [Допуск](../../scripts/p117_readiness.py), [отказы](../../scripts/tests/p117_readiness_test.py), [итог проверки](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/assessment.json), [проигрывание данных](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/verify.py) | Проверка всей совокупности с отказом при потере привязки |
| P | [Компилятор профилей](../../control-plane/crates/workflow/src/versioned_admission.rs), [profiles.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/profiles.json), [события, запись R7](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-24-p117-r7/route-index.json) | проверка каждого адаптера на этом кандидате. Исполнения по маршрутам заново не подсчитывались |
| J | [Идентичность модели](../../control-plane/crates/domain/src/provider.rs), [исполнение](../../control-plane/crates/acp/src/adapters/ollama_text.rs), [редактор](../../scripts/p117_study_protocol.py), [проверка снимков](../../control-plane/crates/workflow/tests/p117_admission.rs) | Граница перехода на Muse и область применения прежней модели |
| E | [workspace.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/workspace.json), [reviews.json](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/reviews.json) | сравнение всего Rust workspace с предыдущим слиянием и семь независимых проходов ревью |

## Проверка требований

Всего 65 обязательств. Implemented — 48, Partially Implemented — 15, Not Verifiable — 2. В скобках указаны строки предложения. Для строк без изменений подтверждением служит повторный проход той же группы проверок на этой сборке.

| Требование | Контракт | Оценка | Опора | Результат |
|---|---|---|---|---|
| REQ-001 | Замороженный способ обмена и роль Rust (L3–5,84) | Implemented | F, P | Выбор транспорта закрепляется в плане Rust. Оба штатных источника проверены без подмены YAML. |
| REQ-002 | Ноль попыток файлового обмена (L11–13,42,53) | Partially Implemented | F, O, X | В четырёх архивных API-сценариях с авариями и без них 0 обращений за обменом при непрерывной трассе. Полные поставляемые маршруты трассой не охвачены. |
| REQ-003 | Потоковый приём крупного доказательства (L13) | Implemented | B | Загрузка проверяет источник, допустимые границы, размер и хеш. Обрыв оставляет материал непринятым. |
| REQ-004 | Потоковая выдача по версии и хешу (L13,40) | Implemented | B | GET выбирает поколение. Выпуск каждого проверенного блока связан с полномочиями текущего читателя. |
| REQ-005 | Доступные метаданные в humanFiles (L30) | Implemented | H | Запрос к humanFiles ограничен публикациями для данного получателя и конкретного запуска. |
| REQ-006 | Неизменяемый материал и упорядоченные части в humanFile (L30) | Implemented | H | humanFile возвращает выбранный текст или упорядоченные компоненты с закреплённой версией. Проверена пустая строка. |
| REQ-007 | Доступ к потоку закреплённого компонента (L30,32) | Implemented | H, B | Канонический номер, компоненты и право чтения привязаны к публикации. После чтения выполняется повторная проверка. |
| REQ-008 | Публикация при запросе согласования (L13,32) | Implemented | H, C | Вопрос и материал входящего согласования фиксируются для одной версии и попытки. |
| REQ-009 | Явное предъявление вложения человеку (L32) | Implemented | B, H | Операция предъявления связывает версию вложения, источник и адресата внутри транзакции. |
| REQ-010 | Публикация итогового результата (L32) | Implemented | H | У итогового материала есть собственное основание и момент предъявления. |
| REQ-011 | Идемпотентность публикации (L32) | Implemented | H, B | Идентичный повтор возвращает прежнюю запись, расхождение по материалу отклоняется. |
| REQ-012 | Общие байты с независимыми правами (L32) | Implemented | H, B | Даже при общих байтах полномочия проверяются для конкретной публикации. |
| REQ-013 | Список без обхода дерева, истории и тел (L34) | Implemented | H, V | В обеих выборках на 100 и 1 000 машинных выходов видны два материала за три посещения индекса. |
| REQ-014 | Загрузка при открытии вкладки «Файлы» (L34) | Implemented | U | Обзор не загружает тело. Выбор раздела инициирует запрос списка. |
| REQ-015 | Общий просмотр для списка и старого решения (L34) | Implemented | U, H | Общая точка просмотра закрепляет версию. Устаревший ответ не переносит содержимое между запусками. |
| REQ-016 | Отдельная выборка отчётов и совместимость (L34) | Implemented | U, H | reportMetadata запрашивается отдельно. Пустой ответ, ошибка и прежний формат различаются. |
| REQ-017 | Трасса UI и чтения на смешанном запуске (L36) | Partially Implemented | H, V, U | Запрос и чтение проверены на SMacBook в R7. После слияния с main удалённый прогон не повторялся, машина недоступна. |
| REQ-018 | Закрепление входов для конкретной попытки (L40) | Implemented | D | Каждая попытка хранит полномочия, конкретные входы и переход. Повтор сохраняет фиксированный выбор. |
| REQ-019 | Схема, значение, хеш и происхождение в ответе (L40) | Implemented | D, B | Версия возвращается с проверенными хешем, схемой и происхождением. |
| REQ-020 | Один пункт и точный фрагмент основания (L40) | Implemented | D | Чтение review_evidence.read.v1 ограничено источником, версией и диапазоном. |
| REQ-021 | Поиск по истории для агента (L40) | Implemented | D, Q | В основной отдельной проверке по одному запуску прочитаны 12 разрешённых результатов поколения 2. Свойство поиска при конкуренции оценено отдельно в REQ-055. |
| REQ-022 | Допустимые выходы, база и ключ (L41,43) | Implemented | D | Хранилище проверяет имена выходов, базовое поколение и ключ команды. |
| REQ-023 | Восстановление черновика после перезапуска (L41) | Implemented | D, B | Сохранённый приватный пакет переходит только к следующему законному исполнителю задачи. |
| REQ-024 | Проверка и атомарный приём комплекта (L41) | Implemented | D, B | Перед приёмом транзакция проверяет схему каждого элемента и полноту комплекта. |
| REQ-025 | Одна версия на операцию чтения (L41–42) | Implemented | D | Связанное чтение выдаёт данные одной версии. Несогласованное происхождение отклоняется. |
| REQ-026 | Исходные ID и байты при повторе (L41,49) | Implemented | D, W | Повтор возвращает квитанцию и материал с теми же идентификаторами и привязкой к исполнителю. |
| REQ-027 | Конфликт тела или устаревшей базы (L41) | Implemented | D | Замена тела или базовой версии не меняет опубликованные данные. |
| REQ-028 | Защита актуального перечня замечаний при смене прохода (L41) | Implemented | D | Контроль актуального списка не допускает устаревшую основу предыдущего прохода. |
| REQ-029 | Агенты, адаптеры и программы используют разрешённые операции (L42,51) | Partially Implemented | M, D, Y, P, J | Для 25 профилей пройдены отказ и повтор через настоящие адаптеры. Неполнота запусков по привязкам остаётся. |
| REQ-030 | Чтение полей, exists, контекст и возобновление (L42) | Implemented | F, D | Решение основывается на принятой версии. Файл с прежним именем не открывает переход. |
| REQ-031 | Явная остановка при недоступности обязательного входа (L40,42,86) | Implemented | D, F, C | При отсутствии требуемого входа исполнение зависимой работы останавливается. |
| REQ-032 | Проверка значений и потоков доказательств (L42) | Implemented | B, D | Сверены дескриптор и восстановленные байты, включая сценарий физической потери хранилища. |
| REQ-033 | Версии, переходы, результаты и остановка в отчёте и API (L43) | Implemented | F, D, A | Оба интерфейса разделяют объявленный режим, зафиксированные поколения и фактическое состояние развёртывания. |
| REQ-034 | Время, токены и повторные вызовы (L43) | Partially Implemented | D, M, Y, J, N | Вызовы, токены и время ошибок учитываются. Без полных маршрутов и сравнения на Muse стоимость целиком не сопоставлена. |
| REQ-035 | Однократный учёт решения и исправления (L43) | Implemented | D, H, C | Уникальность публикации и журнал решения препятствуют повторному учёту команды. |
| REQ-036 | Проверка прав на запуск, источник и чтение по хешу (L43) | Implemented | H, B | Смена политики, отзыв, чужой запуск и хеш проверены независимо от факта наличия байтов. |
| REQ-037 | Парный full-mvp-live от идеи до state_12 (L47) | Partially Implemented | T, R, I, A | До state_12 не дошёл ни один из четырёх запусков поставляемого workflow. Точки остановки те же, что в R8. |
| REQ-038 | Родители, байты, согласование и квитанции в паре (L49) | Partially Implemented | T, R | На контролируемом участке совпали основания, результаты, версии и получатель. Не получены полные пары от исходной идеи. |
| REQ-039 | Матрица привязок профилей и подтверждение маршрутов (L51,84) | Partially Implemented | M, T, P | Адаптеры всех профилей проверены на этом кандидате. Источника записей routes.json нет, полная матрица привязок не подтверждена. |
| REQ-040 | Непрерывное наблюдение за процессами и две отрицательные пробы (L53,57) | Partially Implemented | O, X, N | Калибровка непрерывна, файловый контроль виден в трассе. Наблюдение ещё не применено к полным маршрутам. |
| REQ-041 | E1. Ноль обменов и проба со старым файлом (L57) | Partially Implemented | O, X, D | Ноль обращений показан на архивных маршрутах. Проба со старым файлом на полном маршруте под этой трассой не проводилась. |
| REQ-042 | E2. Адресный повтор, ожидание и конкурирующая запись (L58) | Partially Implemented | A, W, D, T, O | Повтор P070-R4 и отказ конкуренту прошли, условие E2 сводной проверки выполнено. Трасса этого сценария не снималась. |
| REQ-043 | E3. Два момента аварии и единственный переход (L59) | Partially Implemented | A, W, T, O | Аварии и потеря ответа прошли для P070-R14 и P106-R5, условие E3 выполнено. Полный путь не проверен. |
| REQ-044 | E4. Согласованная версия и единственное действие (L60) | Partially Implemented | T, R | Квитанция независимого получателя подтверждена для участка выпуска. В четырёх полных маршрутах эффект не достигнут. |
| REQ-045 | Удержание неподтверждённого эффекта (L60) | Implemented | R | Результат с неясным статусом остаётся на сверке без повторной отправки. |
| REQ-046 | Git. Закрепление получателя и атомарная сверка (L62) | Implemented | R | Git закрепляет адрес назначения, ref и основание решения. Сверка публикует запись атомарно. |
| REQ-047 | Git. Потеря ответа, второй рестарт и замена получателя (L62) | Implemented | R, T | Подмена адреса отклоняется даже при том же ref. Повтор после второго рестарта сохраняет исходную квитанцию. |
| REQ-048 | Слепое сравнение качества и отдельный отказ P106-R4 (L64) | Not Verifiable | Y, A, J | На этом кандидате сравнение не запускалось. Попытки R7 относятся к другой сборке. |
| REQ-049 | Время API против обоих контролей (L64) | Not Verifiable | Y, J | Данных о времени на этом кандидате нет. |
| REQ-050 | Нагрузка при одном и десяти запусках, до 20 агентов (L68,76) | Implemented | Q | Сняты все 12 окон: 480 команд, 528 публикаций, до 20 одновременных агентов на старте нагрузки. |
| REQ-051 | DB1. p95 ответа меньше 2 с, нет ошибок (L72) | Implemented | Q | p95 обоих ответов ниже 2 с во всех окнах. Ошибок, таймаутов и команд без проверенного итога нет. |
| REQ-052 | DB1. Сравнение p95 и p99 с файловым пределом (L72,76) | Implemented | Q, T | Условие выполнено во всех шести окнах API. Наихудшее значение p99 при десяти запусках 182 мс при пределе 514 мс. Файловый контроль медленнее, чем в R8, поэтому запас завышен. |
| REQ-053 | Отправка, ответ, очередь и исход каждой команды (L78) | Implemented | Q | Для каждой из 480 команд связаны отправка, ответ, очередь, запись в журнале и последующий эффект. |
| REQ-054 | DB2. Пиковое расстояние WAL до redo в PostgreSQL (L73) | Implemented | Q | Наибольшее расстояние WAL до redo 34,1 МиБ при пороге 128 МиБ, измерено во всех окнах обоих режимов. |
| REQ-055 | DB2. Очередь и поиск за 30 с под записью (L73) | Partially Implemented | Q, D | При одном запуске версия видна через 3 149 мс, команды отвечены. При десяти запусках в серии до крайнего срока не принят ни один результат, проверка не засчитана. |
| REQ-056 | WAL PostgreSQL и мёртвые строки до и после vacuum (L23,73) | Implemented | S, Q | Все четыре замера WAL и мёртвых строк до и после VACUUM сняты. Условие storage_costs выполнено. |
| REQ-057 | DB3. Перезапуск под нагрузкой, версии и квитанции (L74) | Implemented | Q, R, T | Перезапуск под нагрузкой прошёл 13 проверок из 13 с восемью повторными командами. |
| REQ-058 | DB3. Восстановление копии и затраты на целевой машине (L23,74) | Implemented | S, Q | Группы восстановления прошли, затраты сняты на целевом Mac в четырёх окнах. |
| REQ-059 | Проверка привязок профилей до запуска (L84) | Implemented | F, M, K | Проверяются входы, выходы, условия и повторы. Тест нового редактора не принимает прежнюю модель или чужой хеш. |
| REQ-060 | Совместимость старых снимков (L84) | Implemented | F, C, J | Исторические снимки сохраняют договор, включая отсутствие нового поля. Старая модель допустима только при совпадении сохранённой версии. |
| REQ-061 | Приостановка приёма новых запусков (L84) | Implemented | F | Пауза блокирует оба новых пресета. Старые и ранее принятые данные сохраняют способ чтения. |
| REQ-062 | Окончание перехода и отсутствие активного файлового обмена (L86) | Partially Implemented | F, M, Z, N | Активных прежних запусков нет, оба пресета по умолчанию используют API. Полные маршруты не подтверждены. |
| REQ-063 | Проверяемость условий и исполненные группы (L51,84–86) | Implemented | G, N | Прошли 50 поведенческих проверок и релизная сборка. Все 103 предиката связаны с исполненными тестами. |
| REQ-064 | Единый допуск поведения, E1–E4 и DB1–DB3 (L47–86) | Partially Implemented | G, A, T, Q, X, Y, Z, N | Сводная проверка подтверждает 12 условий из 20 и держит переход закрытым. |
| REQ-065 | P070-R4. Девять пунктов при запрете старого пути (L82) | Implemented | A, O | В адресном повторе все девять ID учтены по одному разу. Старые пути запрещены, внешнее ожидание P070-OBSROLL-R4-003 сохранено. |

## Замечания и условия закрытия

### Открытые, блокируют переход

| ID | Проверяющий, уровень, уверенность | Факты | Влияние и условие закрытия |
|---|---|---|---|
| REL-002 | rust_reliability_reviewer · Major · High | REQ-037, 038, 042–044, 062. P070-R14 и P070-R4 остановлены на этапе 7: `persistent_identity_unavailable`, доверенного владельца журнала Xcode нет. P106-R4 заблокирован на этапе 5. Для P106-R5 в архиве нет следующей правки. Внешних действий ноль | Неизвестно, совпадёт ли итог полного маршрута с выбранной версией. Нужна отдельная учётная запись macOS с подтверждённым доступом Xcode и зарегистрированные ответы продолжения. Дойти до state_12 в сопоставимых режимах |
| OPS-002 · сужено | rust_reliability_reviewer · Major · High | REQ-055, 064. DB1 закрыт. Проверка поиска при десяти запусках в серии не засчитана. [Разбор](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/db2-diagnosis.json) показывает зависимость от посторонней нагрузки на машине Docker | DB2 не выполнен. Повторить серию целиком на машине, где в Docker не идут чужие тесты, и записывать загрузку контейнеров на всём её протяжении |
| OPS-006 | api_contract_reviewer · Major · High | REQ-029, 039, 064. Профили и адаптеры проверены, записи routes.json нет, её нечем создать | Ошибка на отдельном переходе может отключить целый профиль. Нужен драйвер маршрутов для штатных путей, отказов, ручных решений и исчерпания повторов |
| OPS-001 · сужено | observability_rollout_reviewer · Major · High | REQ-002, 040–043, 064. Калибровка непрерывна, архивные маршруты чисты. Записи traces.json для полного набора нет | Скрытый обмен на непройденных участках не исключён. Снять ту же трассу для E1–E4 и каждого маршрута с нулевым обменом |
| OPS-003 | rust_reliability_reviewer · Major · High | REQ-034, 048, 049. На этой сборке сравнение на Muse не запускалось | Качество и выигрыш времени не доказаны. Провести все 16 ветвей на сборке, которая пойдёт в main |
| READY-002 | Основной аудитор · Major · High | REQ-017, 064. Выполнены 12 условий из 20. Нет routes.json, traces.json, stock-runs.json, данных исследования и удалённого интерфейса | Допуска нет. Перед слиянием в main нужно принять новые коммиты, повторить гейт и пройти proposal-117-ui на SMacBook с теми же исходниками |

### Открытые, не блокируют сами по себе

| ID | Уровень | Факты | Происхождение |
|---|---|---|---|
| REL-010 | Minor | Файловый режим: шаг выпуска, потерявший аренду эффекта, остаётся running до перезапуска демона, затем явно останавливается | P117 |
| REL-008 | Minor | Запись сессии, откатившаяся по сроку, завершает задание ошибкой вместо возврата в очередь | До слияния |
| REL-011 | Minor, станет Major при включении ремонта P114 | Черновик с неизвестным исходом отправки остаётся на удержании, действия оператора для снятия нет | main |
| SEC-001 | Minor | Предсказуемые общие временные каталоги без проверки владельца | До слияния |
| REL-015 | Minor | Неудачный commit или archive завершает выпуск этого запуска. Замысел неизвестен | main |
| REL-012, REL-013, REL-014 | Major | Истёкший или неотправленный эффект выпуска остаётся на удержании, сверка читает 100 самых старых строк. Ничего лишнего наружу не уходит | main. Исправления в [PR 10](https://github.com/lueurxax/chainworks-forge/pull/10), в эту ветку не входят |
| REL-018 | Minor | Если база не ответила на проверку доступа за 2 с, сервис записывает «доступ запрещён» и окончательно проваливает задание. Запуск стоит до ручного повтора. Лишнего доступа это не даёт | main |
| REL-019 | Не оценён | COMMIT без ответа дольше 2 с закрывает всю запись процесса. Примерно через 40 с демон завершается и рассчитывает на перезапуск через launchd. Так задумано в main, сам перезапуск здесь не проверялся | main |
| REL-020 | Не оценён | Один диагностический повтор из 22 без добавленных помех не закончил публикации за 180 с. База при этом отвечала, фоновая копия писалась. Журнала нет, повторить не удалось | Не установлено |
| PERF-001 | Не оценён | Команды в файловом режиме стали медленнее в 2–3 раза по медиане, растёт ожидание блокировок. Файловый режим остаётся для старых снимков и контроля | Совпадает со слиянием новой модели записи, на чистом main не измерялось |
| OPS-007 | Minor | Гейт судит о наборах Python только по коду выхода. Порог DB2 сравнивается с расстоянием до redo, объём WAL публикуется рядом | P117 |

### Закрыты в этом проходе

| ID | Что было | Подтверждение |
|---|---|---|
| OPS-002, часть DB1 | API превышал файловый предел в четырёх окнах из шести | В этой серии превышений нет. Оговорка о медленном контроле дана выше |
| SEC-002 | Minor. Небольшой обычный результат с теми же байтами, что у прежнего ревью, не сохранял свою копию и позже читался как повреждённый | Падающий тест, затем исправление |
| SEC-003 | Minor. Правки JSON могли наращивать вложенность сверх того, что сервис способен прочитать | Падающий тест, затем исправление |
| REL-016 | Minor. Приём через MCP во время COMMIT другого запуска отклонялся как неизвестный исход | Тест с барьером, затем исправление |
| REL-017 | Minor. При остановке могли начаться отложенные перестроения | Исправлено |
| Стенд | Тест stdio не читал журнал демона и зависал, когда заполнялся канал | Исправлен тест, 9 из 9 проходят под нагрузкой |

### Изменённые проверки

Числовые пороги контракта не менялись. Изменения самого стенда, которые влияют на сопоставимость с прежними сериями:

- Испытания идут на релизной сборке, числа прежних протоколов с ней не сравниваются.
- Калибровка больше не требует начинать счёт событий с нуля и не судит события до контрольной отметки.
- DB3 зависит только от пары API, чьи хранилища использует. Сбой файлового контроля его не отменяет.
- Готовый порт PostgreSQL ожидается до 30 с, потому что переадресация Docker открывается с задержкой.
- Проверка поиска ждёт подтверждённую команду в очереди до 5,2 с. В R8 момент задавался часами. Этот протокол впервые применён в этой серии.
- Пять предикатов P114 называют три объединённых теста, предикат ёмкости планировщика перенесён в матрицу P061.

## Residual Scope / Follow-up Ownership

| Обязательство | Владелец и статус | Основание |
|---|---|---|
| REL-002, OPS-001, OPS-002, OPS-003, OPS-006, READY-002 | P117. Блокируют | Передача в другие предложения не согласована |
| REL-011 | P114. Не блокирует | Относится к отдельно включаемому ремонту черновиков |
| Учётная запись macOS с доступом Xcode | Владелец машины | Автоматически не включается, проверка полномочий не ослабляется |
| Удалённый интерфейс | P117, ждёт SMacBook | Локальный запуск UI запрещён правилами репозитория |
| REL-012, REL-013, REL-014 | main, PR 10 | Те же дефекты есть в main без P117 |
| Новые коммиты main | P117 | После их слияния текущие измерения перестанут подтверждать сборку |

## Оценка по направлениям

| Область | Соответствие | Готовность | Основной риск | Уверенность |
|---|---|---|---|---|
| Владение состоянием и архитектура | Partial | Not Ready | Неполный штатный маршрут | High |
| API и схемы | Partial | Not Ready | Непроверенные привязки | High |
| Восстановление | Partial | Not Ready | Участок выпуска не подтверждает весь путь | High |
| Быстродействие и стоимость | Partial | Not Ready | Поиск при десяти запусках чувствителен к загрузке машины, файловый контроль замедлился | Medium |
| SwiftUI macOS | Partial | Not Ready | Удалённый прогон на прежних исходниках | Medium |
| Границы безопасности | Проверены в заявленной области | Открытых Critical и Major нет | Не прослежен токен Operator без ограничения | Medium |
| Наблюдаемость и переход | Partial | Not Ready | Нет источников трёх обязательных записей | High |

## Журнал и проверка готовности

- **Поведение.** `proposal-117` прошёл 50 проверок и релизную сборку, 296 тестов Rust и 90 Python, 103 предиката из 103. Код гейта 1 из-за пяти испытаний.
- **Попытки.** Это единственная серия на этих исходниках. До неё с 25 декабря записано 11 серий и прерванных попыток. [Полный список](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/attempts.json).
- **Весь Rust workspace.** На слитом дереве после отдельных повторов прошли 3 952 теста, упали 390. Новых падений относительно предыдущего слияния (3 950 и 401) нет. Первый прогон дал 3 821 и 467: мешали чужая нагрузка и моя ошибка с путём TMPDIR. Чистый main `2cf4a6421` не прогонялся. Зелёной полной регрессии нет. [Числа](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/workspace.json).
- **Swift.** `proposal-117-swift` прошёл 25 тестов из 25 на этих же исходниках. Общий Swift full не запускался.
- **Интерфейс.** Состояния загрузки, пустого списка, сбоя и потери доступа покрыты тестами Swift. VoiceOver, локализации и физическое отключение сети не проверялись.
- **Права и приватность.** Файлы прав приложения не менялись. P117 добавляет схему ссылок `chainworks`: обработчик только открывает вкладки и чтение материала, доступ проверяет сервер. Поиск токенов и ключей в пакете ничего не нашёл.
- **Пакет.** [Проверка](https://github.com/lueurxax/chainworks-forge/blob/b6816c14402fa4f438c3844169d972333b92c9d0/docs/evidence/2026-12-27-p117-r9/verify.py) пересчитывает перцентили и выводы. Одиннадцать контрольных подмен отклонены.
- **Активные запуски.** В рабочем демоне их нет: 39 отменены, 11 завершены.

## Решение

Сохранить предложение активным. Порядок следующих шагов:

1. Повторить всю серию на машине без чужой нагрузки в Docker как отдельную, явно учтённую попытку.
2. Пройти proposal-117-ui и полные маршруты на SMacBook под отдельной учётной записью с доступом Xcode.
3. Сделать источники routes.json, traces.json и stock-runs.json.
4. Провести сравнение на Muse на той же сборке и повторить сводную проверку.
5. Перед слиянием принять новые коммиты main и повторить гейт на итоговых исходниках.

До положительного результата переводить P117 в Implemented и разрешать общий переход нельзя.
