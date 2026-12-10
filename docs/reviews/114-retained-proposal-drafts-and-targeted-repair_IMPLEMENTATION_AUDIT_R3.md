# P114 — Implementation audit R3

**Overall Conformance: Not Implemented. Overall Implementation Readiness: Not Ready.**
Reviewer Selection Reuse: **Reused with delta**. Audit Confidence: **High** для найденных разрывов, **Medium** для полной runtime-готовности изменяющегося checkout.

Проверены все обязательства активного P114, а не только уже написанный безопасный поднабор. Существуют полезные неизменяемые ревизии, CAS/replay, проверка покрытия, source-pinned semantic checks, durable send fence и fixture-восстановление. Это не закрывает отсутствующие файловые пути, атомарное завершение work item, метрики и реальный rollout owner. Корректный отказ неподдерживаемому провайдеру рассмотрен отдельно от успешного штатного выполнения.

## Metadata and implementation target

| Поле | Значение |
|---|---|
| Proposal | [114-retained-proposal-drafts-and-targeted-repair.md](114-retained-proposal-drafts-and-targeted-repair.md) |
| State / mode | Active; `auto`, полный proposal-conformance + implementation review |
| Начало проверки | 2026-12-10 08:58:53 UTC / 10:58:53 Asia/Nicosia |
| Последняя сверка перед отчётом | 2026-12-10 09:10:37 UTC / 11:10:37 Asia/Nicosia |
| Repository | `/Users/user/Documents/Chainworks Forge` |
| Branch / HEAD | `preserve/pre-project-trust-main-20260921`; `3993a954a89efd725868b79cc08999b01711721b` |
| Target / compare base | Current dirty worktree; base implicit HEAD. Это не изолированный attributable P114 diff |
| Proposal digest | SHA-256 `3bd71b6a23e48f22e4417285167d508ce5528ccd06a8d4c55116c7e647e7126a`; 99 физических строк |
| Audit boundary | Только чтение, проверки и один новый R3. Proposal, R1/R2, implementation и fixtures не редактировались |
| Scope discipline | Общий checkout содержит параллельные P113/P115/P117 и Swift изменения; проверены владельцы P114 и необходимые соседние seams |
| Same-tree limitation | Во время аудита изменялся `executor.rs`; неизменность HEAD не означает неизменность tree. Успешного final-tree gate нет |
| Fresh canonical gate | `proposal-114`: **exit 101**, 64 passed до ошибки компиляции, оставшиеся части не запущены |
| Security / coverage gates | Independent security pass выполнен; все необходимые backend lenses покрыты пятью reviewer assignments |

На входе был сохранён SHA-256 manifest 23 релевантных файлов. При промежуточной повторной сверке отличался только `executor.rs`; он менялся и позже. Его SHA-256 в 09:08:12 UTC: `c37bd4971e0053fd1b8b0f9ceefea0fd0f46d8de9de91e3c60073b36b13b964a`. Номера строк ниже относятся к прочитанной текущей версии; имена функций служат дополнительным устойчивым адресом. Findings не выведены из старых implementation-audit verdicts.

## Prior proposal-review reuse

Источник выбора: [proposal-readiness-review.md](114-retained-proposal-drafts-and-targeted-repair.review/proposal-readiness-review.md), его evidence pack и repo router. Предыдущий `Ready` означал готовность **спецификации к планированию реализации**.

Прежний набор: `rust_arch_reviewer`, `api_contract_reviewer`, `rust_security_reviewer`, `chainworks_execution_truth_reviewer`. Сохранены API, security и execution-truth. Добавлены обязательные OPS и performance, поскольку реализация и обещанное измерение затрагивают migration, rollout, metrics, общий writer и timing. Для hard cap 5 отдельный generic Rust architecture assignment заменён явным architecture pass внутри execution-truth assignment; оба Rust architecture/reliability rubrics прочитаны и завершены независимо.

| Selected reviewer | Реальный pass / основание |
|---|---|
| `chainworks_execution_truth_reviewer` | Independent architecture **и** reliability: frozen binding, durable source/claim, queue lifecycle, acceptance, readers, crash/retry. Completed |
| `api_contract_reviewer` | Independent owned request/receipt, MCP, grants, logical identity, API/file consumer contracts. Completed |
| `rust_security_reviewer` | Independent auth/privacy/parser/filesystem/resource scan. Completed |
| `observability_rollout_reviewer` | Independent metrics, preflight, four lanes, frozen selection, migration/disable/downgrade. Completed |
| `rust_performance_reviewer` | Independent experiment comparability, cost accounting, writer residency/resource boundaries. Completed |

Все пять проверок выполнены свежими независимыми agents без prior implementation-audit conclusions; они не запускали модели/сервисы, не меняли файлы. Root проверил ссылки, дедуплицировал совпадающие findings и выполнил канонический gate.

Rejected close alternatives:

- Отдельные `rust_arch_reviewer` / `rust_reliability_reviewer`: соответствующие rubrics фактически выполнены execution-truth reviewer; отдельные assignments превысили бы cap.
- `product_reviewer`: продуктовые критерии обязательны и сохранены ниже, но отдельный assignment уступил обязательным security/OPS/performance; root и performance проверили конкретный decision gate.
- Apple architecture/UI/UX: в P114 нет новых Swift экранов, навигации или interaction states. Соседние dirty Swift изменения не расширяют scope. Keyword-trigger helper для Apple UI — false positive.
- Go reviewers: Go implementation отсутствует.

**Leading metric:** дополнительное независимо подтверждённое полное исправление на P070-R14/P070-R4/P106-R5.

**Guardrail metric:** сохранение прежних full, coverage и внешних ожиданий.

**Decision checkpoint:** дополнительный full и меньшее полное время против links control; P106-R4 отдельно, другие heldout defect types — до default enrollment. Эти условия не выполнены; менять порог или требовать положительный результат от отрицательного опыта аудит не предлагает.

## Contract, scope and primary flows

Scope: Rust control-plane service/worker, SQLite/object store data, ACP/MCP API, workflow/catalog snapshot, rollout/telemetry и экспериментальные доказательства. Swift operator shell — соседний потребитель, отдельный UI scope не заявлен.

Locked decisions: три выхода refine; immutable submission и отдельный amendment; engine-issued scopes; exact basis и active claim; две попытки на defect с долговечным расходом; independent reviewer authority; acceptance всего комплекта; readonly/enforced provider boundary; начальный HOLD; frozen new-run selection. Non-goals: автоматическое исправление неизвестного semantic ID и небезопасного неразбираемого ответа; они идут в существующее review/recovery. Это не исключает обещанные адресуемые ошибки формата и файловый опыт.

1. Новый `proposal_writer/refine_proposal`: compile frozen readonly/API binding → первый ответ → durable root → schema/current-backlog checks → atomic accepted bundle → work completion.
2. Адресная правка: exact source/parent/input/claim → persisted defect allowance/send fence → ACP or operator amendment → child → повтор всех checks → acceptance.
3. Restart/retry: восстановить выбранный child и расход; доказать завершение прежнего процесса; сверить unknown calls; принять без повторного author call либо удержать для reconciliation.
4. Читатель: закрепить numeric generation/manifest один раз на всю операцию; publication следующего поколения не меняет три читаемых выхода.
5. Файловый контроль и включение: private attempt paths включая `direct_file_ref` → durable catalog до commit → SQLite authority → atomic pointer → реальные legacy/review/index/reconciliation readers → paired evidence + P114 preflight/readback → enrollment/disable.

### Matches

- Immutable roots/children, owned types, request hashing, replay/CAS и transactional selected-tip recheck.
- Полный frozen read set с отсутствующими входами, stale/cancelled denial, ordinary public summary без raw patches.
- Exact-once coverage, grouped sources и external-wait preservation.
- Два известных source-pinned semantic checker, повтор checks всех трёх outputs, independent review для unknown IDs.
- Enforced-permission guard и unknown-send fence; same-item fixture staging recovery.
- Additive migration, frozen mode/permissions, честный отрицательный model-study HOLD.

### Divergences

- File-control helper не включён в настоящий producer/reader/recovery маршрут; pre-commit filesystem contract не выполнен.
- Work completion отделён от accepted revision/index/execution transaction; repaired settlement пропущен startup sweep.
- Обычный stage retry читает исходную submission и создаёт новый root/budget, а не продолжает выбранного child.
- Native semantic scopes привязаны к numeric positions; format planner покрывает только missing top-level field.
- Per-root cap вместо per-defect; не каждый failed operator amendment расходует новую попытку.
- Не сохраняются per-ID coverage counts; JSON/actual credential reflection не полностью очищается.
- Ни одна production binding не выполняет P114, хотя fixture использует настоящее task name.
- Метрики и evidence-driven P114 rollout decision отсутствуют; parity пока синтетическая.
- Contemporary matched comparison и полный cost protocol не выполнены.

### Ambiguities / Evidence Gaps

- Отдельный живой provider process после daemon crash, write reconciliation с успешным продолжением и stock-policy success не доказаны.
- Нет полного P114 disable/inflight/history сценария и upgrade receipt с заполненной до-112 базой.
- Registered local grading неполон; supplementary 31-label audit корректно отделён от него.
- Fresh gate красный в соседнем P113 модуле; один checkout менялся во время проверки.
- Существование production-provider fail-closed guard прямо разрешено §47. Finding относится к незавершённому успешному сервисному пути, а не к требованию поддержать каждый adapter.

## Evidence map

Пути в подробной таблице сокращены относительно `control-plane/crates/`, если не указан полный путь.

| ID | Owners / доказательства |
|---|---|
| E-P | [P114](114-retained-proposal-drafts-and-targeted-repair.md), строки 3–99 |
| E-D | [drafts.rs](../../control-plane/crates/db/src/repos/workflow_outputs/drafts.rs), [patch.rs](../../control-plane/crates/db/src/repos/workflow_outputs/patch.rs), [dispatch.rs](../../control-plane/crates/db/src/repos/workflow_outputs/drafts/dispatch.rs), [migration112](../../control-plane/crates/db/migrations/112_p114_proposal_drafts.sql) |
| E-R | [executor.rs](../../control-plane/crates/engine/src/executor.rs), [workflow_records.rs](../../control-plane/crates/engine/src/workflow_records.rs), [submission recovery](../../control-plane/crates/db/src/repos/workflow_outputs/submissions/recovery.rs), [work_items.rs](../../control-plane/crates/db/src/repos/work_items.rs) |
| E-C | [proposal_refinement.rs](../../control-plane/crates/engine/src/proposal_refinement.rs), [proposal_draft_repair.rs](../../control-plane/crates/engine/src/proposal_draft_repair.rs), [proposal_semantic_checks.rs](../../control-plane/crates/engine/src/proposal_semantic_checks.rs) |
| E-F | [workflow_bundle.rs](../../control-plane/crates/engine/src/workflow_bundle.rs), [orchestrator.rs](../../control-plane/crates/engine/src/orchestrator.rs) |
| E-A | [MCP workflow_outputs](../../control-plane/crates/mcp-server/src/tools/workflow_outputs.rs), [reports](../../control-plane/crates/mcp-server/src/tools/reports.rs), [compiler](../../control-plane/crates/workflow/src/compiler.rs), auth boundary/capability owners |
| E-T | [DB draft tests](../../control-plane/crates/db/tests/p114_workflow_drafts.rs), [executor tests](../../control-plane/crates/engine/tests/p114_executor.rs), [binding tests](../../control-plane/crates/workflow/tests/p114_refinement_binding.rs), [file crash](../../control-plane/crates/engine/tests/p114_file_control_crash.rs), [file bundle](../../control-plane/crates/engine/tests/p114_file_bundle.rs), [replay](../../control-plane/crates/engine/tests/p114_acceptance_replay.rs) |
| E-O | [sidecar](../evidence/rollout-contract/p114-rollout-contract.json), [fixture validator](../../scripts/validate-p114-fixtures.py), [preflight owner](../../control-plane/crates/engine/src/rollout_contract_preflight.rs), [gate](../../scripts/test-gate.sh) |
| E-X | [model study](../evidence/2026-12-09-p114/model-study-summary.json), [grader deviation](../evidence/2026-12-09-p114/grader-protocol-deviation.json), [independent audit](../evidence/2026-12-09-p114/independent-blind-audit.json), [registered protocol](../evidence/2026-12-09-p114/registered-protocol-v2.json), [acceptance.py](../evidence/2026-12-09-p114/acceptance.py), [evidence README](../evidence/2026-12-09-p114/README.md) |
| E-G | Fresh gate log: `/private/tmp/p114-audit-r3-gate-20261210.log`; SHA-256 `3004dd59fd28ac06dc08a1026aac2a269e898bc05f405e18f42db22d1cca415a` |

## Specialist Coverage Hard Gate

Fingerprint helper выполнен для 21 P114 owner с `--base HEAD --files … --json`, затем проверен вручную. Scope list покрывает migration112, drafts/dispatch/patch/submissions/recovery, executor/workflow_records/proposal modules/workflow_bundle/compiler, MCP tools/reports/server, auth и rollout/evidence/gate. Строки в giant shared files не считались автоматически P114.

| Triggered surface | Required lens | Selected / completed | Missing coverage blocker |
|---|---|---|---|
| Module/persistence/runtime ownership | Architecture | execution-truth + Rust architecture rubric, Completed | Нет |
| Retry/crash/cancel/queue/claim | Reliability | execution-truth + Rust reliability rubric, Completed | Нет |
| MCP/ACP schemas, grants, consumers | API contract | API, Completed | Нет |
| Auth/parser/private data/fs/subprocess | Security | Rust security, Completed | Нет |
| Migration/metrics/flags/readback/rollback | Observability-rollout | OPS, Completed | Нет |
| Comparative timing, JSON/object-store/writer | Performance | Rust performance, Completed | Нет |
| Product thresholds | Metric/decision analysis | Root contract + performance protocol pass, Completed | Нет отдельного mandatory product assignment |
| Apple UI keyword suggestions | UI/UX | Rejected: нет P114 UI change | Не требуется |

Отсутствующего обязательного lens нет. `Not Ready` вызван конкретными gaps/findings и красным gate, а не непроведённым security review.

## Security-Sensitive Diff Hard Gate

**Triggered: yes. Independent pass: completed.** Helper `security_sensitive_diff.py` выполнен с тем же bounded owner list; exit 0. Он определяет необходимость проверки, а не безопасность.

Triggers: `auth`, `public_ingress`, `parser_boundary`, `secrets_redaction_privacy`, `filesystem_subprocess_boundary`, `dos_resource_limits`, `unsafe_crypto_dependency`. Последняя категория включает найденный unsafe/fs boundary; новый crypto defect не установлен.

Вручную проверены migration112; drafts/patch/dispatch/submissions/recovery; MCP capability/run scope; executor context/permissions/settlement; diagnostic sanitizers; semantic grants; descriptor-relative no-follow bounded filesystem reads; object-store durability и связанные P113 admission owners. Equivalent manual security scan выполнен независимо; отдельный cloud scan не использовался.

**Verdict:** Critical/Major не обнаружены; **SEC-001 Minor / High** остаётся открытым. Уменьшенная достижимость при fixture-only admission не отменяет обещание redaction. Security pass не заменяется зелёными тестами.

## Track 1 — requirement summary

Всего **50** атомарных требований: **26 Implemented**, **16 Partially Implemented**, **7 Missing**, **1 Not Verifiable**, **0 Out of Scope**. Семь Missing дают `Overall Conformance = Not Implemented` по правилам skill; это не утверждение об отсутствии полезной реализации вообще.

Таблица содержит source, normalized status, тип доказательства, implementation mapping и gap. `tests-run` в этом аудите означает выполненные части свежего gate; для последующих частей используется `tests-found`. Архивные результаты явно отделены ниже.

## Track 1 — detailed REQ audit

| REQ | Обязательство | P114 строки | Status | Evidence type(s) | Mapping / evidence | Gap / note |
|---|---|---|---|---|---|---|
| REQ-001 | Область refine: три выхода; initial draft остаётся с двумя | 15,39,87 | Implemented | code; tests-run; tests-found | compiler.rs:603–609; proposal_refinement.rs:33; binding tests (6 passed); p114_executor.rs:906 | Точная task binding отделена от initial drafting. |
| REQ-002 | Сохранение исходных байтов submission до проверок контрактов | 15,49 | Implemented | code; tests-found | workflow_records.rs::candidate; executor.rs:16163; submissions.rs::submit; p114_executor.rs:823,932 | Долговечный object store и original task manifest; разбираемый envelope сохраняется до contract acceptance. |
| REQ-003 | Неизменяемые root/children и отдельный amend от submit | 23 | Implemented | migration; code; tests-run | migration112; drafts.rs:356–400,519–637; db p114_workflow_drafts (23 passed) | Текущая приватная вершина не меняет accepted generation. |
| REQ-004 | Полное основание: run/source/task/pass/input versions и SHA-256 | 27,33 | Implemented | code; tests-run | drafts.rs:23–45,210–303; db tests:939,1012,1069 | Проверяются также ранее отсутствовавшие обязательные входы; одинаковые имена не заменяют read set. |
| REQ-005 | Версионированный запрос и staged receipt с lineage/parent hashes | 28–29 | Implemented | schema; code; tests-run | drafts.rs:95–150; repair_prompt; db tests:377 | Owned types содержат обязательные identities и hashes; publication receipt отделён. |
| REQ-006 | MCP amend с WorkflowOutputsSubmit и run access | 28–29 | Implemented | code; tests-found | mcp workflow_outputs.rs:35–79; auth capability mapping; MCP p114 tests | Авторизация выполняется до обращения к приватному grant. Качество discovery — отдельный API-003. |
| REQ-007 | Replay полного запроса, конфликт старого parent, атомарный CAS | 30,77 | Implemented | code; tests-run | drafts.rs:519–679; db tests:377,783,815 | Сохраняются child и исходная квитанция; ошибка набора не меняет tip. |
| REQ-008 | Engine-owned связь successor с исходной выбранной веткой | 31–33,78 | Partially Implemented | code; tests-run; tests-found | submissions/recovery.rs:52–106; executor.rs:12600–12630,16163–16172; REL-002 | Interrupted same-item recovery связан с original source; обычный stage retry читает исходную submission и создаёт новый root. |
| REQ-009 | Запрет stale/cancelled/pass/read-set до выдачи retained bytes | 31–33,78,86 | Implemented | code; tests-run; tests-found | drafts.rs:259–303,412–445; db tests:567,939,1012; p114_executor.rs:979,1081 | Проверяется активный claim и точное основание; недостающая связь обычного retry учтена отдельно в REQ-008. |
| REQ-010 | JSON patch к копии, реальные diff, sequential array re-resolution | 16,35,81 | Implemented | code; tests-run | patch.rs; db tests:474,510,685,747 | Общий repository умеет logical_item и защищает соседние поля, когда такой scope выдан. |
| REQ-011 | Штатные grants замечания/coverage привязаны к логическому ID | 35,81 | Partially Implemented | code; tests-run; tests-found | proposal_semantic_checks.rs:102–143,594–635; API-001 | Native planner выдаёт fixed numeric paths с logical_item=None; generic patch proof не доказывает правильность этих grants. |
| REQ-012 | Однозначная Markdown-замена с hash диапазона | 35,81 | Implemented | code; tests-run | patch.rs; db tests:634,747 | Неоднозначный диапазон и неуспешный test отклоняются без child. |
| REQ-013 | Адресная правка безопасно адресуемой ошибки формы | 15–16,35 | Partially Implemented | code; tests-run; tests-found | proposal_draft_repair.rs:23–98; contracts.rs:274–279; API-002 | Штатно поддержан только add отсутствующего верхнего поля; существующая неправильная форма coverage остаётся без grant. |
| REQ-014 | Source-pinned semantic checker: witness, версия, все три hashes | 17,82–83 | Implemented | code; tests-run | proposal_semantic_checks.rs:478–555,594–608; semantic unit tests (9 passed) | Два зарегистрированных архивных ID связаны с exact backlog/evidence/checker hashes; это не универсальный checker. |
| REQ-015 | После изменения перепроверить все обещания и сохранить passing checks | 17,41,82–83 | Implemented | code; tests-run; tests-found | proposal_semantic_checks.rs::apply_validation; executor.rs:16290–16309,16490; p114_executor.rs:1488 | Версия и before/after checks сохранены на exact revision; scope error REQ-011 остаётся открытой. |
| REQ-016 | Неизвестный/неподходящий checker оставляет независимое ревью | 17 | Implemented | code; tests-run; log-or-trace | proposal_semantic_checks.rs:478–483; semantic unit tests; author-trials.json | Отсутствие checker не превращается в fabricated semantic pass. |
| REQ-017 | Две короткие попытки на defect внутри workflow/provider budget | 19 | Partially Implemented | migration; code; tests-run | migration112:54–59; drafts.rs:500; executor.rs:16223; REL-003 | Один cap=2 на весь root/цикл; per-defect ledger и frozen budget contract не реализованы. |
| REQ-018 | Каждый отказ расходует попытку; retry/key/session не обнуляют расход | 19 | Partially Implemented | code; tests-run; tests-found | drafts.rs:565,615; db tests:474–505; executor.rs:12600,16163; REL-002/003 | Grant reservation переживает restart; failed MCP amendments могут повторяться в одном grant, а обычный stage retry создаёт новый budget head. |
| REQ-019 | Потерянный ответ сверяется до нового provider send | 19 | Implemented | code; tests-run; tests-found | drafts/dispatch.rs::reserve_provider_send/reconcile_provider_sends; db tests:244,298,894,1101 | Durable send fence сохраняет unknown/transport outcome; повторная оплаченная отправка тем же grant не обнаружена. |
| REQ-020 | Исчерпание/смена базы/нет safe repair ведут в workflow recovery/review | 19,51 | Implemented | code; tests-found | executor.rs:16317–16341,16502; p114_executor.rs:1368,1568,1640 | Fail-closed route существует; его успешное production продолжение отдельно не доказано. |
| REQ-021 | Общая coverage exact-once проверка fresh/repaired/restored | 18,39,80 | Implemented | code; tests-run; tests-found | proposal_refinement.rs:33–125; executor validator; coverage tests (13 passed); p114_executor.rs:868 | Reject missing/duplicate/foreign/stale/unreadable backlog; initial task отделён. |
| REQ-022 | Сохранять число вхождений каждого текущего ID по категориям | 39 | Missing | code; migration | proposal_refinement.rs:75–125; executor.rs:16304–16309,16517; READY-002 | counts живёт локально; возвращаются только issues, checks не сохраняют per-ID/per-category count map. |
| REQ-023 | Сохранять external owner/evidence/condition и все grouped source IDs | 41,80–81 | Implemented | code; tests-run | proposal_refinement.rs:98–114,162–209; tests:382,417,436 | Rich claims сверяются с frozen backlog; shorthand ID ссылается на тот же принятый backlog, не переписывая его metadata. |
| REQ-024 | Ответ автора отделён от reviewer closure; transition по accepted summary | 41 | Implemented | code; tests-found | workflow_records.rs::index_accepted; review_context_settlement::record_author_coverage_tx; orchestrator transition readers | Author coverage не выдаёт себе authority закрытия. Согласованность multi-read — REQ-035. |
| REQ-025 | Заморозить exact writer readonly/API-only, старые snapshots сохранить | 47,97 | Implemented | config; code; tests-run | compiler.rs:530–611; p114_refinement_binding.rs (6 passed) | Авторская переменная не включает режим; resume восстанавливает frozen selection/binding. |
| REQ-026 | До первого запроса отказать без enforceable permissions | 47,86 | Implemented | code; tests-found | executor.rs:12795–12808,23438–23440; p114_executor.rs:887 | repair_permission_unavailable реализован; это не ошибка само по себе. |
| REQ-027 | Успешный штатный авторский P114 path с обеспеченной границей | 3,47,72–76 | Partially Implemented | code; tests-found | executor.rs:23438–23440; WriterAdapter в p114_executor.rs:95,355–375; ARCH-002 | Actual task доказан с fixture; ни один production adapter не поддерживает принудительную границу. Требуется хотя бы поддержанная штатная привязка, не обязательно все providers. |
| REQ-028 | После устойчивого staging восстановить root/child без нового author call | 49,72,76–77 | Implemented | code; tests-run; tests-found | submissions/recovery.rs; db tests:182,244; p114_executor.rs:932,1340,1397,1687 | Есть same-item recovery и owned-child staging SIGKILL proof с fixture; реальные процессы — REQ-029. |
| REQ-029 | Перед restore доказать завершение прежнего процесса и отсутствие записей | 49,76 | Not Verifiable | code; tests-found | submissions/recovery.rs:62–99; p114_executor.rs:1667–1720; ARCH-002 | Проверены cancelled/superseded DB state и readonly binding. Отдельный orphan provider process не испытывался; fixture гибнет вместе с test process. |
| REQ-030 | Старый writable snapshot удержать для write reconciliation | 51,76 | Implemented | code; tests-found | executor.rs:12812–12820; p114_executor.rs:1622 | restore_requires_write_reconciliation не ослабляет старые права задним числом. |
| REQ-031 | P079 UTF-8 limits/fences/marker replacement/truncation digest | 55,86 | Implemented | code; tests-run | proposal_refinement.rs:215–255; sanitize tests:457–510; repair tests (11 passed) | Пределы 2048/8192 относятся к итоговому отражённому контексту; raw evidence digest сохраняется. |
| REQ-032 | Редактировать чувствительное actual до отражения | 55,86 | Partially Implemented | code; tests-run | proposal_draft_repair.rs:229–265; domain/error_sanitizer.rs:17–81; SEC-001 | Обычные assignments очищаются; JSON credential или token под префиксом actual= обходят redaction. |
| REQ-033 | Приватные bytes/receipt только authorized engine/operator, safe ordinary report | 29,33,55,86 | Implemented | code; tests-found | MCP workflow_outputs.rs:61–79; drafts::read_revision; drafts/dispatch.rs::summary; reports.rs:303 | Public summary не возвращает patches/raw validator bodies; reflected credential gap отдельно REQ-032. |
| REQ-034 | API acceptance: revision/index/execution/work completion в одной tx | 59,84 | Partially Implemented | code; tests-found | executor.rs:18940–19095; work_items.rs:1989,2031–2032; REL-001 | Generation/index/agent/claim atomic; work item завершён позже другой транзакцией. Repaired settlement не распознаётся startup sweep. |
| REQ-035 | Каждая читательская операция закрепляет одно generation для трёх outputs | 18,59,85 | Partially Implemented | code; tests-found | workflow_records.rs:11–17; orchestrator.rs:7361–7376,7461,7883; API-004 | read_at и provider input manifest pinned; составные orchestration conditions вызывают latest независимо. |
| REQ-036 | Файловый provider пишет только private attempt paths включая direct_file_ref | 63,68,84 | Missing | code; tests-found | compiler.rs:549–552; workflow_bundle.rs:1–3; p114_file_control_crash.rs:179–181,657; ARCH-001 | Реальный файловый producer route не подключён; system fixture не заменяет writer/direct_file_ref. |
| REQ-037 | Immutable filesystem catalog/manifest устойчивы до принятия SQLite | 63–64 | Missing | code; tests-found | workflow_bundle.rs:84–112; ARCH-001 | Helper начинает с уже accepted generation и только затем пишет файлы; это post-accept export, не promised pre-commit staging. |
| REQ-038 | Файловое принятие manifest/producer/claim/inputs/work completion одной tx | 64,84 | Missing | code; tests-found | workflow_bundle.rs:84–93; p114_file_control_crash.rs::commit_indexed; ARCH-001/REL-001 | Native file acceptance owner отсутствует; standalone producer fixture не исполняет stock task/claim routing. |
| REQ-039 | Pointer после commit, durable hold, startup export/index repair, idempotency | 65,84 | Partially Implemented | code; tests-found | workflow_bundle.rs:113–158; p114_file_bundle.rs; p114_file_control_crash.rs:556,621 | Библиотечная durability и same-generation export есть; runtime recovery caller не подключён. |
| REQ-040 | Legacy/review/index/reconciliation readers используют один manifest/root | 66–68,85 | Missing | code; tests-found | workflow_bundle.rs::pin_file_bundle; orchestrator.rs:7870; test-only ConsumerOperation:583–617; ARCH-001 | Имена реальных readers в тесте — adapters; production consumers продолжают независимые path reads. |
| REQ-041 | Полные crash-cut и crossing-publication acceptance на настоящих путях | 76–86 | Partially Implemented | tests-found; log-or-trace | p114_executor.rs; p114_file_control_crash.rs; p114_file_bundle.rs; REL-001/ARCH-001 | Staging и helper cutpoints покрыты; repaired-acceptance crash, реальные consumers и orphan process — нет. |
| REQ-042 | Парный протокол primary3/P106-R4, пять вариантов, одинаковая слепая рубрика | 79,89 | Partially Implemented | config; benchmark-found; log-or-trace | registered-protocol-v2.json; model-study-summary.json; grader-protocol-deviation.json; PERF-001 | 17 author requests выполнены; comparator arms historical, registered grader 0 valid/31, supplementary audit не заменяет регистрацию. |
| REQ-043 | Полный charged time: prefix/reject/read/retry/validation/publication; engineering отдельно | 11,79,89 | Partially Implemented | code; benchmark-found; log-or-trace | acceptance.py::run_arm; model-study-summary.json:339–370; README:143–146; PERF-002 | Prefix/reject accounting есть; native publication/seed reads и инженерное время не измерены полностью. |
| REQ-044 | Решение HOLD при отсутствии extra full/time/coverage доказательств | 89,95 | Implemented | benchmark-found; log-or-trace | model-study-summary.json:319–370; independent-blind-audit.json; README:129–134 | Отрицательный результат честно HOLD: 0 extra full, 936.66s > historical 848.62s. Положительный эффект не объявлен. |
| REQ-045 | Heldout с другими дефектами перед включением по умолчанию | 89 | Partially Implemented | benchmark-found; log-or-trace | author-trials.json; model-study-summary.json; README:111–112 | Два heldout исследованы: targeted не выдаёт grant; успешное переносимое улучшение не доказано. Default не включён, отрицательный результат сам по себе не bug. |
| REQ-046 | Собственная декларация и отрицательные fixtures; aliases один behavioral gate | 93,95 | Implemented | config; code; tests-run | p114-rollout-contract.json; validate-p114-fixtures.py; test-gate.sh:12841–12864 | Aliases зарегистрированы; синтетическая схема/negative parity исполняется. Свежий полный gate не завершился — READY-001. |
| REQ-047 | Восемь declared metrics реально instrumented/readable | 93; sidecar:20–30 | Missing | config; code | rollout_contract_preflight.rs:757–760; drafts/dispatch.rs:282; OPS-001 | Declared names не имеют runtime emitters. Partial proposal_drafts summary не заменяет metric contract. |
| REQ-048 | Executable P114 initial HOLD/preflight и одинаковое решение четырёх lanes | 93–95 | Missing | code; config; tests-found | compiler.rs:539–589; rollout_contract_preflight.rs:951–985; validate-p114-fixtures.py:42–85; OPS-002 | YAML opt-in не проверяет P114 receipts; generic lint Release и fixture JSON parity не являются P114 admission/readback. |
| REQ-049 | Заморозить режим/транспорт/права/бюджет; disable только для новых runs | 97 | Partially Implemented | code; config; tests-run; tests-found | compiler.rs:530–611; binding tests:134–187; drafts.rs:500; OPS-002/REL-003 | Mode/permissions freeze есть, budget возникает при первом grant; полный disable→new/inflight/history сценарий не доказан. |
| REQ-050 | Аддитивная миграция, история при disable, безопасный downgrade | 97 | Partially Implemented | migration; code; tests-found | migration112; db/migrate.rs:260,305; OPS-003 | Additive schema и NewerThanBinary guard есть; populated pre-112 upgrade и P114-specific compatible downgrade/hold receipt не найдены. |

## Track 2 — routed specialist findings

Severity использует `Critical / Major / Minor / Note`; API review labels High/Medium нормализованы по реальному эффекту. Findings не меняют REQ по вкусу: привязка приведена только там, где есть прямое обещание.

### ARCH-001 — Major / High: файловый комплект не подключён к рабочим producer/consumers

Reviewer: execution-truth architecture, подтверждён API. Related: REQ-036–041; P114:63–68,84–85. Evidence: `code; tests-found`.

`workflow_bundle.rs:1–3,84–93` предоставляет экспорт уже принятого API generation. Production search `export_accepted_bundle|pin_file_bundle|PinnedFileBundle` находит определения/внутренние вызовы модуля; остальные callers — tests. `compiler.rs:549–552` запрещает targeted mode с file transport. `p114_file_control_crash.rs:179–181` использует system producer без task validation/routing; `ConsumerOperation:583–617` — тестовые adapters. Реальный `orchestrator.rs:7870` читает отдельный путь.

Следствие: library durability, no-follow reads и descriptor pin полезны, но не выполняют provider-private `direct_file_ref`, pre-commit durable catalog, atomic file acceptance, реальные legacy/review/index/reconciliation readers и startup export recovery. Reference-оговорка об ограниченном helper не снимает активный scope P114.

Action: завершить эти runtime owners либо явно передать весь оставшийся файловый scope конкретному согласованному proposal. Acceptance: штатный writer + реальные consumers; owned-child interruption во время второго private output, до commit, после commit до pointer и после pointer; crossing-publication операции возвращают один manifest/producer и одно поколение без второго продвижения.

### ARCH-002 — Major / High: успешная штатная production binding отсутствует

Reviewer: execution-truth architecture; security подтвердил ограничение. Related: REQ-027,029; P114:3,47,49,72–76. Evidence: `code; tests-found`.

`executor.rs:12804–12808` правильно требует enforceable permissions. Но `p079_provider_supports_enforced_permissions:23438–23440` разрешает исключительно `fixture`. Успешные tests используют `WriterAdapter`, а `p114_executor.rs:355–375` отключает интеграцию P113 и stock escalation policies; отдельный test:1640 подтверждает stock-policy hold.

Безопасный `repair_permission_unavailable` — реализованный guard REQ-026. Одновременно ни одна существующая production binding не завершает primary P114 flow. Предложение не требует немедленно всех providers; оно обещает рабочий штатный путь с обеспеченной границей. P112 не указан в P114 как владелец этого остатка.

Action: реализовать хотя бы поддержанную enforceable author binding и её согласованное recovery с действующими политиками либо явно закрепить ownership остатка в proposal. Acceptance: реальный frozen task, отдельный provider process, ограничение tools/files до первого запроса, один исходный author call после staging crash, proof завершения старого процесса и успешное reconciliation/continuation.

### REL-001 — Major / High: acceptance исправленного child не завершает work item атомарно

Reviewer: execution-truth reliability. Related: REQ-034,041; P114:59,84. Evidence: `code; tests-found`.

Цепочка:

1. `executor.rs::import_declared_outputs` около 18940–19095 коммитит generation/index, terminal agent и закрытый claim.
2. Исправленная revision получает `ValidOutputsFromRepair`.
3. `process_next_item:10808–10813` и production worker около 11431 завершают work item отдельно, после `process_item`.
4. Startup sweep `work_items.rs:1989,2031–2032` принимает только `valid_outputs_from_completed_execution` и `valid_outputs_from_failed_execution`.
5. Stock proposal outputs не входят в known contract IDs (`domain/artifact_contracts.rs:205–223`, `workflow_records.rs:405–408`); versioned path не создаёт file discovery diagnostics. Альтернативные sweep branches этот случай не спасают.
6. Requeue снимает старый `p058_claimed`; recovery submission требует cancelled/superseded source без accepted generation (`submissions/recovery.rs:69–75,94–97`).
7. `complete_accepted_output_attempt` вызывается уже в `process_item:11642` с новой claimed identity и не спасает прежнего принятого producer.

Crash между acceptance commit и outer completion способен вызвать автора заново, несмотря на уже принятое исправление. Это статически установленное окно, а не воспроизведённый в этом аудите crash.

Action: завершать P114 work item и attempt-bound дальнейшую работу в acceptance transaction; `work_items::complete_attempt_tx:3347` уже существует. Расширение sweep полезно, но само по себе не выполнит обещанную атомарность. Acceptance: SIGKILL после committed repaired child до outer queue completion; restart оставляет один producer/generation/AdvanceRun, без нового author call. Повторить для неизменённого root.

### REL-002 — Major / High: обычный stage retry теряет выбранного child и прежний budget head

Reviewer: execution-truth reliability. Related: REQ-008,018; P114:19,23,31–33. Evidence: `code; tests-run; tests-found`.

При `stage_attempt_number > 1` `executor.rs:12600–12630` передаёт `latest_submission_for_task`, то есть original immutable submission, не selected draft tip. Около `16163–16172` source execution сохраняется только через `recovered_execution`, установленный interrupted same-item recovery. Новый обычный stage retry использует своё source execution и получает новый root/head (`drafts.rs:303–315,383–396`). Stage retry сохраняет iteration и увеличивает attempt (`command_handler.rs:4325–4338`).

Следствие: при прежнем основании автор может получить старые неисправленные bytes, а две новые reservation возникают в другой ветке. Двойной restart того же work item в tests не проверяет этот сценарий.

Action: до выдачи retained bytes записывать engine-owned successor→original-root association и продолжать selected child/прежний ledger. Acceptance: исправить часть root, оставить следующую проверку failed, сделать штатный retry с новым execution/session/key при неизменных входах; retained hashes равны child, root один, расход не обнулён.

### REL-003 — Major / High: единица бюджета отличается от обещанного defect/attempt

Reviewer: execution-truth reliability; подтверждён OPS. Related: REQ-017–018,049; P114:19,97. Evidence: `migration; code; tests-run`.

`migration112:54–59` хранит один `grants_issued/budget_limit` на root, `drafts.rs:500` сравнивает только этот счётчик, executor использует один `for … in 0..2`. Разные defects делят две попытки; это более узкий, но отличный от обещанного per-defect контракт. `max_amendments=2` фиксируется при выдаче grant, не отдельным frozen budget object нового запуска.

Кроме того, `patch::apply` до мутаций (`drafts.rs:565`) при ошибке оставляет grant неиспользованным; окончательное consume происходит только после child (:615). DB tests:474–505 повторяют разные failed requests одним grant; MCP использует тот же repository. Одна reservation не равна расходу каждой отклонённой операции.

**Не утверждается automatic paid-call bypass:** durable provider-send fence повторную отправку тем же grant предотвращает; unknown call удерживается. Это отдельная реализованная гарантия.

Action: определить долговечный per-defect attempt ledger в общем frozen workflow/provider budget, сохранять rejected attempt outcomes и replay identity. Acceptance: два разных defects, failed MCP operations с разными ключами, restart и новая session/execution; одинаковые replay не начисляются снова, новые неудачные попытки начисляются, пределы не сбрасываются.

### API-001 — Major / High: native semantic grants не закрепляют логический ID

Reviewer: API. Related: REQ-011; P114:35,81. Evidence: `code; tests-run; tests-found`.

`proposal_semantic_checks.rs:102–143` содержит `/changes/0|1`, `/factual_claims_added_or_corrected/0|1`, `/proposal_feedback_resolution/items/0|1/resolution`. Grant:620–635 устанавливает `logical_item: None`; проверка:610–618 требует лишь существование пути. Проверка proposal ID не устанавливает принадлежность summary/coverage позиции нужному backlog item. Subsequent checker снова читает те же позиции.

Вставка/перестановка соседней записи способна изменить смысл разрешённого индекса при действительном parent/backlog hash. Generic DB logical-item test доказывает механизм, но native planner его не использует.

Action: выводить scope из pinned identity и неизменяемой связи summary/coverage с backlog; неоднозначность удерживает выдачу. Acceptance: вставка чужой записи перед целевой и перестановка во всех трёх outputs; разрешение находит прежний ID, изменение соседнего содержания/источников/ожидания целиком отклоняется.

### API-002 — Major / High: адресуемая неправильная форма поля не получает штатный repair

Reviewer: API. Related: REQ-013; P114:15–16,35. Evidence: `code; tests-run; tests-found`.

`proposal_draft_repair.rs:63–95` умеет только `add` missing top-level key. Например, `backlog_items_addressed: "A"` — parseable JSON с однозначным адресом и ошибкой array shape (`proposal_refinement.rs:75–80`), но поле существует и не входит в `missing_fields` (`contracts.rs:274–279`). На обычном pass exact archived semantic registry пуст, executor:16317–16333 прекращает repair.

Это безопасный fallback, но обещанный успех адресуемой правки неполон. Action: structured shape diagnostics и ограниченные add/replace/remove grants без вывода полномочий из свободного текста. Acceptance: обычный review pass, одна неправильная coverage shape; короткая следующая попытка исправляет только поле, создаёт child и сохраняет SHA-256 остальных outputs.

### API-003 — Minor / High: MCP discovery не описывает вложенную форму amend

Reviewer: API. Related: качество API, REQ-006 остаётся Implemented; P114:28. Evidence: `schema; code; tests-found`.

`mcp workflow_outputs.rs:35–57` публикует `basis` и operations items как непрозрачный `object`, `output_schema=None`. Runtime:66–67 десериализует строгие owned types. Discovery допускает `basis:{}`/`operations:[{}]`, которые сервер отвергает; клиент не узнаёт обязательные fields/discriminator/receipt.

Action: закрытая versioned schema basis, oneOf операций и receipt из owned contract. Acceptance: valid examples проходят schema и serde; unknown kind/extra/missing fields отклоняются согласованно. Это specialist contract-quality finding, не придуманное требование proposal обязательно публиковать конкретный JSON Schema generator.

### API-004 — Major / High: составная orchestration operation не закрепляет generation

Reviewer: execution-truth architecture/API lens; root проверил actual readers. Related: REQ-035; P114:59,85. Evidence: `code; tests-found`.

`workflow_records.rs::latest:11–17` каждый раз получает новый current generation. `orchestrator.rs::evaluate_condition_classified:7361–7376` вычисляет части одного условия последовательно; `evaluate_artifact_exists_classified:7461` и `read_artifact_json:7883` независимо вызывают latest. Общего operation-level pin нет.

Сам `read_at(generation)` корректен и provider input manifest закреплён. Однако publication между двумя чтениями составного условия может соединить сведения разных комплектов. Action: передавать один read context/generation через всю операцию. Acceptance: приостановить реальный condition/review reader после первого output, принять следующее поколение, продолжить; операция видит только старый комплект, следующая — новый.

### SEC-001 — Minor / High: malformed identity отражает credential под actual=

Reviewer: Rust security. Related: REQ-032; P114:55,86. Evidence: `code`; синтетический статический trace, отдельный regression test в аудите не добавлялся.

`proposal_draft_repair.rs:229–265` сериализует actual. Для `basis.run_id={"api_key":"P114_SYNTHETIC_SECRET"}` получается `actual={"api_key":"P114_SYNTHETIC_SECRET"};`. `domain/error_sanitizer.rs:17–81` не распознаёт quoted JSON assignment; проверяет первый separator и key `actual`. Аналогично `actual="sk-P114-SYNTHETIC";` обходит token `starts_with("sk-")`. Затем `sanitize_diagnostics` и `repair_prompt` возвращают значение.

Fences/byte limits не редактируют секрет. Minor обусловлен текущим fixture-only admission, а не выполнением privacy contract. Action: структурно редактировать actual до сериализации либо не отражать malformed identity. Acceptance: sk-/ghp_ strings, objects/arrays с api_key/token/password отсутствуют в prompt и сохранённой обработанной диагностике; исходный digest, fences и limits сохранены.

### OPS-001 — Major / High: восемь объявленных метрик не instrumented

Reviewer: observability-rollout. Related: REQ-047; P114:93, sidecar:20–30. Evidence: `config; code`.

В runtime/control-plane и scripts нет emitters восьми declared names: admissions, author calls, repair attempts, recovery reuses, publications, holds, end-to-end duration, checker development/maintenance duration. Generic preflight:757–760 лишь пишет `declared_operational_metric:<name>`.

`drafts/dispatch.rs::summary:282` и `reports.rs:303` полезно показывают per-run revisions/grants/dispatches и длительности отдельных repair calls; это не весь metric contract.

Action: instrument фактических владельцев с durable no-double-count semantics; для engineering time определить ingest/readback. Acceptance: success, rejected patch, restart/reuse, publication и hold дают действительные значения; replay их не удваивает; gate проверяет эмиссию, не наличие строк.

### OPS-002 — Major / High: собственный P114 HOLD/preflight и реальные четыре проекции отсутствуют

Reviewer: observability-rollout. Related: REQ-048–049; P114:93–97. Evidence: `code; config; tests-found`.

`compiler.rs:539–589` принимает YAML `targeted_v1` и ставит marker, `executor.rs:11723–11727` включает режим по marker без P114 behavioral/trial receipts. Generic `rollout_contract_preflight.rs:951–985` превращает успешный lint в Release; P114 hold_conditions не вычисляются. Projection helper:3192 умеет отдать stored check, но P114 не создаёт единый check по своим доказательствам.

`validate-p114-fixtures.py:42–85` сравнивает четыре JSON объекта внутри fixture. Это не readback одной actual admission через run_report/MCP/release_receipt/GraphQL. Stock workflow не включён по умолчанию; finding касается явного opt-in без обещанного допуска.

Action: единый engine-owned P114 evaluation/admission с bounded hold reasons; проверка до нового допуска, проекция одного сохранённого decision во все реальные lanes. Acceptance: missing/stale/tampered trial/gate receipts удерживают opt-in до dispatch; допустимый набор даёт один decision в четырёх каналах; authorized disable останавливает новые runs и сохраняет frozen mode/history начатых.

### OPS-003 — Note / High: migration owner есть, populated upgrade proof отсутствует

Reviewer: observability-rollout. Related: REQ-050; P114:97. Evidence: `migration; code; tests-found`.

Migration112 аддитивна; `db/migrate.rs:260` делает backup, :305 отвергает NewerThanBinary. Разрушительной обратной миграции нет. P114 tests создают свежую БД через create_pool; отдельного filled pre-112 upgrade receipt нет.

Action/acceptance: заполнить прежнюю БД accepted generations, применить112, проверить прежние bytes/IDs/readback и новую private history; проверить понятный safe downgrade отказ или documented compatible hold/finish path. Отсутствие этого конкретного proof не объявляется доказанной потерей данных.

### PERF-001 — Major / High: полный matched comparative protocol не выполнен

Reviewer: Rust performance. Related: REQ-042,045; P114:89. Evidence: `config; benchmark-found; log-or-trace`; benchmark-run в аудите нет.

Contemporary arms — format regeneration/amendment и substantive targeted. Links control, retained без semantic retry, new reviewer и text criterion импортированы из historical результатов (`registered-protocol.json:18,311`, `acceptance.py:380`). Historical response cap 6144 отличается от fresh 32768. Документы это честно маркируют, но заявленное повторное сравнение вариантов на общей frozen конфигурации не завершено.

Registered grader: 6 calls, 3 candidate assessments, 0 valid, 28 оставшихся не выполнены. Supplementary audit 31 labels/23 packets не заменяет зарегистрированное измерение.

Action: сохранить v5 и зарегистрировать отдельный matched опыт с одинаковыми settings/starting hashes/rubric/order; P106-R4 отдельно. Acceptance: собственные charged times/calls/валидные blind grades каждого варианта, guardrails и heldouts. **Отрицательный результат и итог HOLD допустимы**; положительный выигрыш не требуется для честного завершения исследования.

### PERF-002 — Major / High: total cost исключает обещанные участки

Reviewer: Rust performance. Related: REQ-043; P114:89. Evidence: `code; benchmark-found; log-or-trace`.

`acceptance.py::read_case:186` читает и проверяет seed до arm timer (:552,625). Timed replay — offline интерфейс (`p114_acceptance_replay.rs:1`), native DB amendment/daemon acceptance/publication не выполняет; `publication_scope:434` это ограничивает. README:143–146 прямо указывает, что инженерное время создания/сопровождения checker не измерено. Gate 263.66s и binary prep77.81s его не заменяют.

Action: измерять от загрузки пакета до native amendment/validation/durable publication и согласованного readback; engineering вести отдельным измерением. Acceptance: breakdown prefix/read/rejected calls/retry/validation/acceptance/publication и отдельный engineering total либо явно unknown. Нынешние значения полезны для ограниченного опыта, но не полного обещанного cost gate.

### PERF-003 — Minor / High mechanism, unmeasured latency: object I/O внутри общего writer

Reviewer: Rust performance. Related: resource/architecture quality, без отдельного invented REQ. Evidence: `code`.

`drafts.rs:362,475,574,687` открывает queued BEGIN IMMEDIATE; `read_conn:331 → objects::content:138` может читать external bodies и вычислять SHA-256 внутри общего write slot (`db/writer.rs:1311`). Bundle допускает до64MiB. Подготовка новых durable objects вынесена наружу, но чтение parent осталось.

Action: prefetch/verify immutable bodies до writer, внутри повторно сверять claim/tip/basis/hashes; либо проверенный scoped cache. Acceptance: paused external read не удерживает несвязанную запись; race/CAS tests сохранены, writer residency измерена для больших bundles. Измеренное native slowdown не заявляется.

### READY-001 — Major / High: свежий canonical gate красный в общем checkout

Reviewer: root readiness gate. Related: current verification; Track 1 не понижен только из-за соседней ошибки. Evidence: `tests-run; log-or-trace`.

Fresh `proposal-114` завершился exit101 после64passed: `E0521`, `db/src/repos/review_context/capture.rs:71`, borrowed query escapes method and requires static lifetime при `sqlx::query_scalar(...).fetch(conn)`. Ошибка находится в соседнем P113 owner; аудит не приписывает её production-логике P114 и не исправляет код в read-only режиме.

Action: восстановить компилируемость общего tree и повторить canonical gate на закреплённом дереве после исправления P114. Acceptance: exit0, все gates/tests завершены на том же tree, сохранённый log/source digest. Предыдущий green receipt не заменяет этот результат.

### READY-002 — Major / High: незавершённый scope не имеет согласованного follow-up owner

Reviewer: root full-implementation tail gate. Related: все non-Implemented REQ, особенно REQ-022. Evidence: `proposal; code; config; tests-found`.

Coverage count map существует только локально (`proposal_refinement.rs:75–125`), а record_checks сохраняет issues/summary/hashes без per-ID counts (`executor.rs:16304–16309`). Другой отсутствующий scope перечислен ниже. Ссылки на P117 target mode, P113 source contract, P109 advisory checks и общие reference limitations не передают эти обещания отдельному follow-up.

Action: завершить остаток P114 либо явно согласовать decomposition/ownership в конкретном proposal. Acceptance для counts: persisted per-current-ID/category counts для fresh/repaired/restored, в том числе zero/duplicate/foreign cases; для остальных — критерии соответствующих findings. До этого полный P114 нельзя считать Implemented/Ready.

## Residual Scope / Follow-up Ownership

Все перечисленные пункты блокируют **полную conformance/readiness** P114. Они не означают, что безопасный эксперимент обязан дать положительный эффект.

| Residual scope | REQ | Owner сейчас | Block / что закрывает |
|---|---|---|---|
| Successor→selected child/root и неизменный расход при обычном retry | 008,018 | P114; named follow-up отсутствует | Да; REL-002 integration |
| Native logical identity; shape repairs | 011,013 | P114 | Да; API-001/002 |
| Per-defect/frozen budget и rejected amendment accounting | 017,018,049 | P114 | Да; REL-003 |
| Persisted per-ID coverage counts | 022 | P114 | Да; durable count evidence, не только issues |
| Supported actual author binding и proof старого процесса | 027,029 | P114; P112 как владелец здесь не указан | Да; ARCH-002; safe denial уже закрыт отдельно |
| Credential redaction malformed actual | 032 | P114/P079 sanitizer seam | Да; SEC-001, даже при Minor current reachability |
| Atomic work completion / repaired-acceptance crash | 034,041 | P114 | Да; REL-001 |
| Operation-level API generation pin | 035 | P114 с P117 read owner | Да; API-004; ссылка на P117 не исключает P114:59/85 |
| File private provider/direct refs, durable pre-commit catalog, manifest acceptance | 036,037,038 | P114 file experiment | Да; ARCH-001 |
| Runtime pointer/index recovery и настоящие file readers | 039,040,041 | P114 file experiment | Да; ARCH-001 |
| Matched variants/registered valid blind measurement/heldout conclusion | 042,045 | P114 experiment | Да для полноты promised evidence; новый честный отрицательный итог может остаться HOLD |
| Полная native cost/engineering accounting | 043 | P114 experiment | Да; PERF-002 |
| Восемь метрик | 047 | P114 | Да; OPS-001 |
| P114 evidence-based admission, actual four lanes и disable/inflight/history proof | 048,049 | P114 | Да; OPS-002 |
| Filled pre-112 upgrade/совместимый downgrade proof | 050 | P114 + общий migration owner | Да; отсутствие proof не равно установленному data loss |

**Completed by implementation:** 26 Implemented REQ в таблице. **Deferred with explicit proposal owner:** ни одного исключённого остаточного обязательства не найдено. **Unowned residual scope:** все строки выше остаются обязательствами P114; implementation reference не может сам уменьшить Active proposal.

## Reviewer / lens scorecard

| Lens | Conformance / readiness assessment | Top risk | Confidence |
|---|---|---|---|
| Track 1 full contract | Not Implemented | 7 Missing +16 Partial +1 Not Verifiable | High для gaps |
| Architecture / execution truth | Not Ready | Реальные file/provider paths не завершены | High |
| Reliability | Not Ready | Queue acceptance gap и обычный retry reset | High static; crash не воспроизведён |
| API contract | Not Ready | Numeric semantic grants и неприкреплённая read operation | High |
| Security | Independent pass completed; 1 Minor open, нет Critical/Major | malformed actual credential reflection | High static |
| Observability / rollout | Not Ready | Нет metrics и evidence-driven admission owner | High |
| Performance / experiment | Not Ready для promised evidence; slowdown не доказан | Несопоставимый полный protocol/cost | High |
| Readiness / verification | Not Ready | Fresh gate exit101; concurrent tree | High |
| Apple UI/UX | Out of audit scope | Нет P114 UI commitments | High |

## Проверка canonical proposal gate

В этом аудите выполнено:

```bash
PYTHONDONTWRITEBYTECODE=1 \
CHAINWORKS_AUTO_CACHE_CLEANUP=0 \
CHAINWORKS_CARGO_SCCACHE=off RUSTC_WRAPPER= \
./scripts/test-gate.sh proposal-114
```

Использован canonical managed Cargo путь с внешним leased scratch. Raw cargo/local target, ручная очистка общего кэша, UI tests и live model calls не запускались.

| Часть gate | Fresh result |
|---|---|
| Declaration / synthetic negative/readback parity | Выполнена, gate продолжился |
| workflow p114_refinement_binding | 6 passed |
| db p114_workflow_drafts | 23 passed |
| db p114_bundle_tests | 1 passed |
| engine proposal_refinement | 13 passed |
| engine proposal_draft_repair | 11 passed |
| engine proposal_semantic_checks | 9 passed |
| engine copied-source-after-revocation | 1 passed |
| engine p114_file_bundle | Сборка остановилась на E0521; тесты не запущены |
| engine p114_file_control_crash / p114_executor / p114_acceptance_replay | Не достигнуты |
| mcp-server p114 | Не достигнуты |
| Итог | **64 passed; 0 executed test failures; process exit101, compile failure** |

**Tests-found vs tests-run:** существующий [final-working-tree-gate.json](../evidence/2026-12-09-p114/final-working-tree-gate.json) сообщает99passed/0failed/2ignored. OPS независимо подтвердил совпадение14 перечисленных feature-file hashes и hash прежнего log. Это полезное историческое происхождение focused результата. Receipt не закрепляет весь текущий shared tree, не покрывает отсутствующие paths и не заменяет свежий незавершённый gate. Два ignored — owned subprocess helpers, вызываемые родительскими тестами, не две просто пропущенные acceptance проверки.

Fresh log хранится вне репозитория: [p114-audit-r3-gate-20261210.log](/private/tmp/p114-audit-r3-gate-20261210.log). Отдельная свежая full workspace/Swift/UI regression не запускалась: уже установлен отрицательный verdict, есть compile blocker, UI вне scope. Успешный roll-up на таком основании не сделан.

## Проверка эксперимента и decision evidence

В этом аудите прочитаны raw protocol/author/grader/independent receipts и timing implementation; новые model/benchmark calls не выполнялись (`benchmark-found`, не `benchmark-run`).

| Наблюдение | Доказанный результат / предел |
|---|---|
| v5 author arms | 16 завершённых ветвей; 17 sent/17 responses; unknown0 |
| Format primary3 | Regeneration0/3 accepted,6 fresh calls,2578.99s; amendment3/3 accepted,3 calls,979.05s, с начисленным historical prefix |
| Format all4 | Regeneration0/4; amendment4/4. Это структурное принятие, не независимо доказанные дополнительные full |
| Substantive primary3 | 2 fresh calls; accepted0;936.66s против historical links848.62s |
| Known semantic run | Два ответа с неправильно скопированным UUID отвергнуты; child не создан |
| Другие semantic cases | Нет подходящего checker;0 calls, independent review |
| Heldout owner/source links | Targeted отказывает без grant; это безопасный отказ, не успешная обобщённая правка |
| Registered local grader | 6 requests/3 candidates/0 valid;28 remaining не выполнены |
| Supplementary independent audit | 31 labels/23 unique packets, exact ID/pointer/quote validation;0 additional full |
| Engineering time | Не измерялось; gate263.66s/binary prep77.81s отдельно, не подставлены как стоимость разработки |
| Решение | HOLD, default не включён. Порог принятия не пройден; full matched-cost evidence неполон |

Post-study UUID diagnostics и transport-error fence имеют новые native tests, но model-study v5 не повторялся после них. Старые outcomes не переписаны. Дополнительный слепой аудит поддерживает отрицательный вывод, сохраняя различие с неудавшимся зарегистрированным local measurement.

## Проверка безопасности и operational admission

Security reviewer не обнаружил Critical/Major в bounded slice; SEC-001 остаётся. Auth/run scope/grant lookup, private readback, stale/cancelled denial, real-diff patch checks и no-follow file reading проверены по коду. Безопасный provider отказ подтверждён tests-found, а не live production launch.

P114 rollout evidence сейчас состоит из декларации/negative fixture/synthetic four-lane schema, partial `proposal_drafts` report и исторического HOLD. Это не actual P114 preflight decision, не эмиссия восьми метрик и не четыре readback одного реального допуска. Поэтому отсутствие live enrollment не трактуется как выполненный rollout contract.

## Readiness checklist

| Gate | Status |
|---|---|
| Proposal state/scope доступны, <2000 строк | Да |
| Все требования атомизированы / full tail учтён | Да;50REQ |
| Independent security + matching specialist lenses | Да; все завершены |
| Native core flow integration | Частично: fixture task/source/claim tests; ни одной поддержанной production boundary |
| Crash/retry/reader unhappy paths | Частично: gaps REL-001/002, ARCH-001/002, API-004 |
| Canonical gate на стабильном audited tree/HEAD прошёл | **Нет**: exit101, tree изменялся |
| Требуемые critical tests этого аудита завершены | Нет:64passed, остальные части не достигнуты |
| Current full workspace/Swift/UI regression | NOT RUN; не требуется для отрицательного roll-up, UI вне scope |
| Privacy/permissions | Guards есть, SEC-001 открыт; production success не доказан |
| Metrics / actual admission / four real lanes | **Нет** |
| Paired experiment complete / positive promotion criteria | Evidence partial; положительный критерий не выполнен, HOLD корректен |
| Empty/loading/accessibility/localization/entitlements | N/A: новых P114 UI flows нет |
| Unowned promised scope отсутствует | **Нет** |

## Verification log

| Действие | Результат / тип |
|---|---|
| Прочитаны proposal, previous proposal routing, registry/repo overrides и affected canonical references | Выполнено; proposal/prior-review/code. Stale intake baseline с Goose не использован как current truth |
| Scope `rg`, caller tracing, numbered reads, source hashes | Выполнено; code/schema/migration/config. Нельзя считать весь dirty diff P114 |
| Security helper `--root … --base HEAD --files <21 owners> --json` | exit0; triggered categories; независимый manual pass completed |
| Surface fingerprint с тем же bounded owner list | exit0; обязательные lenses покрыты; Apple keyword false positive отвергнут |
| Independent reviewer assignments5 | Completed; read-only; specific source references проверены root |
| Fresh `./scripts/test-gate.sh proposal-114` с указанным env | exit101;64passed; E0521 capture.rs:71. E-G содержит log digest |
| Raw model-study/protocol/grade/timing inspection | Выполнено; benchmark-found/log-or-trace. Новых paid calls нет |
| `report_path.py <proposal>` | Вернул новый `…_IMPLEMENTATION_AUDIT_R3.md`; R1/R2 не перезаписывались |
| Live daemon/MCP/GraphQL/readback enrollment | NOT RUN; отсутствующий actual P114 owner не заменён synthetic fixture |
| Build-cache cleanup / source fixes / proposal closeout | NOT RUN; за пределами read-only audit |

## Final verdict and next actions

**Overall Conformance: Not Implemented. Overall Implementation Readiness: Not Ready. Reviewer Selection Reuse: Reused with delta.**

Порядок завершения:

1. Исправить atomic work completion и обычный retry lineage/budget; добавить owned-child crash непосредственно после repaired acceptance.
2. Привязать native grants к logical identity, расширить безопасные format grants, закрыть actual-value redaction и persisted coverage counts.
3. Завершить обещанные production/file producer/consumer/recovery paths и operation-level API pin либо явно согласовать конкретных follow-up owners для остатка.
4. Реализовать метрики и один evidence-driven P114 admission/readback; доказать disable/history и populated upgrade.
5. После компилируемости общего дерева завершить canonical gate на закреплённом tree. Отдельно выполнить недостающий matched full-cost protocol с исходной рубрикой; любой отрицательный результат сохранить как HOLD.

Зелёный focused gate после этих исправлений будет доказательством проверенного поведения, но не заменит ни absent runtime wiring, ни метрики, ни независимый review, ни обещанный экспериментальный протокол.

