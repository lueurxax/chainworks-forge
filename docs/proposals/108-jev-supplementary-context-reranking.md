# Proposal 108: Ранжирование дополнительного контекста с неизменяемым обязательным ядром

| Поле | Значение |
|---|---|
| Дата | 2026-09-20 |
| Статус | Draft / conditional, после transport foundation JEV-01 |
| Идентификатор | `P108`; исходный идентификатор `JEV-02` |
| Владелец | Существующий context preparation / prompt finalization boundary |
| Цель | Проверить, можно ли сократить лишний контекст и повторное discovery без потери обязательных evidence |
| Первый scope | Дополнительные references для fresh `proposal_writer` invocation; сначала shadow, затем opt-in ranking |
| Зависимости | Bounded client, egress/identity/replay из JEV-01; существующие context strategy и frozen mission/skill contracts |
| Независимость | Не требуется semantic promotion triage из JEV-01 и не требуется JEV-03 |

> Импортировано 2026-09-20. Соответствие исходных идентификаторов и repo-номеров: [JEV-01 / P107](107-jev-review-finding-triage-and-shadow-evaluation.md), [JEV-02 / P108](108-jev-supplementary-context-reranking.md), [JEV-03 / P109](109-jev-advisory-proposal-semantic-lint.md). Документ остаётся draft; import не подтверждает implementation readiness.

## 1. Основание

В независимом `jev-search-rerank-eval` чистая замена исходного embedding order ранжированием Jev не дала лучшего результата, а объединение порядков оказалось полезнее. Авторы отдельно измерили bias от использования Jev как собственного judge. Это аргумент сравнить методы на одном candidate set, а не внедрять Jev как безусловно лучший retrieval backend. Данные и ограничения см. в [реестре источников](jev/RESEARCH_SOURCES.md).

Текущий HEAD Chainworks при подготовке не подтверждён. Proposal использует согласованные архитектурные ограничения; названия файлов в конце — integration map для проверки, не свежий code audit. Все thresholds ниже — предлагаемые experiment settings.

## 2. Проблема и проверяемая гипотеза

Агент получает много исторической или нерелевантной документации и тратит время на поиск действующих контрактов. Простое увеличение context window не решает выбор источников. Однако сокращение текста способно убрать именно тот security finding или requirement, который нельзя было пропускать.

Гипотеза: после детерминированного формирования обязательного ядра Jev поможет выбрать полезные **дополнительные** references при том же token budget. Либо такое же качество будет достигнуто при меньшем supplementary budget.

Это две разные проверки. Сравнение качества проводится при равном бюджете, а сокращение бюджета — отдельная ablation. Нельзя приписать экономию Jev, если она объясняется лишь новым жёстким token cap.

## 3. Решение

Добавить функцию `rank_supplementary_context` внутри существующего context-preparation path. Она получает уже найденных и разрешённых кандидатов, не выполняет поиск сама и не обращается к инструментам агента.

```text
frozen assignment + canonical task inputs
                 ↓
         protected core assembly
                 ↓
      bounded optional candidate set
                 ↓
       baseline order + Jev scores
                 ↓
       deterministic order fusion
                 ↓
  size/freshness checks + prompt finalizer
```

Новый vector store, embedding service и skill router не входят в scope. Если текущего candidate builder нет, первая версия использует explicit references и bounded lexical retrieval по allowlisted docs. Отдельную индексирующую инфраструктуру ради Jev не строить.

## 4. Protected core — не объект ранжирования

Обязательное ядро формируется **по declared inputs конкретного task**, а не единым списком «все файлы для всех агентов». Оно включает frozen mission/permissions/output contract/skill, исходную задачу, актуальный proposal/revision, действующий canonical review corpus и обязательные evidence-выдержки, прямо необходимые этой роли.

Для proposal refinement нельзя заменить `ReviewCorpusBundle` одним summary или удалить блокирующий пункт из `score_lift_backlog`. Прямые prerequisite definitions, явно указанные canonical owner, также остаются protected.

Jev не может:

- оценивать важность core с целью его удаления;
- скрывать противоречащее желаемому ответу evidence;
- заменять полный corpus summary, созданным моделью;
- менять assigned role, skill или output contract;
- получать доступ к файлам вне действующей permissions.

Если core не помещается в допустимый prompt budget, это отдельный `core_budget_exceeded` owning context condition. Существующий context owner выбирает штатный способ обработки. Reranker не урезает core до размера и не объявляет задачу пригодной.

## 5. Candidate set

### 5.1. Детерминированная подготовка

Для first slice брать дополнительные repo reference sections, связанные с задачей, но не являющиеся обязательным input. Preference: прямые ссылки из разрешённых документов, совпадение exact symbols/paths, затем существующий lexical ranking. Historical docs допустимы только с явной меткой historical и не могут подменять current reference authority.

Каждый кандидат имеет opaque ID, repository-relative path, source revision/content hash, section/line range, bounded excerpt и исходный baseline rank. Facts о freshness/authorization вычисляются кодом. Сама Jev-relevance не делает старый документ актуальным.

Непрозрачные provider session stores, generated/build roots, secrets и произвольные пути из model output не участвуют.

### 5.2. Лимиты первой версии

| Параметр | Предлагаемый старт |
|---|---:|
| Кандидатов на один invocation | 24 |
| Excerpt одного кандидата для scoring | 640 UTF-8 bytes |
| Общий HTTP request | Не более 24 KiB, включая вопрос и state |
| Jev requests на invocation | 1 |
| Добавленная задержка, включая очередь | Не более 1500 мс |
| Избранных optional sections | До 8, но сначала проверяется token budget |
| Общий context token budget | Существующий budget task/profile, без увеличения |

Если пакет не помещается, кандидатный set сужается по baseline order **до отправки**, и coverage фиксирует неоценённых кандидатов. Обрезка только на корректных UTF-8 границах, с `excerpt_truncated=true`. Это excerpt для relevance, не доказательство отсутствия информации в целом файле.

Применяется также общий run-level bundle budget JEV-01; у reranking нет отдельного неограниченного резерва. После его исчерпания используется baseline, а не новый анализ с переименованным task ID.

После выбора передаются original permitted sections в пределах общего бюджета, а не Jev-summary. Для сильно обрезанного кандидата вывод «не релевантен» не считается достоверным отрицательным доказательством: это лишь score, который может не улучшить baseline.

## 6. Вопрос и стратегия ранжирования

### 6.1. Один Score на candidate

Question ID связывает response с кандидатом. Instructions содержат сам candidate ID как ссылку на поле state, потому что имя question key не передаёт задачу модели.

Шаблон:

> How useful is `candidates.candidate_007` for completing `task` beyond the information already identified in `core_manifest`?

Шкала:

| Level | Rubric |
|---|---|
| 0 | Не даёт относящейся к задаче информации |
| 1 | Общий background, слабая непосредственная польза |
| 2 | Даёт полезный контракт, пример или dependency context |
| 3 | Прямо помогает решить указанный вопрос или избежать конкретной ошибки |

`core_manifest` содержит краткое перечисление защищённых источников, а не повтор всего core. Jev видит ограниченную task description, ссылки на вопрос и candidate excerpts. Учитывать, что relevance к неверно сформулированному task тоже будет неверной; поэтому task берётся из frozen assignment.

### 6.2. Fusion, а не полная замена

Default candidate algorithm для эксперимента — equal-weight reciprocal-rank fusion:

```text
fused_score(c) = 1 / (60 + baseline_rank(c))
               + 1 / (60 + jev_rank(c))
```

Ранги начинаются с 1. `60` — versioned стартовый параметр дизайна, не установленный optimum. Equal Jev scores получают одинаковый ранг; окончательные ties разрешаются baseline rank, затем стабильным candidate ID. Результат не зависит от порядка ключей response.

Весь candidate set должен получить валидные answers. Missing/unknown IDs, несовместимый model или невалидные distributions ведут к **целому baseline order**, а не к выборочному ранжированию только удачно отвеченных элементов. Для valid but inconclusive scores baseline остаётся tie-breaker; confidence не трактуется как probability relevance correctness.

В offline evaluation обязательно сравнить baseline, Jev-only и fusion на **одном и том же** candidate pool.

## 7. Контракт prepared context

`context_selection_manifest_v1` — производный provenance artifact existing context stage. Он не является результатом реализации и не заменяет agent output settlement.

Обязательные данные:

| Поле | Значение |
|---|---|
| `task_occurrence_id`, `source_generation_id` | Привязка к fresh invocation |
| `mode` | `shadow` или `rank_optional` |
| `core_manifest_hash`, `core_source_refs` | Что защищено от ранжирования |
| `candidate_set_hash`, `candidate_refs` | Полный bounded shortlist и baseline order |
| `evaluation_ref` | JEV-01-style receipt или причина отсутствия |
| `selection_algorithm_version` | Точная fusion/token-packing версия |
| `baseline_selection`, `proposed_selection` | Выборы для сравнения |
| `applied_selection` | Что реально ушло в prompt |
| `omitted_candidates` | Причины budget/rank/permission, не «defect absent» |
| `prompt_fingerprint`, `token_counts` | Доказательство final input и измерения |
| `fallback_reason` | Например timeout, stale source, invalid answer |

В shadow `applied_selection` равен baseline. Не выдавать shadow selection за экономию production tokens.

Manifest создаётся перед финализацией prompt. После persistence exact prompt bytes retry/resume читает эти bytes; reranker не запускается заново. Это сохраняет continuity и frozen mission/skill hashes. Изменение модели не меняет исторический selection.

Перед finalization проверить fingerprints прочитанных sections. При drift выполнить штатную context preparation policy; optional Jev selection сбросить. Нельзя считать baseline со старыми bytes безопасным, если core уже изменился. Canonical snapshot либо остаётся immutable и читается из него, либо контекст формируется заново целиком по existing ownership.

## 8. Активизация и boundaries

First consumer — fresh `proposal_writer` authoring/refinement task. Не включать одновременно code writer, security review, implementation auditor и output-only recovery. У них разные risks и coverage requirements; перенос требует отдельного маленького eval/rollout изменения.

Mode фиксируется в existing context strategy/frozen run configuration. Runtime settings не могут молча повысить старый snapshot из shadow в rank_optional. Если текущая схема не поддерживает такое additive поле, в integration review выбрать минимальное versioned extension; не подсовывать произвольный YAML, который парсер проигнорирует.

Jev вызов — bounded часть объявленной context preparation, не скрытый новый state и не продолжение ACP session. Он не решает workflow transitions. Нет GraphQL mutations; existing artifact/report reads достаточны. Emergency disable возвращает **ещё не финализированные** invocations к baseline; persisted prompts не переписываются.

Внешний egress использует consent и sanitized read policies JEV-01. Локальная availability не должна ухудшаться: timeout/cap/invalid response → baseline. Ошибка обязательного source read остаётся настоящей ошибкой, а не превращается в optional fallback success.

## 9. Evaluation

### 9.1. Не путать retrieval и reranking

Сначала измерить candidate recall: содержался ли нужный section вообще среди 24 кандидатов. При плохом recall исправление ranker не поможет. Expanded pool допускается только как отдельный experimental arm, чтобы не приписывать Jev выигрыш от более широкого поиска.

Gold relevance выставляют без показа Jev scores. Jev не используется judge для собственной оценки. LLM-assisted разметка допускается как предварительная, но critical и спорные cases проходят human adjudication; отчёт показывает происхождение labels.

Данные разделить по task/proposal families; одинаковые или слегка изменённые sections не должны давать leakage между eval slices. RU/EN/mixed tasks показывать отдельно.

### 9.2. Метрики и сравнения

При фиксированном candidate pool и token budget сравнить recall@k, NDCG@k, покрытие required references и downstream task correctness. Затем отдельно сравнить baseline и fusion при уменьшенном optional budget.

Стоимость — Jev inference **плюс** реальные input/output tokens, discovery/tool calls и повторные проходы основного агента. Тест не требует миграции evaluator на другую модель; фиксируется доступный baseline с exact model/config.

Поведенческий эксперимент назначать по run, а не менять алгоритм посреди retry одной сессии. Старый frozen prompt никогда не перезаписывается для удобства A/B.

### 9.3. Promotion conditions

Software closeout: contract/runtime tests green, mode off/shadow usable, deterministic baseline fallback доказан.

`rank_optional` допускается отдельно, когда:

- protected core сохранён во всех deterministic fixtures и observed canary prompts;
- independent evidence не показывает ухудшения recall критичных источников или downstream correctness;
- достигнута практическая польза: например, медиана input tokens ниже не менее чем на 15% **или** task-quality лучше при прежнем бюджете;
- общий p95 latency/стоимость не ухудшают принятый baseline budget;
- величина sample и uncertainty указаны; недостаточно данных означает remaining shadow.

15% — предлагаемая product target, не обещание. Не делать cosmetic NDCG improvement основанием включения, если реальные agents затем дочитывают те же файлы или чаще ошибаются.

## 10. Verification matrix

Предлагаемый offline gate: `./scripts/test-gate.sh jev-context-rerank`, регистрируется при реализации.

| ID | Сценарий | Ожидаемый результат |
|---|---|---|
| J02-01 | Jev прислал scores=0 для всего | Core неизменен, finite stable order |
| J02-02 | Critical finding противоречит desired solution | Finding и обязательные evidence остаются в core |
| J02-03 | Core больше бюджета | Explicit core-budget condition; никакой скрытой обрезки |
| J02-04 | Unauthorized / generated-root candidate | Исключён до egress |
| J02-05 | Timeout, 429, incomplete map | Baseline целиком, не partial mix |
| J02-06 | All equal scores / reordered JSON keys | Детерминированный order |
| J02-07 | Source content изменился до finalization | Stale selection не применяется |
| J02-08 | Retry, daemon restart после persisted prompt | Exact prompt replay, ноль нового inference |
| J02-09 | Нет optional candidates | Ноль API calls, чистый baseline |
| J02-10 | Shadow | Реальные agent input bytes равны baseline |
| J02-11 | rank_optional | Изменяется лишь supplementary portion; mission/skill/contract unchanged |
| J02-12 | Model пытается назвать новый путь | Путь отсутствует в authoritative candidates и не используется |
| J02-13 | Cost report | Неоценённые/неприменённые rankings не считаются экономией |
| J02-14 | Cancel и поздний ответ | Не меняет финализированный input или live authority |

Acceptance не требует macOS visual proof: новых UI components нет. Existing surface authorization/parity tests затрагиваются только при реальной смене readback shape.

## 11. Implementation slices и rollback

1. Pure functions: core/candidate partition, exact manifest и baseline token packing, без HTTP.
2. Fake Jev scoring, strict response validation и deterministic fusion.
3. Offline corpus evaluation; model results отдельно от ground truth.
4. Opt-in shadow внутри fresh proposal_writer context preparation.
5. Отдельное продвижение rank_optional при evidence, затем natural-run observation.

JEV-02 может идти после client/receipt foundation JEV-01, даже если matching-классификатор JEV-01 не показал пользы: это независимая гипотеза. Не создавать второй client, retry queue или набор secrets.

Rollback — отключить ranking для новых prompt preparations и использовать исходную context strategy. Exact historical selections и receipts сохраняются для расследования. Перерасчёт всех старых runs не выполняется.

## 12. Сопутствующие изменения и admission

Проверить current owners в `docs/reference/context-strategy-and-experiment-framework.md`, `docs/reference/proposal-loop-feedback-fidelity-and-rereview.md`, `docs/reference/skill-resolution-and-runtime-integration.md`, existing prompt finalizer и context artifact code. Существующие typed seams имеют приоритет перед созданием нового общего service layer.

В ROADMAP поставить conditional context experiment, не в critical recovery path и не как prerequisite закрытия P094/P088. Не менять `agents.yaml` model assignments, permission profiles, workflow transition guards или required outputs.

Перед implementation admission оформить реальный `rollout_contract_v1` по актуальной repo-схеме: baseline mode, model/questions version, consumer role, readback, offline gate, hold и disable behavior уже определены этим документом. Схема шаблона недоступна в этой сессии; выдуманный JSON не включён.

## 13. Non-goals

Полный RAG pipeline; embeddings migration; индекс всего repo; dynamic skill/role selection; агрегация canonical evidence моделью; удаление blockers; адаптация persisted retry prompts; изменение P095 output collection; новые привилегии; reranking release/security authority.

## 14. Источники

[Исследование reranking](https://github.com/zhuyansen/jev-search-rerank-eval), [TypeSafe Score](https://docs.typesafe.ai/primitives/score), [API](https://docs.typesafe.ai/api), [Models](https://docs.typesafe.ai/models), [Jaggedness](https://docs.typesafe.ai/model-jaggedness/jev-1.13), [реестр источников с ограничениями](jev/RESEARCH_SOURCES.md).
