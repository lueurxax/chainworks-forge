# Proposal 109: Advisory semantic lint для proposal перед независимым review

| Поле | Значение |
|---|---|
| Дата | 2026-09-20 |
| Статус | Draft / conditional |
| Идентификатор | `P109`; исходный идентификатор `JEV-03` |
| Владелец | Proposal workflow / proposal evidence preparation |
| Цель | Раньше замечать несколько конкретных смысловых недостатков, не вводя новый blocking reviewer и не раздувая proposal |
| Первый scope | Offline, затем shadow; advisory warnings без нового refine-loop |
| Зависимости | HTTP/evidence/evaluation foundation JEV-01 и existing proposal revision contract |
| Независимость | JEV-02 не требуется |

> Импортировано 2026-09-20. Соответствие исходных идентификаторов и repo-номеров: [JEV-01 / P107](107-jev-review-finding-triage-and-shadow-evaluation.md), [JEV-02 / P108](108-jev-supplementary-context-reranking.md), [JEV-03 / P109](109-jev-advisory-proposal-semantic-lint.md). Документ остаётся draft; import не подтверждает implementation readiness.

## 1. Основание

В ранних опытах Every быстрые структурированные проверки текста оказались практически осуществимыми, но небольшой тест с заранее заложенными дефектами показал и устойчивый пропуск одного из них. Emil Lindfors отдельно наблюдал, что усложнение формулировок ухудшило результаты на его небольшой выборке. Эти эксперименты не измеряют качество proposal Chainworks; они обосновывают короткие специализированные вопросы и отсутствие автоматического pass/closeout. См. [реестр источников](jev/RESEARCH_SOURCES.md).

Документ описывает предлагаемые изменения. Текущий HEAD не был доступен для надёжной повторной сверки; integrations должны подтвердить владельцев revision, corpus и rollout schema до implementation admission.

## 2. Проблема

Формальная проверка может подтвердить наличие секции Acceptance Criteria и валидность YAML, но не заметить фразу «система работает корректно» без наблюдаемого результата. Такой дефект обнаруживается позже, когда proposal уже прошёл несколько дорогих author/review iterations.

Опасный ответ — поставить ещё одну модель, которая бесконечно ищет улучшения и требует score 10/10. Новый механизм должен экономить review time, а не создавать дополнительный источник scope growth.

**Цель — ограниченные warnings о смысле конкретных пунктов, не общая оценка качества документа.**

## 3. Решение и anti-loop invariant

Добавить `proposal_semantic_lint` как explicit optional SystemTask после materialization новой proposal revision и до штатного независимого review. На первой live фазе — shadow: report доступен только для оценки, review agents его не получают.

В advisory mode тот же report может быть приложен к reviewer evidence. Не добавлять отдельный вызов proposal_writer для «исправь lint». Независимый reviewer сам решает, заслуживает ли предупреждение реального finding. Если да, оно проходит обычный review/backlog/coverage lifecycle с собственным evidence.

**Invariant:** ни один результат Jev — issue/no issue/unknown — не меняет aggregate score, blocking_issue_count, approval eligibility или число разрешённых refine loops сам по себе.

Нет условия `all_lint_checks_pass`. Отрицательный semantic report не удерживает release и не препятствует завершению proposal task.

## 4. Что проверяет код, а что предлагается Jev

| Проверка | Реализация |
|---|---|
| YAML/schema validity, обязательные keys | Existing deterministic validator |
| Есть ли файл gate / ссылка / artifact | Existing code, без Jev |
| Допустим ли workflow transition | Compiler/runtime authority |
| Есть ли наблюдаемый критерий в сформулированном AC | Jev advisory check |
| Противоречат ли два процитированных требования | Jev advisory check по bounded pair |
| Доказывает ли описанный тест обещанное поведение | Jev advisory check с requirement + test description |
| Есть ли у внешнего proof ясный владелец и момент выполнения | Jev advisory check по полному контексту соответствующего requirement |
| Реально ли реализация проходит проверки | Исполнитель теста/reviewer; не этот lint |

Jev не определяет наличие сущности в репозитории по тексту и не заменяет security review.

## 5. Пять bounded checks

Все вопросы single-intent. У каждого три ответа: `issue_present`, `no_issue_observed`, `insufficient_context`. Последнее не превращается в ошибку автора. `no_issue_observed` означает лишь отсутствие обнаруженного дефекта в переданном фрагменте.

| Check ID | Объект | Вопрос |
|---|---|---|
| `ac_observability` | Один AC + терминологические определения | Does this acceptance criterion specify an observable result that can distinguish success from failure? |
| `external_proof_ownership` | Requirement + полные относящиеся к нему ownership/rollout sections | Is responsibility or completion timing missing for the external proof explicitly required here? |
| `requirement_conflict` | Два конкретных requirements + общий scope | Do these two requirements make incompatible claims about the same behavior under the same conditions? |
| `behavioral_proof_alignment` | Requirement + описание соответствующего test/gate | Would the described check fail if the promised behavior were absent, rather than only checking a file or declaration? |
| `scope_boundary_alignment` | AC + Goals/Non-goals относящегося среза | Does this acceptance criterion require work explicitly excluded from this same implementation slice? |

Для positively phrased вопросов (`ac_observability`, `behavioral_proof_alignment`) mapping в unified outcome задаётся rubric: `issue_present` соответствует отсутствию наблюдаемого результата / поведенческой проверки. Не инвертировать числа эвристикой после response; Choice задаёт готовые семантические варианты.

Начинать с первых трёх checks. Оставшиеся два включать после отдельных fixtures и ablation; наличие всех пяти в дизайне не требует пяти API calls на каждый пункт.

## 6. Packet builder и coverage

### 6.1. Источники

Вход — точная materialized proposal revision, immutable source hash и извлечённые sections с line/span references. Label, reviewer score и eventual outcome не передаются Jev.

Deterministic parser извлекает AC bullets, Goals/Non-goals, конкретные requirement clauses и связанные references. Если структура слишком свободная и нужный span не выделяется надёжно, `unsupported_structure`; не запускать отдельную большую LLM для segmentation в этом scope.

### 6.2. Неполный контекст не доказывает отсутствие

Для проверок отсутствия ownership или scope conflict packet должен включать все явно относящиеся разделы. `coverage_complete_for_check=false` запрещает выдавать candidate warning об отсутствии: элемент получает `insufficient_context`/not evaluated.

Если owner описан в rollout section, сокращение этого section не должно создавать ложное «owner отсутствует». Явно вынесенная release evidence задача с named owner и stage — не gap текущего code slice.

Для requirement pairs выбирать максимум 12 кандидатов детерминированно по shared subject/reference; не делать O(n²) comparison всей прозы. Absence coverage и pair selection coverage показываются отдельно.

### 6.3. Лимиты

Первый live scope: до 20 оценок check×subject на revision, до трёх запросов в общей 3-секундной границе JEV-01, полный request до 24 KiB, максимум пять warnings для consumption. Непроверенные AC/pairs остаются в coverage, а не получают implicit pass.

Все revisions разделяют общий run-level bundle budget JEV-01; новая revision не сбрасывает этот лимит. После исчерпания обычный независимый review продолжается без lint.

Не искать противоречия за пределами доступного scope, не отправлять весь repo или provider transcript. UTF-8 truncation и redaction не должны превращаться в невидимое изменение requirement.

## 7. Ответ и объяснимость без новой генерации

`proposal_semantic_lint_v1` — optional analysis artifact. Server связывает каждый answer с заранее подготовленным subject ID и source spans; Jev не изобретает пути или quotations.

```json
{
  "schema_version": "proposal_semantic_lint_v1",
  "mode": "shadow",
  "proposal_revision_id": "fixture-revision-3",
  "status": "evaluated",
  "coverage": {"checks_evaluated": 1, "checks_not_evaluated": 0},
  "observations": [
    {
      "check_id": "ac_observability",
      "subject_id": "fixture-ac-2",
      "outcome": "issue_present",
      "source_spans": [{"start_line": 40, "end_line": 41}],
      "message_template_id": "acceptance_outcome_not_observable"
    }
  ]
}
```

Это синтетический normalized artifact example, не provider response и не полный schema. Реальный artifact дополнительно содержит source hash, evaluation receipt, requested/reported model, question/policy hash, per-check probabilities, confidence, budget/usage и explicit truncation/skip reasons по общему контракту JEV-01.

User-facing message строится из template + exact source quote: например «В AC-2 не обнаружен проверяемый результат; проверьте строки 40–41». Не писать «доказано нарушение» и не добавлять модельное объяснение, которого Jev не возвращал.

Warning ID — server hash от revision/subject/check/question version. Он не становится canonical finding ID. После изменения затронутого текста observation устаревает; новое предупреждение не считается новым blocker лишь из-за нового hash.

## 8. Workflow, prompts и preservation of feedback

Предлагаемая последовательность для нового snapshot:

```text
proposal revision materialized
→ optional semantic lint (evaluated / skipped / unavailable)
→ existing independent review
→ existing aggregation / refinement / approval
```

У optional task нет маршрута прямо в refinement. Нет обхода независимого review при `no_issue_observed`. Human approval по-прежнему только accept/reject with comment; lint не добавляет выбора «waive».

В shadow reviewer prompt unchanged. В advisory приложение к review содержит короткую инструкцию:

> Unverified semantic-lint observations are attached. Assess the original proposal and evidence independently; include a finding only when you can substantiate it.

Это единственное дополнительное framing. Не дописывать всем агентам длинные запреты и не менять frozen skill bodies на лету. Все существующие findings и mandatory corpus доступны в исходном виде.

Повторный review той же revision читает сохранённый report, без нового inference. Изменение только whitespace после canonical semantic segmentation не обязано вести к повтору: reuse допустим лишь когда source-span identity и canonical packet bytes остались однозначно теми же; иначе новая оценка в пределах existing revision budget. Никакого фонового цикла «проверяем, пока не станет хорошо».

## 9. Outage, privacy и rollback

Использовать egress consent, model pin, response validation и budgets JEV-01. API unavailable — ordinary review продолжается без lint. Это availability fallback, а не фиктивное положительное решение.

Secret/PII filtering, разрешённые source scopes и evidence spool действуют до dispatch. Jev output остаётся untrusted data. Даже prompt injection внутри proposal не может изменить permission profile, workflow graph или вызвать инструмент.

При emergency disable новые analyses не отправляются; не начатые advisory consumptions получают baseline. Сохранённые historical reports не удаляются. Никакой миграции статусов runs или rewrite старых snapshots.

## 10. Evaluation и защита от раздувания proposal

### 10.1. Labels

Собрать реальные proposal clauses и небольшие контролируемые mutations: отсутствующий measurable outcome, owner в другом разделе, настоящая локальная contradiction, несовпадающие conditions, честно deferred scope, misleading file-existence test, корректный behavioral test.

Synthetic mutations нужны для regression fixtures, но отдельно считать результаты на настоящих human-adjudicated examples. Split по proposal families, а не по абзацам. В RU/EN samples сохранить исходный язык; не добавлять перевод как скрытое improvement baseline.

Не использовать Jev judge и не считать согласие нескольких запусков одной модели доказательством. Disputed labels учитываются отдельно. Baselines: existing deterministic lint, reviewer without lint, одна быстрая LLM с теми же checks и пакетами.

### 10.2. Метрики

Измерять precision/recall per check, proportion insufficient context, false alarms на корректно scoped external requirements, accepted findings by independent reviewer, повторные refines, время review и proposal byte growth.

Количество warnings само по себе не успех. Снижение average review score тоже не доказательство качества: evaluator мог стать строже из-за подсказки. Нужны substantiated defects и стоимость достижения accepted proposal.

Для сравнения advisory vs baseline назначать mode по run/proposal; reviewers не оценивают один и тот же материал сначала с hints, затем как якобы независимый baseline.

### 10.3. Promotion

Software готов после deterministic gate и offline pipeline. Shadow разрешён при transport/privacy prerequisites.

Для advisory предлагаемый стартовый критерий: среди показываемых warnings precision не ниже 90% на independent sample с опубликованным interval, а в curated valid-boundary set нет предупреждений, требующих вернуть честно external evidence в code slice. Увеличение proposal размера/числа refines без прироста substantiated defects — hold. 90% — договорённый engineering target, не гарантия TypeSafe.

Если данных мало, фиксировать `quality_promotion_held`. Не требовать от code_writer создавать ещё features, чтобы получить «зелёный» semantic benchmark. Сбор наблюдений — отдельная эксплуатационная работа.

## 11. Verification matrix и acceptance

Предлагаемый gate: `./scripts/test-gate.sh jev-proposal-lint`, без live model/API расходов.

| ID | Fixture | Проверяемое поведение |
|---|---|---|
| J03-01 | Нет measurable AC | Warning representable и source-bound; не blocking |
| J03-02 | Owner в полном rollout section | Packet сохраняет контекст; нет code rule «owner missing» по обрезке |
| J03-03 | Incomplete absence coverage | Insufficient context / skip, не false negative proof |
| J03-04 | Contradiction under different conditions | Separate fixture с gold non-conflict; accuracy оценивается offline |
| J03-05 | Only file-existence check | Check сопоставлен конкретному requirement, не overall readiness |
| J03-06 | Provider говорит issue для каждого пункта | Ограниченный report, нет дополнительного refine-loop |
| J03-07 | Provider говорит no issue для всего | Independent reviewers и existing gates всё равно запускаются |
| J03-08 | Invalid/timeout/unknown model | Baseline продолжается без ложного pass |
| J03-09 | Revision changed / stale consumption | Старые observations не current |
| J03-10 | Same immutable revision retry | Saved report, без повторного dispatch |
| J03-11 | Oversized/unsupported structure | Coverage и skip reasons, не schema repair loop |
| J03-12 | Approval | Только существующие accept/reject с comment |
| J03-13 | Source injection / invented path | Output не получает authority; источники только из packet |
| J03-14 | Shadow/advisory separation | Shadow не попадает в agent prompt; advisory не меняет blocking counters |

Deterministic тест с fake response доказывает plumbing и boundaries, **не semantic accuracy**. Accuracy checks выполняются отдельно и не подменяются проверкой существования fixture files.

## 12. Implementation slices, closeout и связанные документы

Срезы: deterministic segmentation/coverage → versioned questions/fake answers → offline evaluation → explicit shadow task → opt-in advisory attachment. Общая инфраструктура импортируется из JEV-01, не копируется.

Closeout требует implementation proof, valid report/citations, bounded failure behavior и default off/shadow. Advisory promotion может остаться held; это не повод переоткрывать завершённую реализацию. Runtime report не вводит новый run status.

Обновить reference по proposal feedback fidelity, optional diagnostics и test gates. В P094/reference достаточно отметить, что semantic-lint warnings не являются canonical blockers; только независимо подтверждённый reviewer finding может попасть в его обычные входы. Не добавлять новые P094 enums или автоматический owner routing ради lint.

Перед admission согласовать numeric proposal ID и оформить top-level `rollout_contract_v1` из актуального template. В этом документе заданы owner, gates, metrics, holds и rollback, но не придумана недоступная repo-схема.

## 13. Non-goals

Общий quality score; автоматическое переписывание proposal; обязательный lint-pass; AI-writing/style detector; code auditing; security authorization; критерий release readiness; новый reviewer agent; новые human approval choices; каждоабзацные online вызовы; широкая миграция skills.

## 14. Источники

[Every: эксперименты с проверками текстов](https://every.to/also-true-for-humans/mini-vibe-check-typesafe-s-jev-judged-everything-i-ve-written-in-0-7-seconds), [Emil Lindfors](https://lindfors.no/blog/a-first-look-at-typesafes-jev/), [TypeSafe Choice](https://docs.typesafe.ai/primitives/choice), [Confidence](https://docs.typesafe.ai/confidence), [Jaggedness](https://docs.typesafe.ai/model-jaggedness/jev-1.13), [реестр источников](jev/RESEARCH_SOURCES.md).
