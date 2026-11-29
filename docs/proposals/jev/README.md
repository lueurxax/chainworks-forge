# Chainworks × Jev: три ограниченных proposal

**Дата:** 2026-09-20. **Формат:** Markdown, русский текст, английские contract identifiers.

> Импорт в checkout: 2026-09-20. Назначены P107 = JEV-01, P108 = JEV-02, P109 = JEV-03. Ниже сохранён авторский контекст пакета; раздел о временной нумерации описывает состояние до импорта. Проверка integration owners, rollout schema и gates остаётся отдельным readiness review, не частью переноса файлов.

## Документы

| Документ | Что реализуем | Что не отдаём Jev |
|---|---|---|
| [JEV-01 — review-finding triage и shadow evaluation](../107-jev-review-finding-triage-and-shadow-evaluation.md) | Небольшой Rust HTTP client; сопоставление findings и классификация запрошенной работы; собственная eval-выборка | Закрытие blockers, canonical signatures/owners, retry, no-progress counters |
| [JEV-02 — supplementary context reranking](../108-jev-supplementary-context-reranking.md) | Сравнение baseline/Jev/fusion; выбор дополнительного контекста при неизменном protected core | Удаление required evidence, изменение frozen skills и persisted prompts |
| [JEV-03 — advisory semantic lint](../109-jev-advisory-proposal-semantic-lint.md) | Несколько узких проверок AC, contradictions и external-proof ownership | Новый blocking reviewer, общий score, дополнительный refine-loop |

[Источники и ограничения](RESEARCH_SOURCES.md) включают первичную документацию TypeSafe и прямые отчёты первых пользователей, в том числе отрицательные результаты.

## Предлагаемый порядок

```text
JEV-01: client + fake fixtures + offline evaluation
       ↓
JEV-01: bounded live shadow → optional advisory после evidence
       ├─ JEV-02: независимый context experiment
       └─ JEV-03: независимый proposal-lint experiment
```

JEV-02 и JEV-03 переиспользуют transport/receipt/egress из JEV-01, но не зависят от того, насколько хорош его matching classifier. Их можно разрабатывать параллельно после стабилизации общей части; production modes лучше проверять по очереди, чтобы различать эффект.

Ни один из трёх не является prerequisite для завершения существующих runs или восстановления correctness. Новые эксперименты не должны отодвигать обязательные recovery/output-settlement fixes. Не создаётся новый большой «Jev platform» proposal.

## Общие решения

Jev — внешний typed inference endpoint, не ACP worker, не lead и не replacement auditor. Все сетевые вызовы выполняются в существующем Rust-процессе с egress consent, лимитами и version pin. SQLite хранит компактные metadata, evidence идёт в существующий spool. Вызов не удерживает DB transaction.

Workflow определяет место задачи и переходы. Human approval остаётся accept/reject с comment. Shadow означает, что Jev не влияет даже на агентный prompt. Advisory означает только явные неподтверждённые подсказки; canonical review corpus сохраняется. В JEV-02 отдельный opt-in `rank_optional` разрешает лишь выбор дополнительных references после собственной проверки.

Отказ Jev возвращает существующий baseline, но не скрывает ошибку required artifact или side-effect settlement. Ни valid JSON, ни высокий confidence не равны доказательству корректности.

## Почему временная нумерация

Актуальное множество proposal-номеров в GitHub подтвердить не удалось; доступный web-кэш устарел. Поэтому `JEV-01–03` намеренно не занимают `P106` или любой другой номер. При import в actual checkout:

1. Назначить свободные номера, сохранить titles и связи между документами.
2. Сверить указанные integration owners с текущим кодом; не восстанавливать удалённые proposals ради старой ссылки.
3. Оформить настоящий `rollout_contract_v1` по актуальной repo-схеме. Здесь заданы все смысловые rollout decisions, но недоступный JSON template не был выдуман.
4. Зарегистрировать предложенные gates; наличие имени в draft не означает существующий executable gate.

Это документы для review. До этой адаптации они не заявлены как автоматически admit-ready для текущего workflow.

## Closeout без нового тупика

Каждый документ разделяет два результата:

- **Software closeout:** реализация и deterministic tests готовы, off/shadow безопасны, baseline fallback работает.
- **Promotion:** есть достаточные независимые данные, чтобы включить advisory или optional ranking.

Если живых наблюдений мало, implementation может быть закрыта, а promotion остаётся held. Code writer не должен бесконечно «исправлять код» ради накопления внешней статистики. Нужный операторский review/сбор данных отдельно именуется в closeout report.

## Что включено в acceptance

Контракты inputs/outputs, canonical-vs-advisory boundaries, version/hash provenance, bounded calls, timeout и replay behavior, rollout/rollback, deterministic test matrices, eval leakage controls, independent labels, bounded metrics и критерии остановки эксперимента.

В этом пакете нет runtime implementation, migrations, поправленного `agents.yaml`, fake benchmark результатов или утверждения о готовности production. Проверки файлов подтверждают Markdown/JSON/link integrity документов, не правильность будущей реализации.
