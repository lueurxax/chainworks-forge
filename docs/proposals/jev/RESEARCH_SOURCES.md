# Jev: источники и ограничения доказательств

Проверено 20 сентября 2026 года. Здесь отделены **документированные свойства**, **результаты авторских экспериментов** и **наши проектные решения**. Ни один из внешних тестов не доказывает качество Jev на Chainworks.

## S1. TypeSafe API и примитивы

Источники: [API](https://docs.typesafe.ai/api), [Choice](https://docs.typesafe.ai/primitives/choice), [Score](https://docs.typesafe.ai/primitives/score).

Документирован HTTP endpoint `POST /v1/systemone` с `model`, `state`, `questions`. Ответ связывается с вопросами через IDs. Choice выбирает из заданного множества, Score оценивает по упорядоченным уровням, Noul возвращает вероятность yes. Question ID сам по себе не задаёт модели вопрос: смысл должен находиться в instructions/criteria. В proposals используется typed transport и заранее подготовленные source references, а не свободный текстовый отчёт от Jev.

## S2. Models

Источник: [Models](https://docs.typesafe.ai/models).

На дату проверки указан `jev-1.13.0`, text-only input, 64k tokens на полный request и 32k на state плюс самый длинный вопрос. Цена: $0.042 за миллион input tokens, output бесплатно. Лимиты обслуживания могут меняться. Aliases могут переключаться без правок клиента; response сообщает model ID. В proposals выбран pin, но exact version не считается гарантией bitwise deterministic inference или неизменности hosted service.

Локальные 24-KiB request caps, concurrency и deadlines в proposals — наши защитные значения, не provider SLA и не точный tokenizer.

## S3. Confidence

Источник: [Confidence](https://docs.typesafe.ai/confidence).

Confidence Choice/Score — statistic из формы probability distribution. У Noul такого поля нет. Это не универсальная probability correctness. Отсюда проектное решение: сохранять probabilities, отдельно измерять calibration и не давать порогу confidence workflow authority.

## S4. Ограничения модели

Источник: [Jev 1.13 jaggedness](https://docs.typesafe.ai/model-jaggedness/jev-1.13).

Документация предупреждает о неточностях в счёте, сложных/косвенных условиях, логической согласованности отдельных вопросов, релевантности длинного state и обработке adversarial input. Поэтому арифметика, freshness, permissions и transition checks остаются детерминированными; модели передаётся узкий смысловой вопрос. Prompt hygiene не является security boundary.

## S5. Обработка данных

Источник: [Legal](https://docs.typesafe.ai/legal), ссылки на DPA/Privacy Policy на этой странице.

TypeSafe заявляет обязательство не обучаться на user data и отдельно предлагает enterprise ZDR. Это не доказывает zero retention стандартного аккаунта. Egress approval и условия обработки должны быть проверены владельцем репозитория; proposals не дают юридического заключения.

## S6. Ben Greenberg: bounded evidence decision

Источник: [Jev vs Claude: Who Wins?](https://dev.to/bengreenberg/jev-vs-claude-who-wins-4mln), опубликован 18 сентября.

102 архивные заявки, по три повторения конфигураций. Choice с четырьмя diagnostic Nouls совпал с existing labels в 100% решений; Claude Sonnet 5 high — 99%. Медианы 378 и 3554 мс. Composite policy из тех же отдельных Nouls снизился до 94.1% и дал шесть false passes.

Ограничения: узкая задача по готовому evidence, 102 независимых submissions, не 306 различных cases; это не аудит codebase. Урок для дизайна: сравнивать whole Choice и decomposition, а не объявлять один подход заведомо надёжнее.

## S7. anisselbd: phishing benchmark

Источник: [jev-phishing-bench](https://github.com/anisselbd/jev-phishing-bench), результаты 17 сентября.

На 2000 письмах прямой verdict Jev: accuracy 62.6%, phishing recall 43.2%; Haiku 4.5: 81.3% и 76.4%. Контроль с отдельными signals и regression на held-out половине улучшил Jev до 95.0%; Haiku с аналогичными signals — 93.2%, различие accuracy не было статистически убедительным. Regex baseline уже достигал 91.8% на этой половине.

Ограничения: синтетические тексты, специфичная структура датасета, зависимость от постановки вопросов. Для Chainworks нужен немодельный baseline; эти числа не переносятся на triage. Proposal не воспроизводит вредоносные URL или exploitation workflow.

## S8. zhuyansen: retrieval/reranking

Источник: [jev-search-rerank-eval](https://github.com/zhuyansen/jev-search-rerank-eval).

164 zh/en запроса, 9831 пара по Agent Skills Hub. По `llm_only` разметке NDCG@10: baseline bge-m3 — 0.807, Jev-only rerank — 0.779, fusion — 0.871. Авторы показывают bias при Jev-as-judge.

Ограничения: большая часть relevance labels модельная; каталог skills, не source code Chainworks. Отсюда сравнение baseline/Jev/fusion и independent labels в JEV-02, а не обещание такой же прибавки.

## S9. Emil Lindfors: ранний multilingual test

Источник: [An early-access test of TypeSafe’s Jev](https://lindfors.no/blog/a-first-look-at-typesafes-jev/), snapshot 18 сентября.

Автор исследовал 24 норвежских документа. Вариант вопросов с дополнительными оговорками ухудшил agreement по аргументам с 0.89 до 0.86 и ECE с 0.040 до 0.116. Reference labels создавались frontier-моделью; автор различает agreement и истинность.

Урок: отдельная language evaluation и проверка влияния формулировок; длинный prompt сам по себе не увеличивает качество. Предмет документов не используется для политических оценок или рекомендаций в этом пакете.

## S10. Every: text checks

Источник: [Mini-Vibe Check](https://every.to/also-true-for-humans/mini-vibe-check-typesafe-s-jev-judged-everything-i-ve-written-in-0-7-seconds), обновлён 20 сентября.

Mike Taylor описал быстрые параллельные оценки текстов с оговоркой об отсутствии достаточной accuracy validation. В отдельном маленьком опыте Dan Shipper: 12 синтетических фрагментов, семь намеренных defects; Jev обнаружил шесть, Fable — семь. Один пропуск повторялся во всех трёх запусках.

Это аргумент для advisory semantic lint, не для нового blocking gate и не измерение proposal quality.

## S11. Chainworks: проектные основания и состояние сверки

Источник проектных ограничений — явные решения пользователя в этой беседе: Rust/SQLite local control plane, ACP к агентам, GraphQL-only UI с approval-only writes, MCP для прочих команд, workflow-owned transitions, frozen mission/skills, сохранение output/side-effect truth.

Ранее в беседе код был прочитан на `57ada331d7635d9fdf106fafcba9bc82a748b09f`. Этот SHA **не объявлен текущим HEAD**. На 20 сентября новая попытка: GitHub connector read/search не найден, публичные main/ROADMAP/proposals вернули четырёхмесячный кэш, прямой GitHub API из контейнера не разрешился по DNS, pinned raw paths дали cache miss. Свободные номера и exact rollout schema не подтверждены.

Старый доступный [feedback-fidelity reference](https://raw.githubusercontent.com/lueurxax/chainworks-forge/main/docs/reference/proposal-loop-feedback-fidelity-and-rereview.md) поддерживает сохранение corpus, lineage и writer coverage, но не используется как свежая implementation inventory.

Следствие: JEV-01–03 — локальные draft identifiers; перед import нужно сверить ownership/схему/нумерацию с actual checkout. Три proposal не утверждают, что существующие P094/P095 или другие работы нужно переоткрыть.

## Чего мы не доказали

Не выполнялись вызовы Jev под аккаунтом пользователя, eval Chainworks, code changes, Rust/Swift tests или rollout. Ожидаемая экономия и все promotion targets — гипотезы/проектные критерии. Отсутствующие измерения не заполнены estimates, выдаваемыми за наблюдения.
