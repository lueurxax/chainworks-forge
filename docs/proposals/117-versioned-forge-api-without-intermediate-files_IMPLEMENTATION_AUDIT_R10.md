# P117 · Аудит реализации R10

**Partial / Not Ready.** После удаления файлового режима и поиска по папкам (`647772995`, `f7f43090e`, `c14ae6810`), стабилизации `work/pr21-p117` (`613d1b527`, `2626fc511`, `b5b144e77`) и полного прогона на свободном хосте гейт P117 прошёл **56/56** поведенческих проверок, **DB1, DB2 (включая `db2_marked_search` на 1 и 10 запусках), DB3, E1_calibration, E2, E3, E4_receiver, adapters, behavior, candidate, presets и storage_costs**. Сводная проверка `readiness.json` вернула **12/20 passed, 8/20 failed (`hold`)**: переход остаётся закрыт из-за `REL-002` (`xcode_mcp_broker_disabled` / `persistent_identity_unavailable` на `state_7+`), неполных `stock-p106-*`, находок `[['unclassified', 'lookup', '.git']]` в `traces.json`, неполной первичной доставки `blind_study` (5/6, `p070-r14 regenerate` исчерпал бюджет 5 ходов при 4/4 успешных `api` с оценками `F`), отсутствия генераторов `census.json` / `stock-runs.json` и недоступного `test@SMacBook.local` для `proposal-117-ui`.

| Параметр | Результат |
|---|---|
| Проверка | `proposal-implementation-audit`, implementation-readiness, `2027-01-02T16:29:23Z` |
| Предложение | [117-versioned-forge-api-without-intermediate-files.md](117-versioned-forge-api-without-intermediate-files.md), Active, 119 физических строк (не менялось в фазах 1–4) |
| Корень | `.chainworks/pr-worktrees/pr21-p117` (ветка `work/pr21-p117`, без push/merge) |
| Git SHA | `b5b144e77e92565c50d73ce8631446b69166d888` (поверх `c14ae6810` / `origin/claude/p117-finish` `288defe64`; `origin/main` без изменений на `12f722af5`) |
| Working Tree | clean до записи R10 (`changes-after-r9.md` и этот файл не входят в `source_manifest()`) |
| Область | macOS, SwiftUI, Rust, публичные GraphQL/MCP API, ACP-адаптеры, фоновая очередь, PostgreSQL, хранилище объектов, P117 harness |
| Gate dir | `/private/tmp/chainworks-p117-gate/p117-20270102T142134Z-ffc6d04d` |
| Evidence dir | `/Users/user/.gemini/antigravity/brain/d89fa91c-199d-442e-bd70-d5bbfd8d7767/scratch/p117-r10-evidence` |
| `source_sha256` | `a9019f4f9b74437f28595d07c9c3f93409d62e679bdf59e0632f8f5831b01e7a` (`source == native == final`) |
| `daemon_binary_sha256` | `83cfb499d8f70556a47af70edd42d08e81358063342e252ab651da48f3444ca6` (релизная сборка, 416.1 с) |
| `registration_sha256` | `12e9c08156db54fda941c69e9397106ee448b4c4dc2d2815658017c4a8e8921f` |
| Overall Conformance | **Partial** (49 Implemented, 16 Partially Implemented, 0 Missing, 0 Not Verifiable) |
| Overall Readiness | **Not Ready** (`full_cutover_status: hold`, 12/20 условий `readiness.json`) |
| Audit Confidence | **High** (все метрики пересчитаны из первичных JSON и логов; невыполненные проверки отмечены явно) |

## Состав изменений с R9

Относительно R9 (`4d7f58876`) на ветке `work/pr21-p117` зафиксированы семь коммитов поверх `origin/claude/p117-finish` (`288defe64`):

1. `1eb083fe6` — проверка старта БД (`crates/db/src/session_store/backup/native/retries.rs`) расширена на все виды повторов этапа (обычный этап, повторный, с инструкцией оператора, перехват просроченной аренды, автоповтор после сброса квоты).
2. `647772995` — необратимое удаление файлового транспортного режима (решение владельца от 2027-01-01): новые запуски всегда фиксируют `artifact_transport: versioned_api`, старые файловые снимки остаются читаемыми, но возобновление (`RetryStage`, `RetryRun`, `ApproveStage`, `ResolveApproval`, `invoke_agent` в очереди) отклоняется с `file_transport_removed`.
3. `f7f43090e` — удаление поиска результатов по папкам и переопределений (`legacy_discovery_override_create`). Старые таблицы принципалов продолжают загружаться через `REMOVED_TOOLS` в `crates/auth/src/lib.rs:345,353`, не выдавая прав (`is_tool_allowed == false`, 75 вариантов в `tool_capability_table!`).
4. `c14ae6810` — тест `operator_action_routing.rs:132` обновлён под 7 оставшихся операторских действий.
5. `613d1b527` — стабилизация Rust по находкам верификатора и прогона workspace: непустая проверка `retry_instruction_binding_id` / `legacy_discovery_override_id` и `caller_principal_class == "System"` в `retries.rs`; добавлен кейс `ResolveApproval` в `old_file_runs.rs`; исправлена регрессия P057 degraded settlement в `executor.rs` и `workflow_records.rs`; фикстура `proposal_039_mcp.rs` переведена на `workflow_outputs`.
6. `2626fc511` — передача `TEST_RUNNER_CHAINWORKS_TEST_SOURCE_ROOT` в `scripts/test-gate.sh` и чтение `CHAINWORKS_TEST_SOURCE_ROOT` в `CodexModelVariantTruthTests.swift` и `ProjectRootPolicyTests.swift` (устраняет зависание macOS TCC при обращении к `~/Documents`).
7. `b5b144e77` — фикстура `scripts/p117/history/native-cutover/release_suffix.py` переведена на `SETUP_APPROVAL = 'state_6_implementation_approval'` с `presentation_contract: immutable_v1`, четырьмя обязательными `inputs` и `approval_request` (без ослабления `human_presentations.rs`).

Дополнительно подтверждено:
- Оба исправления ревью Codex для PR #21 из `0ca5945d8` полностью сохранены (`git diff 0ca5945d8..c14ae6810` пуст для `Chainworks Forge/ContentView.swift`, `Views/RunsHomeView.swift`, `Views/P117HumanFilesView.swift`, `Support/P031ThinGraphQLReadBoundary.swift`).
- 5 несохранённых скриптов очистки кэша в `~/.codex/worktrees/p117-finish/Chainworks Forge` (`cargo-cache-env.sh`, `clean-build-caches.sh`, `maybe-clean-build-caches.sh`, `cache-lifecycle-test.sh`, `with-build-scratch`) осознанно оставлены вне PR #21: все guardrails и cache-lifecycle тесты проходят без них.
- Добавление этого отчёта и правка `changes-after-r9.md` не влияют на `source_manifest()` (`scripts/p117_evidence.py:33-41`), который включает только сам файл предложения `117-versioned-forge-api-without-intermediate-files.md` и 10 каталогов исходников/скриптов.

## Оценка по направлениям (Lens Scorecard)

| Направление | Оценка | Главный риск | Уверенность |
|---|---|---|---|
| Conformance (`REQ-*`) | Partial | 16/65 `Partially Implemented` (в основном `REL-002`, `stock-*`, `.git` lookup в `E1`, `remote_ui`, 5/6 в `blind_study`) | High |
| Architecture | Acceptable | `main.rs:729-730` маскирует любую ошибку `owner_marker` под `persistent_identity_unavailable`; `production_root()` привязан к глобальному UID | High |
| Product | At Risk | Удаление файлового режима завершено корректно, но `p070-r14 regenerate` исчерпал бюджет 5 ходов, а полные `stock-*` маршруты не доходят до `state_12` | High |
| UI (macOS) | Acceptable | Вкладки/ссылки из `0ca5945d8` проверены модульными тестами (`proposal-117-swift`: 30/30), но удалённый UI не прогонялся | Medium |
| UX (macOS) | At Risk | `proposal-117-ui` не выполнен из-за офлайн `test@SMacBook.local`; VoiceOver и локализации не проверялись | Low |
| Readiness | Not Ready | `readiness.json`: 12/20 passed, 8/20 failed (`hold`); нет генераторов `census.json` и `stock-runs.json` | High |

## Контракт и пять основных потоков

Контракт [P117](117-versioned-forge-api-without-intermediate-files.md) (Active, macOS + Rust + PostgreSQL + SwiftUI): обмен промежуточными результатами агентов только через версионированный API в базе данных; файловый режим и поиск по папкам безвозвратно удалены (решение владельца 2027-01-01).

Пять потоков (как в R9):
1. Запуск поставляемых пресетов с фиксацией `artifact_transport: versioned_api` в плане Rust.
2. Чтение закреплённых входов и атомарная публикация результатов через API с защитой от конфликтов и повторов.
3. Просмотр и скачивание опубликованного материала во вкладке «Файлы» и по ссылкам `chainworks://approvals/...`.
4. Согласование `immutable_v1` и исполнение выпуска с проверкой независимого получателя и восстановлением после потери ответа.
5. Операторские команды `retry`/`approve` под нагрузкой, поиск `db2_marked_search`, перезапуск сервиса и сверка версий/квитанций.

## Соответствие и расхождения

### Matches

- **Поведение:** 56/56 поведенческих проверок `proposal-117` (325 Rust `passed_tests` + 438 `executed_tests` с учётом Python-ораклов) прошли на `b5b144e77` с `behavioral_failures: []` (`source_sha256 == native == final == a9019f4f…`).
- **DB1 и WAL (`verify-load-1.json`, `verify-load-10.json`):** 120/120 принятых команд на каждом уровне, 0 ошибок/таймаутов/busy/unverified; все 6 окон ниже абсолютных порогов (`load-1..3` для 1 запуска: approve p95 `46.54–52.35` мс, p99 макс `57.24` мс; retry p95 `38.61–45.48` мс, p99 макс `66.32` мс; `wal_peak` макс `14,185,496` байт; для 10 запусков: approve p95 `86.89–212.39` мс, p99 макс `339.43` мс; retry p95 `83.73–246.29` мс, p99 макс `401.16` мс; `wal_peak` макс `18,486,696` байт, `max_main_wal_bytes: 26,830,376` байт).
- **DB2 (`db2_marked_search`):** **ЗАКРЫТО** на обоих уровнях в единой серии:
  - 1 запуск: `visible_during_publication_ms = 564.21` мс, `last_pending_reply_ms = 92.90` мс, `verified_publications = 12`, `wal_peak_bytes = 11,024,568`, `agent_history = 12 hits (gen 2)`.
  - 10 запусков: `visible_during_publication_ms = 1,544.62` мс, `last_pending_reply_ms = 776.70` мс, `verified_publications = 120`, `wal_peak_bytes = 29,818,352`, `agent_history = 12 hits (gen 2)`.
- **DB3 (`loaded-restart.json`):** все 13/13 проверок `true`, включая `eight_replayed_commands`, `all_submission_receipts_replayed`, `concurrent_changed_body_conflicts`, `matched_delivery_results`, `connect_receiver_unchanged`.
- **E4 (`release.json`), E2, E3:** `controlled_release_passed: true` (`api` и `api-recovery` с `immutable_v1` `state_6_implementation_approval`); все 7 архивных испытаний (`p070-r4-repair`, `p070-r14-{clean,crash,reply-loss}`, `p106-r5-{clean,crash,reply-loss}`) получили статус `observed`.
- **Калибровка и стоимость (`observer.json`, `costs/summary.json`):** обе фазы калибровки `continuous: true`, `controls_observed: true`, `global_gaps: 0`, `type_gaps: 0` (`1420` / `1417` событий). `storage_costs`: 1 запуск (`db_bytes` `19,044,019 → 19,232,435`, `dead` `2025 → 0`, `vacuum` `0 → 49`, `peak_distance` `14,188,376`), 10 запусков (`db_bytes` `27,702,963 → 26,687,155`, `dead` `5385 → 0`, `vacuum` `0 → 49`, `peak_distance` `26,814,528`).
- **Swift и guardrails (на `2626fc511`, без последующих правок Swift):** `guardrails` PASS, P117 Python unit tests 113/113 + receiver oracle 1/1, `proposal-117-swift` 30/30, `proposal-116` (Rust 101/101, XCTest 60/60, Swift Testing 21/21), `fast` unsigned (XCTest 59/59, Swift Testing 211/211 в 17 наборах).

### Divergences

- **`REL-002` (маршруты и `stock-p070-*`):** `routes.json` собрал **257 квитанций** (`full_mvp_live`: 131, `proposal_to_release`: 126), но **197/197** недостигнутых ветвей (`full_mvp_live`: 123, `proposal_to_release`: 74) содержат `xcode_mcp_broker_disabled: Xcode journal authority unavailable: persistent_identity_unavailable; operator recovery required`. Оба `stock-p070-{r14,r4}` также остановились на `state_7_implementation_started` с теми же 2 ошибками `xcode_mcp_broker_disabled` (плюс `transition_run_changed` и `refusing to complete running InvokeAgent` на пропущенной попытке `state_5_proposal_refined`).
- **`stock-p106-*`:** `stock-p106-r5` остановился на `state_5_proposal_refined` (`running`, `source decomposition returned to refinement; no subsequent historical repair in this pass`, 1 `refusing to complete running InvokeAgent`); `stock-p106-r4` заблокирован на `state_5_proposal_refined` (2 `refusing to complete running InvokeAgent`).
- **`E1` (`traces.json`):** из 390 сессий 0 пропусков, 0 неразобранных событий, 0 чтений чужих записей; 0 находок на `release` (`api`, `api-recovery`), 4 `stock-*` и всех 377 `route-traces`. Однако во всех 7 архивных API-прогонах (`p070-r4-repair`, `p070-r14-{clean,crash,reply-loss}`, `p106-r5-{clean,crash,reply-loss}`) наблюдатель зафиксировал `[['unclassified', 'lookup', '.git']]` (`unexpected` имеет длину 7; `p117_readiness.py` падает на первом `p070-r4-repair`). Ни одного промежуточного файла обмена не зафиксировано.
- **`blind_study` (`study/summary.json`, `muse-glimmer-1.5:30b-nvfp4`):** все 4 ветви `api` завершились с **100% оценок `F`** и быстрее `regenerate` в **1.31x–2.50x** (`1,230.90` с против `2,106.97` с суммарно):
  - `p070-r14`: `api` complete **348.70 с** (2 вызова, 2/2 `F`) против `regenerate` **failed** **497.20 с** (5 вызовов, `Exhausted: five-turn author budget exhausted`)
  - `p070-r4`: `api` complete **229.20 с** (1 вызов, 8/8 `F`) против `regenerate` complete **572.37 с** (2 вызова, 8/8 `F`, **2.50x**)
  - `p106-r5`: `api` complete **311.02 с** (1 вызов, 4/4 `F`) против `regenerate` complete **407.35 с** (2 вызова, 4/4 `F`, **1.31x**)
  - `p106-r4` (доп.): `api` complete **341.98 с** (2 вызова, 4/4 `F`) против `regenerate` complete **630.06 с** (3 вызова, 4/4 `F`, **1.84x**)
  Из-за отказа `p070-r14 regenerate` доставлены только 5/6 первичных ветвей → `qualified: false`, `comparable: false`.

### Ambiguities / Evidence Gaps

- **Отсутствуют генераторы:** в `scripts/` нет генераторов для `census.json` (`legacy`) и `stock-runs.json` (`stock_comparison`) — данные не фабриковались.
- **Удалённый UI (`remote_ui`):** `test@SMacBook.local` недоступен; локальный запуск UI запрещён политикой репозитория.
- **Сравнение `origin/main`:** полный прогон Rust workspace (`/private/tmp/pr21-rust-workspace-tests.log`, pre-fix `c14ae6810`) дал `4262 passed; 109 failed; 330 ignored`. Из 109: 2 исправлены в `613d1b527` (`proposal_057_failed_provider_result_settles_valid_outputs_by_degraded_policy`, `p039_real_service_http_activation_lost_ack_reopens_and_replays_once`), 2 являются гонками параллельного запуска и проходят отдельно (`p039_schemas_backlog_and_dynamic_reviewer_references`, `proposal_087_runs_list_p95_stays_under_budget_from_projection`), остальные сверены по `git diff 12f722af5..c14ae6810` (62 падения в файлах, не тронутых относительно `origin/main`, остальные проверены по коду как совпадающие с `origin/main`). Чистый `origin/main` (`12f722af5`) в этой сессии вживую не прогонялся.
- **Удаление `p114_native_owned_crash_cutpoints`:** в `647772995` из `scripts/test-gate.sh` убрана строка `--features p114-crash-proof --test p114_executor p114_native_owned_crash_cutpoints` — требует подтверждения, что тест не нужен для нативного API после удаления файлового режима.
- **Доказанный `flaky` тест:** `evidence::tests::latest_valid_execution_suppresses_historical_failed_stage_evidence` прошёл 20/20 после сдвига `+1s` `started_at` в `647772995` (но `agent_executions::find_by_stage_exec` всё ещё не имеет tie-breaker).

## Сводка требований (Track 1)

| Статус | R9 | R10 | Дельта |
|---|---:|---:|---|
| Implemented | 48 | **49** | +1 (`REQ-055`) |
| Partially Implemented | 15 | **16** | +1 (`REQ-048`, `REQ-049` ↑, `REQ-055` → I) |
| Missing | 0 | **0** | 0 |
| Not Verifiable | 2 | **0** | −2 (`REQ-048`, `REQ-049`) |
| **Всего** | **65** | **65** | |

### Изменённые / обновлённые строки `REQ-*` (дельта к R9)

| REQ | Заголовок | R9 → R10 | Доказательства R10 | Примечание / остаток |
|---|---|---|---|---|
| REQ-002 | Ноль попыток файлового обмена | Partially Implemented (без изм.) | `traces.json` (390 сессий, 0 пропусков, 0 промежуточных файлов) | 7 архивных API-прогонов имеют `[['unclassified', 'lookup', '.git']]`; `state_7+` маршруты заблокированы `REL-002`. |
| REQ-017 | Трасса UI и чтения на смешанном запуске | Partially Implemented (без изм.) | `proposal-117-swift` (30/30 на `2626fc511`), `0ca5945d8` целы | `proposal-117-ui` на `test@SMacBook.local` не запускался (хост недоступен). |
| REQ-029 | Агенты/адаптеры используют разрешённые операции | Partially Implemented (без изм.) | `profile-adapters`, `routes.json` (257 квитанций) | 197/197 недостигнутых ветвей `routes.json` упёрлись в `REL-002`. |
| REQ-034 | Время, токены и повторные вызовы | Partially Implemented (без изм.) | `study/summary.json`, `routes.json` | 4/4 `api` на Muse завершены; полные маршруты и `p070-r14 regenerate` неполны. |
| REQ-037 | Парный `full-mvp-live` от идеи до `state_12` | Partially Implemented (без изм.) | `acceptance/stock-*.json` | `stock-p070-{r14,r4}`: `state_7` (`REL-002`); `stock-p106-{r5,r4}`: `state_5_proposal_refined`. |
| REQ-038 | Родители, байты, согласование, квитанции | Partially Implemented (без изм.) | `acceptance/release.json` (`controlled_release_passed: true`) | Участок выпуска с `immutable_v1` прошёл; полные `stock-*` пары неполны. |
| REQ-039 | Матрица профилей и подтверждение маршрутов | Partially Implemented (без изм., прогресс) | `routes.json` (257 квитанций, 197 unreached) | В R9 `routes.json` отсутствовал; теперь 257 квитанций сняты, 197 заблокированы `REL-002`. |
| REQ-040 | Непрерывное наблюдение и 2 отрицательные пробы | Partially Implemented (без изм.) | `observer.json` (`E1_calibration: true`), `traces.json` | Калибровка `1420/1417`, 0 пропусков; полные маршруты `state_7+` не достигнуты. |
| REQ-041 | E1: ноль обменов и проба со старым файлом | Partially Implemented (без изм.) | `traces.json`, `readiness.json` | `readiness.json`: `E1` failed из-за `[['unclassified', 'lookup', '.git']]` во всех 7 архивных API-прогонах. |
| REQ-042 | E2: адресный повтор и конкурирующая запись | Partially Implemented (без изм.) | `readiness.json` (`E2: true`), `acceptance/p070-r4-repair.json` | Архивный E2 прошёл; `stock-*` и `.git` lookup в `E1` остаются открыты. |
| REQ-043 | E3: два окна аварии и единственный переход | Partially Implemented (без изм.) | `readiness.json` (`E3: true`), `p070-r14-*`, `p106-r5-*` | Архивный E3 прошёл; полные `stock-*` маршруты неполны. |
| REQ-044 | E4: согласованная версия и единственное действие | Partially Implemented (без изм.) | `readiness.json` (`E4_receiver: true`), `release.json` | Контролируемый участок выпуска прошёл после `b5b144e77`; `stock-*` не доходят до `state_11/12`. |
| **REQ-048** | Слепое сравнение качества (Muse) | **Not Verifiable → Partially Implemented** | `study/summary.json` (`muse-glimmer-1.5:30b-nvfp4`) | 4/4 `api` complete (100% `F`: 2/2, 8/8, 4/4, 4/4); 3/4 `regenerate` complete (100% `F`); `p070-r14 regenerate` исчерпал бюджет 5 ходов → 5/6 primary, `qualified: false`. |
| **REQ-049** | Время API против контролей | **Not Verifiable → Partially Implemented** | `study/summary.json` (`scripts/p117_readiness.py:137-182`) | Файловые ветви удалены владельцем; `api` быстрее `regenerate` в **1.31x–2.50x** (1,230.90 с vs 2,106.97 с). `p070-r14 regenerate` не завершился. |
| REQ-052 | DB1: p95/p99 против порогов | Implemented (без изм.) | `verify-load-{1,10}.json`, `readiness.json` (`DB1: true`) | После удаления файлового режима сравнивается с абсолютными порогами; 240/240 команд ок, 0 ошибок. |
| **REQ-055** | DB2: очередь и поиск за 30 с под записью | **Partially Implemented → Implemented** | `verify-load-{1,10}.json`, `readiness.json` (`DB2: true`) | **Закрыт `OPS-002`:** 1 запуск — 564.21 мс (92.90 мс reply, 12 публ.); 10 запусков — 1,544.62 мс (776.70 мс reply, 120 публ.), оба `agent_history: 12 hits (gen 2)`. |
| REQ-060 | Совместимость старых снимков | Implemented (без изм., уточнён контракт) | `workflow/src/compiler.rs:25-26,263-274`, `old_file_runs.rs` | Старые файловые снимки читаются, но запуск/продолжение отвечает `file_transport_removed` (проверено для `RetryStage`, `RetryRun`, `ApproveStage`, `ResolveApproval`, очереди). |
| REQ-063 | Проверяемость условий и исполненные группы | Implemented (без изм.) | `report.json` (56/56 behavioral, 325 Rust `passed_tests`, 438 `executed_tests`) | Холодный worktree на 1-м прогоне ловил 2 gitignored `frozen-fixtures`; повтор без правок чист. |
| REQ-064 | Единый допуск поведения, E1–E4, DB1–DB3 | Partially Implemented (без изм.) | `readiness.json` (12/20 passed, 8/20 failed, `hold`) | Вырос с 12/20 в R9 по качеству: `DB2` и `candidate` пройдены, `routes.json`/`traces.json`/`study/` собраны, `legacy` (`census.json`) в R10 не фабриковался. |

Остальные 46 строк `REQ-*` (46 `Implemented`: `REQ-001, 003–016, 018–028, 030–033, 035–036, 045–047, 050–051, 053–054, 056–059, 061–062*, 065`) — без изменения статуса относительно R9; все поведенческие проверки на `b5b144e77` пройдены. (*Уточнение: `REQ-062` остаётся `Partially Implemented` как в R9 — полные маршруты не завершены и `census.json` не снимался, итого: **49 Implemented, 16 Partially Implemented, 0 Missing, 0 Not Verifiable**.*)

## Экспертные находки (Track 2)

### Открытые, блокируют переход

| ID | Линза · уровень · уверенность | Факты и доказательства | Влияние и условие закрытия |
|---|---|---|---|
| **REL-002** | Architecture / Reliability · Major · High | `control-plane/crates/daemon/src/main.rs:729-733` преобразует **любую** ошибку `xcode_admin::owner_marker(&pool, false)` (`xcode_admin.rs:50-59`, в т. ч. `ENOENT` на `<objects.parent()>/xcode-journal-owner` в свежем `TrialLab`) в `CoordinatorError::PersistentIdentityUnavailable`. `owner_marker(&pool, true)` вызывается только из `--xcode-admin bootstrap-authority` (`xcode_admin.rs:62-64`, `main.rs:272-276`), который жёстко привязывает `production_root()` (`xcode_coordinator.rs:363-376`) к `getpwuid_r(uid()).pw_dir/Library/Application Support/Chainworks Forge/xcode-runtime` (игнорируя `HOME`/`DEVELOPER_DIR`/порт/БД) и проверяет отсутствие других процессов `control-plane` / `chainworks-forge-daemon` / `Chainworks Forge` того же UID (`verify_legacy_process_inventory`, `xcode_admin.rs:69,89-99`). `scripts/p117_routes.py:37,263-286` запускает 4 параллельных демона без bootstrap. Итог: **197/197** недостигнутых ветвей `routes.json` и оба `stock-p070-{r14,r4}` остановлены на `state_7`. | Реальная граница изоляции ОС, **не** обходной баг `p117_routes.py`. Не ослаблять проверки доверия. Нужно: отдельная учётная запись macOS (напр., на `SMacBook.local`) с явным `bootstrap-authority` и без конкурирующих демонов того же UID. Дополнительно (диагностика): в `main.rs:730` различать отсутствие маркера и `PersistentIdentityUnavailable`. |
| **OPS-001** (сужено) | Readiness / Observability · Major · High | `traces.json` охватывает 390 сессий без пропусков и 0 промежуточных файлов, но все 7 архивных API-прогонов содержат `[['unclassified', 'lookup', '.git']]` (`readiness.json`: `E1: unexpected file use p070-r4-repair`). | Либо классифицировать легитимный lookup `.git` в протоколе наблюдения `p117_observation.py` (если это ожидаемая проверка репо), либо устранить обращение; затем перепроверить `E1`. |
| **OPS-003** (сужено) | Product / Readiness · Major · High | `study/summary.json` на `muse-glimmer-1.5:30b-nvfp4`: все 4 `api` завершены (100% `F`, 1.31x–2.50x быстрее `regenerate`), но `p070-r14 regenerate` исчерпал 5 ходов (`5/6 primary`, `qualified: false`). | Повторно подтвердить `p070-r14 regenerate` (или явно зафиксировать правило бюджета для проигравшего контроля) на финальном кандидате. |
| **OPS-006** (сужено) | Readiness / API Contract · Major · High | `routes.json` создан (`257` квитанций), но `197` ветвей не пройдены из-за `REL-002`. | Закрывается после прогона `p117_routes.py` на выделенном аккаунте macOS с активным `xcode-journal-owner`. |
| **READY-002** | Readiness · Major · High | `readiness.json`: **12/20 passed, 8/20 failed (`hold`)**. Нет `ui.json` (офлайн `test@SMacBook.local`), `census.json`, `stock-runs.json`; `stock-p106-{r5,r4}` не дошли до `state_12`. | Допуска к merge/cutover нет. Нужны генераторы `census.json` / `stock-runs.json`, прогон `proposal-117-ui` на `SMacBook.local`, закрытие `REL-002`, `OPS-001`, `OPS-003`, `stock-p106-*`. |

### Новые и открытые Minor / Note (не блокируют сами по себе)

- **ARCH-R10-001 (Minor, High):** `stock-p070-{r14,r4}`, `stock-p106-{r5,r4}` содержат `refusing to complete running InvokeAgent work item p058-invoke:...: runtime facts, active-or-closed source claim, and agent execution do not prove the same run owner` на пропущенных (`skipped`) попытках `state_5_proposal_refined`. Проверить согласованность закрытия `InvokeAgent` при переходе/перезапуске в `state_5`.
- **READY-R10-001 (Minor, High):** в `scripts/test-gate.sh` (`647772995`) удалён `p114_native_owned_crash_cutpoints` (`--features p114-crash-proof`). Подтвердить, был ли он только для файлового режима.
- **OPS-R10-001 (Minor, Medium):** в холодном worktree первый запуск `proposal-117` триггерит `source_changed_during_native_checks`, потому что `frozen-fixtures` материализует 2 gitignored-файла (`mcp-2025-06-18.json`, `security_prepush_catalog_v2.json`). Повтор без правок проходит чисто.
- **SEC-001 (Minor, High):** перенесено из R9 (предсказуемые общие временные каталоги).
- **UI/UX (Low confidence):** `0ca5945d8` проверен только модульными тестами (`proposal-117-swift`: 30/30); VoiceOver, локализации и живой UI на `SMacBook.local` не проверялись.
- **Незавершённая зачистка `retries.rs` / `agent_executions`:** `agent_executions::find_by_stage_exec` всё ещё не имеет tie-breaker (хотя тест `latest_valid_execution_suppresses_historical_failed_stage_evidence` прошёл 20/20 после сдвига `+1s`).

### Закрыты в R10

| ID | Что было | Подтверждение |
|---|---|---|
| **OPS-002 (DB2)** | `db2_marked_search` при 10 запусках не засчитан (нагрузка Docker) | Прошёл на обоих уровнях в `ffc6d04d` (`564.21` мс на 1, `1,544.62` мс на 10, `12/120` публ., `12 hits gen 2`). |
| **Release E4 / `immutable_v1` фикстура** | `release_suffix.py` падал с `PRESENTATION_UNAVAILABLE` на `fixture_freeze_preconditions` | `b5b144e77`: переведено на `state_6_implementation_approval` с `immutable_v1`, `controlled_release_passed: true`, DB3 13/13. |
| **P057 degraded settlement** | `executor.rs` пропускал `workflow_outputs::prepare` при `Failed`, `index_contract` жёстко ставил `partial: false` | `613d1b527`: `artifact_outputs proposal_057_` 2/2 PASS. |
| **TCC hang в Swift fast / P116** | Отсутствовал `TEST_RUNNER_` для `CHAINWORKS_TEST_SOURCE_ROOT` | `2626fc511`: `proposal-117-swift` 30/30, `proposal-116` (81 Swift), `fast` (270 Swift) PASS. |
| **Генерация `routes.json` / `traces.json`** | В R9 файлов не существовало | Оба сгенерированы на `b5b144e77` (`257` квитанций, `390` трассированных сессий). |

## Readiness Checklist

| Проверка | Статус | Доказательство / примечание |
|---|---|---|
| Сборка целевых платформ | **Pass** | Релизный `control-plane` (416.1 с); Swift `build` + `fast` PASS |
| Основные потоки проверены в рантайме | **Partial** | `release`, E2, E3, DB1–DB3 PASS; `stock-*` и `routes` 197/454 блокированы `REL-002` |
| Состояния empty/loading/error | **Pass (unit)** | `proposal-117-swift` 30/30, `0ca5945d8` сохранены |
| Доступность (VoiceOver) и локализация | **Not Checked** | Требуется `test@SMacBook.local` |
| Критические тесты выполнены | **Partial** | 56/56 behavioral, P116, `fast`, `guardrails` PASS; `proposal-117-ui` не запускался |
| Безопасность / права / доверие | **Pass (в охвате)** | `auth` `REMOVED_TOOLS` ок; `human_presentations.rs` и `xcode_coordinator.rs` не ослаблены |

## Журнал верификации

- Gate: `/private/tmp/chainworks-p117-gate/p117-20270102T142134Z-ffc6d04d/{report.json,acceptance/summary.json,acceptance/verify-load-1.json,acceptance/verify-load-10.json,acceptance/loaded-restart.json,acceptance/release.json,acceptance/stock-*.json}`
- Supplements: `/Users/user/.gemini/antigravity/brain/d89fa91c-199d-442e-bd70-d5bbfd8d7767/scratch/p117-r10-evidence/{readiness.json,observer.json,costs/summary.json,routes.json,traces.json,study/summary.json}`
- Phase 2 logs: `/private/tmp/pr21-p117-phase2-logs/{guardrails,proposal-117-r2,proposal-117-swift,proposal-116,fast}.log` (на `2626fc511`; `guardrails` + 113 Python + `proposal-117 --acceptance-trials` перепройдены на `b5b144e77`)
- Phase 1 workspace log (pre-fix `c14ae6810`): `/private/tmp/pr21-rust-workspace-tests.log` (`4262 passed; 109 failed; 330 ignored`)
- Logs R10: `/private/tmp/{pr21-p117-phase3-full-acceptance,p117-observer,p117-costs,p117-routes,p117-file-trace,p117-study}.log`
- `git diff 0ca5945d8..c14ae6810 -- "Chainworks Forge/ContentView.swift" "Chainworks Forge/Views/RunsHomeView.swift" "Chainworks Forge/Views/P117HumanFilesView.swift" "Chainworks Forge/Support/P031ThinGraphQLReadBoundary.swift"` → пусто
- Диск `/` после очистки: 81 GiB свободно (14% занято), временные worktrees удалены, 0 оставшихся контейнеров `chainworks`.

## Рекомендуемые следующие шаги

1. Подготовить выделенную учётную запись macOS (на `SMacBook.local`) с явным `--xcode-admin bootstrap-authority` и без конкурирующих демонов того же UID; прогнать `proposal-117-ui`, `p117_routes.py` и `stock-p070-{r14,r4}` для закрытия `REL-002` и `OPS-006`.
2. Разобрать `[['unclassified', 'lookup', '.git']]` в `p117_observation.py` / `traces.json` для закрытия `OPS-001` (`E1`).
3. Разобрать остановки `stock-p106-{r5,r4}` на `state_5_proposal_refined` и ошибки `refusing to complete running InvokeAgent` на пропущенных попытках (`ARCH-R10-001`).
4. Добавить генераторы `census.json` и `stock-runs.json` (или явно зафиксировать их пересмотр в `p117_readiness.py` после удаления файлового режима).
5. Устранить неполноту `p070-r14 regenerate` в `blind_study` (решение по бюджету 5 ходов / повторный прогон на финальном кандидате) для закрытия `OPS-003`.
6. Подтвердить статус удалённого `p114_native_owned_crash_cutpoints` и улучшить диагностическое сообщение `main.rs:730` для отсутствующего `xcode-journal-owner` (без ослабления проверок доверия).

До закрытия `REL-002`, `OPS-001`, `OPS-003`, `OPS-006`, `READY-002` и `proposal-117-ui` оставлять P117 в статусе **Active (`Partial / Not Ready`, `hold`)**.
