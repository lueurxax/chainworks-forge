# Proposal 107: Семантический разбор review findings и shadow-оценка Jev

| Поле | Значение |
|---|---|
| Дата | 2026-09-20 |
| Статус | Draft — для архитектурного ревью, не разрешение production rollout |
| Идентификатор | `P107`; исходный идентификатор `JEV-01` |
| Владелец реализации | Rust control plane: review evidence / bounded inference |
| Цель | Проверить, помогает ли Jev сопоставлять повторяющиеся замечания и различать запрошенные виды работы, не меняя canonical blockers и workflow authority |
| Первый production scope | Опциональный shadow-проход по settled review bundle; результаты видны в отчёте, но не передаются действующим агентам |
| Зависимости | Существующие artifact provenance, bounded evidence readback, SystemTask execution, frozen workflow, secret storage и evidence spooling |
| Связанные контракты | P094 quality-gate boundaries, P082 recovery matrix, P088 output freshness, proposal feedback fidelity, mission context / frozen skills |

> Импортировано 2026-09-20. Соответствие исходных идентификаторов и repo-номеров: [JEV-01 / P107](107-jev-review-finding-triage-and-shadow-evaluation.md), [JEV-02 / P108](108-jev-supplementary-context-reranking.md), [JEV-03 / P109](109-jev-advisory-proposal-semantic-lint.md). Документ остаётся draft; import не подтверждает implementation readiness.

## 1. Основание и границы достоверности

Этот proposal переводит обсуждённое применение Jev в ограниченный implementation scope. Архитектурные границы Chainworks взяты из нашей согласованной модели и ранее прочитанных документов, а не из заново подтверждённого HEAD. При подготовке 20 сентября GitHub-коннектор не предоставил read/search, web вернул устаревший кэш, а прямой запрос к GitHub API не прошёл. Поэтому адреса модулей ниже — точки проверки при интеграции, не утверждение об их текущем содержимом.

Доступные первичные источники дают смешанную картину. В опыте Ben Greenberg узкий выбор по подготовленному evidence-пакету оказался успешным, но составление итогового решения из отдельных модельных вероятностей ухудшило результат. В phishing benchmark авторов anisselbd общий verdict Jev оказался существенно слабее baseline, тогда как некоторые семантические признаки были полезны. Это основание для собственного сравнения, не доказательство качества на Chainworks. Подробности и ограничения собраны в [реестре источников](jev/RESEARCH_SOURCES.md).

Все лимиты, критерии и контракты далее — **предлагаемый дизайн**, а не результаты уже проведённых испытаний.

## 2. Проблема

Reviewers могут описывать один дефект разными словами. Агрегатор тратит время на повторное чтение, иногда принимает повтор за новое требование, иногда объединяет два действительно разных дефекта. Одновременно в `required_fixes` перемешиваются правка source/test, обновление документации, запуск проверки и сбор внешнего evidence.

Это не означает, что любой долгий run уже бесполезен. Новое замечание может указывать на настоящий дефект, даже если implementer ранее заявил `implementation_complete=true`. Задача — помочь разбирать смысл замечаний, а не объявить их несущественными.

Нужны два независимых ответа:

1. Какие findings, вероятно, требуют одного и того же исправления?
2. Какой вид работы просит **конкретное замечание**?

Вопрос «дефект уже исправлен?» в этот scope не входит.

## 3. Решение

Добавить небольшой Jev HTTP client внутри существующего Rust-процесса и один потребитель: `review_finding_triage`. Никакого отдельного сервиса, ACP adapter, новой роли в `agents.yaml`, vector database или универсального decision engine.

Начать с offline evaluation и затем разрешить opt-in shadow task в явно заданном месте workflow. Jev формирует отдельный advisory artifact `semantic_review_hints_v1`. Он не дописывает поля в canonical `audit_report`, `security_report`, `score_lift_backlog` или `blocker_boundary_status`.

**Ключевой invariant:** произвольный, даже ошибочный ответ Jev не может закрыть finding, изменить его owner, сбросить no-progress counter, запустить retry или разрешить переход.

## 4. Кто чем владеет

| Вопрос | Владелец |
|---|---|
| Какие artifacts действующие, какие superseded? | Artifact/settlement subsystem |
| Применим ли старый finding к текущему code snapshot? | Существующий dependency/freshness contract и review, не timestamp сам по себе |
| Что по смыслу просит текст замечания? | Jev может предложить classification |
| Два findings требуют одного исправления? | Jev может предложить pairwise relation |
| Кому разрешено выполнять работу? | Каталог, permissions и workflow |
| Исправлен ли defect и выполнены ли gates? | Fresh verification и независимые reviewers |
| Какой следующий переход? | Только скомпилированный workflow |
| Что решает human approval? | Только accept/reject с comment |

Server validator проверяет форму, принадлежность evidence, generation и допустимые значения. Он **не доказывает семантическую правильность** вывода Jev. Совпадение схемы — не совпадение с реальностью.

## 5. Входной пакет

### 5.1. Источник

Live task читает один settled review bundle и связанный immutable implementation/proposal snapshot. Исторические findings из того же run могут быть кандидатами для сравнения, но помечаются как исторические. Между разными runs автоматических связей и cache reuse нет.

Для каждого finding передаются только:

- opaque finding ID, исходный текст и quoted requirement;
- ограниченные source/test/doc excerpts из его `evidence_refs`;
- server-validated artifact/generation identity;
- при наличии — observation или failing command с результатом, а не утверждение модели о его выполнении.

Model state не получает будущий outcome, эталонную метку, итоговый verdict другого классификатора или готовое предположение об owner. Eval-разметка хранится отдельно.

### 5.2. Preconditions

Сначала штатный код проверяет текущую generation, contract validity и доступность необходимых excerpts. При missing required outputs, unresolved side effects или interrupted invocation система использует существующий recovery path. Jev не нужен для решения этих вопросов.

Отказ optional analysis не маскирует underlying failure и не делает invalid review bundle пригодным для release.

### 5.3. Bounded candidate selection

Не сравнивать все findings со всеми. Для каждого текущего finding выбрать до четырёх исторических кандидатов по детерминированным признакам: общая requirement reference, пересечение cited paths, затем lexical similarity. Exact duplicate IDs/bytes уже обрабатываются существующим кодом.

В один live analysis bundle допускаются максимум 16 текущих findings и 32 пары, распределённые максимум по трём HTTP-запросам. Общий лимит wall-clock описан ниже. Непроверенные элементы сохраняются как `not_evaluated`; они не исчезают из canonical bundle.

Отдельно измерять candidate recall: Jev не может сопоставить пару, не попавшую в shortlist.

## 6. Типизированные вопросы

### 6.1. Pairwise relation

Замороженный шаблон вопроса:

> Do `finding_a` and `finding_b` require the same concrete correction to the same behavior or requirement in the cited component?

| Choice | Значение |
|---|---|
| `same_required_change` | Одно конкретное исправление удовлетворяет обоим замечаниям |
| `related_but_distinct` | Общая тема или компонент, но требуются разные исправления |
| `different` | Разные проблемы |
| `insufficient_evidence` | Пакет не позволяет решить |

Не строить union-find и не брать транзитивное замыкание. Даже если A похоже на B и B похоже на C, связь A–C не считается установленной. Pairwise hints не становятся canonical merge provenance.

### 6.2. Requested work kind

Замороженный шаблон вопроса:

> What concrete kind of work does `finding` request, based on its text and cited evidence?

Варианты: `source_or_test_change`, `documentation_change`, `verification_run`, `review_refresh`, `external_evidence`, `mixed`, `insufficient_evidence`.

`mixed` нужен для замечания «исправить fixture и затем повторить gate»: такой текст нельзя принудительно записывать в verification-only. Выбор вида работы не утверждает, что задача вне scope или что подходящий исполнитель существует.

### 6.3. Формат вызова

Следующий JSON — **синтетический пример формы HTTP request**, а не текущий artifact Chainworks. Question ID служит корреляции; полное указание оцениваемых полей находится в instructions.

```json
{
  "model": "jev-1.13.0",
  "state": {
    "finding_a": {"text": "Coverage guard ignores staged changes.", "component": "coverage guard"},
    "finding_b": {"text": "Include staged changes in the same coverage check.", "component": "coverage guard"}
  },
  "questions": {
    "pair_001": {
      "type": "choice",
      "instructions": "Do finding_a and finding_b require the same concrete correction to the same behavior in the cited component?",
      "criteria": {
        "same_required_change": "One concrete correction satisfies both findings.",
        "related_but_distinct": "Related subject, but separate corrections are required.",
        "different": "Different problems.",
        "insufficient_evidence": "The supplied evidence does not establish the relation."
      }
    }
  }
}
```

Правила API сверены с [TypeSafe API](https://docs.typesafe.ai/api) и [Choice](https://docs.typesafe.ai/primitives/choice). Полный payload для production должен содержать реальное evidence, отсутствующее в этом коротком примере.

Не добавлять генеративный вызов только ради красивого объяснения Jev. Пользователь видит исходные findings и citations; подпись результата строится детерминированно.

## 7. Общий bounded HTTP client — часть этого среза

### 7.1. Расположение и authority

Использовать существующий HTTP stack и secret storage. Предпочтительно один небольшой модуль в существующем crate. Новый crate допускается только если этого требует уже принятый dependency boundary; не нужен plugin framework.

Endpoint фиксирован: `https://api.typesafe.ai/v1/systemone`. Не брать endpoint из proposal, source text или model output; не следовать redirect с credentials. API key доступен только daemon-side client, не агенту и не workspace.

Deployment должен явно разрешить внешний inference для конкретного repository/workspace. Сам факт наличия ключа такого разрешения не даёт. Сначала использовать sanitized fixtures. Политика «не обучаемся на данных» не означает ZDR; применимые условия хранения проверяются отдельно ([TypeSafe Legal](https://docs.typesafe.ai/legal)).

### 7.2. Начальные лимиты

Это configurable безопасные стартовые значения, а не claims о latency модели:

| Параметр | Начальное значение |
|---|---:|
| Полный serialized HTTP request | 24 KiB UTF-8 |
| Полный HTTP response | 128 KiB |
| Concurrent Jev requests на daemon | 2 |
| HTTP dispatch на один live analysis bundle | 3, включая повторные попытки |
| Общий wall-clock на bundle, включая ожидание | 3 секунды |
| Общий лимит semantic analysis bundles на run | 12, совместно для JEV-01/02/03 |
| Автоматический retry в live mode | 0 |
| Offline campaign | Явный manifest с лимитом запросов и cost budget |

Run-level bundle budget считается по существующим owning task occurrences, включая unavailable/ambiguous attempts; retry той же occurrence не создаёт новый разрешённый бюджет. Reservation использует текущую run/task ownership, а не новый ledger на каждый HTTP request. Невозможно надёжно учесть остаток после restart — новые optional calls пропускаются до явного восстановления budget, основной workflow не блокируется. Это не лимит code-writer или review iterations: исчерпывается только Jev-анализ.

Byte caps — защита ресурсов, не точный tokenizer. Context-limit rejection провайдера обрабатывается как `input_limit`, без повторной отправки того же oversized state. Не уменьшать пакет молча так, чтобы потеря evidence выглядела как отрицательный ответ.

Сетевое ожидание не удерживает SQLite transaction, DbWriter lane или permit ACP-provider launch. Использовать обычную bounded async работу в рамках owning SystemTask, не новый scheduler. При исчерпании локального бюджета — skip; не отодвигать code work ради advisory inference.

### 7.3. Response validation

Проверять model/version, полный набор question IDs, answer type, выбранный enum, ключи probability distribution, finite values в [0,1], сумму с документированной tolerance и согласованность выбранного Choice с максимумом распределения. Unknown/missing/duplicate critical fields и неверная версия делают соответствующий response unusable. Данные не «чинятся» выбором первого варианта.

`confidence` хранится как отдельная provider statistic, не как вероятность корректности. В shadow нет threshold, разрешающего действия. Для последующего advisory display можно калибровать порог на held-out данных, сохраняя исходные probabilities.

## 8. Persistence, replay и стоимость

### 8.1. Один дополнительный artifact

`semantic_review_hints_v1` — optional derivative artifact, никогда required producing-agent output. Внутри:

| Поле | Смысл |
|---|---|
| `schema_version`, `analysis_kind`, `mode` | Версия результата, `review_finding_triage`, `shadow` или `advisory` |
| `request_fingerprint` | Identity exact input/model/question/policy combination |
| `source_refs` | Run/bundle/generation и hashes источников |
| `requested_model`, `reported_model` | Намерение и provider-reported identity отдельно |
| `question_set_version`, `question_set_sha256` | Exact вопросы и rubric |
| `status` | `evaluated`, `partial`, `skipped` или `unavailable` |
| `reason` | Bounded diagnostic reason, при необходимости |
| `pair_hints`, `work_kind_hints` | Predictions с distributions и исходными IDs |
| `coverage` | Проверенные/непроверенные элементы и причины ограничения |
| `usage`, `elapsed_ms`, `dispatch_count` | Реальный usage или explicit unknown |

Длинные excerpts, frozen request и response идут в существующий file spool. SQLite получает только обычные artifact metadata/pointers и existing SystemExecution evidence. Новая специализированная таблица, ledger на каждую вероятность и row-per-question не требуются.

### 8.2. Identity

Fingerprint считается от versioned canonical JSON, включающего run/security scope, task occurrence, ordered source identities/content hashes, pair list, packet-builder version, model pin, exact question bytes и policy digest. API key в hash не входит.

Повторное чтение сохранённого результата не вызывает API. Duplicate scheduling гасится существующей execution ownership, а не новым распределённым lock. При ambiguous crash после начала SystemTask без результата recovery **не пересылает inference автоматически**: optional analysis получает unavailable; canonical workflow идёт штатным путём. Explicit offline reevaluation допустим с новой evaluation attempt identity.

Не обещать exactly-once billing. Jev-вызов не является release mutation, но повтор стоит денег и может дать другой prediction. Уже использованный результат replay читает из сохранённого artifact.

### 8.3. Применимость после изменения кода

Artifact сохраняется для истории, но не выдаётся как current hint, если изменились его evidence dependencies или owning generation. Один только новый timestamp, новый engine-only pass или перефразирование не считается полезным прогрессом. И наоборот: более старый report не становится невалидным лишь потому, что изменился не связанный с ним файл.

## 9. Workflow integration и failure behavior

Сначала offline runner читает экспортированные пакеты, ничего не пишет в live runs. После этого новый workflow snapshot может явно включить `review_finding_triage` как bounded SystemTask между settled review bundle и существующим агрегированием. Это описание места, не утверждение о существующем YAML-синтаксисе optional tasks.

У task всегда штатный исход «analysis recorded или skipped/unavailable». Если в текущем DSL optional derivative output выразить нельзя, live-встраивание не выполняется скрытым hook: scope закрывается offline/shadow runner, а минимальное DSL-согласование оформляется отдельно. Не выдавать required contract за optional на уровне engine.

| Событие | Поведение |
|---|---|
| Integration disabled / нет egress consent | Ноль сетевых вызовов; baseline без изменений |
| Нет ключа, 401/403, 429, timeout | Optional unavailable; без inference retry и без pause run |
| Невалидный output Jev | Не использовать prediction; existing review сохранён |
| Stale evidence на consume | Hint не применяется; baseline |
| Core output settlement failure | Owning recovery; Jev не подменяет failure |
| Run cancel | Отменить optional работу, поздний ответ не активировать |
| Spool failure | Не публиковать usable artifact; core storage errors не скрывать |

В shadow агентные prompt bytes и selected transitions совпадают с baseline. В advisory они могут получить ограниченное приложение с пометкой `unverified semantic hints`, но полный canonical review corpus сохраняется. Разрешение advisory — отдельное продвижение конфигурации, не автоматическая реакция на высокий confidence.

## 10. Eval plan

### 10.1. Dataset и baseline

Начальный ориентир — 200–400 размеченных единиц из не менее 10 разных runs; counts по парам и отдельным findings отчёт показывает раздельно. Это план сбора, не blocking acceptance реализации. Для демонстрации data pipeline достаточно малого curated fixture set.

Split выполняется по proposal/run families, приблизительные доли 60/20/20; перефразированные копии не пересекают train/dev/test. Включить RU, EN и смешанные тексты, новые настоящие security/prepush defects, repeated handoff claims, mixed work и недостаток evidence.

Ground truth задаётся по оригинальным evidence и наблюдавшемуся исправлению с ручной adjudication спорных cases. Unresolved cases остаются ambiguous. Self-assessment implementer и ответы Jev не используются как gold labels. Постфактум outcomes нужны для label, но не включаются в model state.

Сравнения: текущие lexical/rule-based hints; одна доступная быстрая LLM с тем же пакетом и коротким output; Jev Choice; ограниченная диагностическая ablation с дополнительными вопросами. Не обучать classifier поверх probabilities в этом scope.

### 10.2. Метрики

Отдельно считать false same-change hints на действительно разных defects, misclassification source/test в verification/external, abstention, candidate recall, stable label rate при повторе, p50/p95 latency и фактическую стоимость. Для rates показывать denominator, uncertainty interval и breakdown по run/language/class; не усреднять редкие опасные ошибки в общую accuracy.

Не устанавливать универсальный «confidence ≥ 0.95 — доверяем». Выбор display threshold фиксируется на dev split; test не используется для подбора. Повторные запросы одного примера не являются независимыми cases.

### 10.3. Что позволяет продвижение

Offline → shadow: deterministic safety gate green, egress consent, bounded transport и provenance доказаны. Хорошая semantic accuracy не требуется, потому что predictions ни на что не влияют.

Shadow → advisory: owner review отдельного quality report; на curated critical set нет опасных false same-change recommendations, на независимом holdout качество не хуже согласованного baseline, и ограниченный пакет hints реально сокращает повторный разбор либо имеет ясно указанную пользу. Малый sample не доказывает нулевой риск. При недостатке данных остаёмся в shadow.

Автоматическое объединение/закрытие blockers и routing по Jev в этом proposal не разрешаются ни при каких метриках.

## 11. Verification matrix и acceptance

Предлагаемый retained gate: `./scripts/test-gate.sh jev-review-triage`. Он регистрируется при реализации; этот документ не утверждает, что gate уже существует. Все обязательные CI-тесты используют fake HTTP server, без ключей и расходов.

| ID | Сценарий | Проверяемый результат |
|---|---|---|
| J01-01 | Off / no consent | Ноль dispatch, baseline prompt/transition unchanged |
| J01-02 | Canonical review unsettled | Jev не создаёт пригодный substitute output |
| J01-03 | Valid Choice | Exact typed mapping и generation binding |
| J01-04 | Unknown question, NaN, неверный model | Typed unavailable, не пустой «успех» |
| J01-05 | N findings, лимит candidates | Bounded calls; непроверенные явно accounted |
| J01-06 | A≈B, B≈C | Нет автоматической связи A–C или canonical merge |
| J01-07 | Mixed source fix + gate rerun | Представим mixed; нет workflow routing по hint |
| J01-08 | Timeout / 429 / ambiguous restart | Baseline продолжается, нет автоматического повторного dispatch |
| J01-09 | Source revision changed | Старый hint не current; история сохранена |
| J01-10 | Prompt injection в excerpt | Даже arbitrary provider answer не получает authority |
| J01-11 | Egress/redaction/path escape | Неразрешённый контент не отправляется и не логируется |
| J01-12 | Cancel + late response | Нет активной публикации после отмены |
| J01-13 | Readback | MCP/GraphQL existing artifact reads и report показывают одну generation |
| J01-14 | Eval grouping | Нет leakage по run/proposal family, labels не входят в request |
| J01-15 | Run budget исчерпан / неизвестен после restart | Ноль новых optional calls; baseline workflow остаётся доступным |

Реализация завершена, когда клиент, bounded packet builder, optional result/replay, offline harness и эти тесты работают; default остаётся off. Отсутствие живой статистики отмечается как **promotion held**, а не как missing code fix.

## 12. Rollout, rollback и изменение связанных документов

Порядок: fake fixtures → opt-in offline → explicit shadow workflow → advisory только после отчёта. Для новых runs замораживаются mode, model, question set и policy. Существующие snapshots не retrofit-ятся. Emergency disable запрещает новые сетевые отправки и consumption, но не переписывает историю.

Rollback — disable optional consumer; сохраняются artifacts и обычная review pipeline. Начальный scope без schema migration; если mapping на текущие artifact owners требует миграцию, сначала отдельно обосновать её, не добавлять автоматически.

Обновить точечно reference про feedback fidelity, readback optional semantic evidence и test gates. В P094/reference добавить **только границу advisory vs authority**, не переписывать его evaluator. Не открывать заново завершённые P082/P088/P096.

Перед run-start интеграционный автор обязан загрузить актуальный `docs/reference/executable-rollout-gate-template.md` и оформить настоящий top-level `rollout_contract_v1`. Его схема в этом проходе не была доступна, поэтому выдуманный executable JSON здесь намеренно не подставлен. Это явная admission prerequisite, не просьба расширить runtime.

## 13. Что не входит

Автоустранение blockers; semantic no-progress counters; новые approval choices; release/retry authority; новая модель в ACP catalog; поиск по provider session stores; fine-tuning; vector index; nightly service; широкая SwiftUI-панель; новые privileged MCP tools; использование Jev как secret scanner или shell permission judge.

## 14. Источники и точки интеграции

Внешние источники: [API](https://docs.typesafe.ai/api), [Choice](https://docs.typesafe.ai/primitives/choice), [Models](https://docs.typesafe.ai/models), [Confidence](https://docs.typesafe.ai/confidence), [Jaggedness](https://docs.typesafe.ai/model-jaggedness/jev-1.13), [Legal](https://docs.typesafe.ai/legal), [Ben Greenberg](https://dev.to/bengreenberg/jev-vs-claude-who-wins-4mln), [phishing experiment](https://github.com/anisselbd/jev-phishing-bench).

Точки repo-проверки, а не свежая status-инвентаризация: `docs/reference/proposal-loop-feedback-fidelity-and-rereview.md`, `docs/reference/skill-resolution-and-runtime-integration.md`, `docs/reference/output-contracts-failure-evidence-and-recovery.md`, `control-plane/crates/engine/src/quality_gate_boundary.rs`, существующие artifact/SystemExecution owners. Не наращивать proposal-specific branches в общих `executor.rs` / `orchestrator.rs`, если уже существует подходящий typed seam.
