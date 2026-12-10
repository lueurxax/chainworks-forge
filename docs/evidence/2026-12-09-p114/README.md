# P114: доказательства и воспроизведение

Состояние на 10 декабря 2026 года: реализация P114 и модельные проверки выполнены.
**Rollout: HOLD** — дополнительного полного содержательного исправления не получено;
допуск production provider и live readback остаётся отдельной границей.

## Что подтверждено

После финальных исправлений gate на проверочном снимке и в рабочем checkout
прошёл **99/99**. [Квитанция рабочего checkout](final-working-tree-gate.json),
[его полный лог](final-working-tree-gate.log).
[Финальная квитанция](final-behavioral-gate.json), [лог](final-behavioral-gate.log)
связывают проверенные исходники с рабочей копией. Старые квитанции ниже относятся
к версии, на которой проводился модельный опыт.

Полный `proposal-114` gate на frozen snapshot завершился успешно:
**92 активных теста, 2 ignored helper-теста**. Родительские тесты запускают
эти helper-процессы и завершают их через SIGKILL.
[Receipt](behavioral-gate.json), [полный лог](behavioral-gate.log) и
[происхождение снимка](proving-snapshot.json) фиксируют исходники, SHA-256,
время gate и отдельные исправления компиляции параллельного P115.
Gate исходного рабочего checkout также завершился **PASS 92/92**; его отдельный
[Working-tree receipt](working-tree-behavioral-gate.json) и [лог](working-tree-behavioral-gate.log) сохранены.
Authority для inference остаётся snapshot receipt с закреплённым binary.

- Opt-in `targeted_v1` замораживает read-only binding только для
  `proposal_writer/refine_proposal` на `versioned_api`; начальный draft сохраняет
  прежний контракт. Advisory-only production adapters отклоняются до dispatch.
- Приватные root/child revisions, ограниченные grants, идемпотентные receipts,
  полное покрытие текущего backlog и проверки всех трёх output hashes связаны
  с принятием одной SQLite generation и artifact index.
- Recovery сохраняет исходный root, выбранную ревизию и бюджет; сохранённый
  ответ применяется без повторного вызова, неизвестный исход send удерживается.
  A→B regression прерывает первый B до staging, повторяет B и принимает его
  собственные точные hashes без доставки приватных байтов A.
- Отдельный file-control API проверен при SIGKILL посреди второго private output,
  после трёх готовых файлов и незакоммиченных generation/index inserts, после
  commit до export и после переключения pointer. Проверены rollback, API/index,
  повторный export и согласованность ранее pinned reader.

Native proof использует реальный executor и детерминированный `fixture` provider;
SIGKILL завершает тестовый процесс, исполняющий executor, а не пользовательский
daemon. File-control использует allowlisted staging fixture, системного producer
и отдельный экспорт уже принятой generation. Consumer aliases — тестовые
адаптеры: production legacy/review/reconciliation readers не мигрированы.
Native targeted file transport остаётся запрещён. Локальные model calls без tools
не доказывают production permission enforcement. Два versioned semantic checks
проверяют конкретные архивные P070-R14 findings; неизвестные findings требуют
независимого review.

## Зарегистрированное модельное исследование

[Текущий протокол](registered-protocol.json): **16 новых ветвей, 31 кандидат**
для слепой оценки всех трёх outputs по неизменным исходным требованиям.
Модель — `qwen3.8:27b-dflash2-nvfp4`; digest зафиксирован в протоколе.
Лимиты: writer **32768**, grader **16384**, context **65536** tokens.
Исторический общий prefix и сравниваемые архивные вызовы сохраняют исходный
лимит **6144**; их время не является современным matched-timing измерением.
[Историческое сравнение](historical-comparison.json) и
[предыдущий протокол](registered-protocol-v2.json) сохранены отдельно.
Трасса текущего v5: `/private/tmp/forge-p114-live-20261209-v5`;
долговременная локальная копия — `.chainworks/research/2026-12-09-p114-v5`.

После gate Rust replay executable копируется и закрепляется SHA-256 в receipt.
Измеряемые ветви вызывают этот binary; Cargo и подготовка binary учитываются
отдельно и не запускаются внутри timed model arms. Синтаксическая валидность и
прохождение ограниченного checker не заменяют слепую содержательную оценку.

## Воспроизведение

Команды приведены для **нового** повтора на соответствующем frozen snapshot,
с сохранёнными архивными входами. Текущий v5 и его результаты не перезаписывать.
Пути снимка и compile-only поправки указаны в [provenance](proving-snapshot.json).

```bash
cd /private/tmp/chainworks-p114-proving-20261209
export CHAINWORKS_CARGO_SCCACHE=off RUSTC_WRAPPER=
export CHAINWORKS_AUTO_CACHE_CLEANUP=0
./scripts/test-gate.sh proposal-114

p114_evidence=docs/evidence/2026-12-09-p114
p114_work=/private/tmp/p114-repeat-NEW_ID
python3 "$p114_evidence/acceptance.py" self-test
python3 "$p114_evidence/acceptance.py" prepare --work "$p114_work"
python3 "$p114_evidence/acceptance.py" check --work "$p114_work"
python3 "$p114_evidence/acceptance.py" gate --work "$p114_work"
python3 "$p114_evidence/acceptance.py" run --work "$p114_work" --max-trials 16
python3 "$p114_evidence/acceptance.py" evaluate --work "$p114_work" --max-evaluations 31
python3 "$p114_evidence/acceptance.py" summarize --work "$p114_work"
```

`prepare` требует архивные входы в `/private/tmp/forge-refinement-M7pekyfo`,
`/private/tmp/forge-presentation-WDMcNwan` и `/private/tmp/forge-acceptance-9Hivh7oD`;
их hashes перечислены в протоколе и historical comparison. Новый `prepare`
создаёт новую регистрацию и слепые labels, а не продолжает текущий эксперимент.
Число ветвей и кандидатов не равно числу model calls: повторные, невалидные и
неопределённые ответы учитываются отдельно; unknown outcome запрещает
автоматический resend.

## Итоги v5

Все **16 ветвей** завершены: **17 запросов автора, 17 полученных ответов**,
неопределённых исходов нет. [Результаты автора](author-trials.json),
[машиночитаемая сводка](model-study-summary.json), [журнал](model-writer.log).

| Проверка | Результат |
|---|---|
| Форматная адресная правка на четырёх исходных проходах | Приняты 4/4, по одному новому вызову; предложение и сводка сохранены |
| Полная регенерация тех же трёх выходов | 0/4 приняты: по две попытки, изменения незаданных JSON-полей; output budget не был причиной отказа |
| Основные три прохода, полная регенерация / правка | 2578,99 / 979,05 с с одинаково начисленным историческим общим prefix; 6 / 3 свежих вызова |
| Отложенная потеря владельца внешнего ожидания | Полная регенерация исправила поле; автоматический grant не выдан, 0 вызовов |
| Отложенная потеря объединённых source links | Полная регенерация отклонена; автоматический grant не выдан, 0 вызовов |
| Содержательная правка P070-R14 | Два ответа с неверно скопированным UUID отклонены; ребёнок не создан |
| Другие три содержательных прохода | Подходящего versioned checker нет; независимое review, 0 вызовов |

Локальный оценщик выполнил **6 вызовов для 3 кандидатов**: ни один ответ не прошёл
точную проверку цитат/JSON Pointer после разрешённого повтора. Он остановлен после
завершения текущего кандидата, без отмены запроса с неизвестным исходом. Остальные
28 локальных оценок не выполнены. [Отклонение от протокола](grader-protocol-deviation.json)
и [журнал](model-grader.log) сохранены; `blind_checks_complete=false` не скрыт.

Отдельный независимый слепой аудит завершён для **всех 31 меток кандидатов**
(23 различных нейтральных пакета). Ревьюеры не видели варианты, время и прежние
оценки; исходные ID, точные цитаты, JSON Pointer и evidence всех трёх выходов
проверены тем же валидатором. [Результаты аудита](independent-blind-audit.json)
содержат каждую оценку и исходные хеши. Это дополнительное доказательство,
которое не заменяет неудавшееся зарегистрированное локальное измерение.

На основных трёх проходах дополнительный аудит даёт **1 full / 12 partial /
1 unresolved** и исходному сохранённому черновику, и содержательной ветви.
**Дополнительных full — 0**, прежний full сохранён. Её время **936,66 с**
превышает исторический контроль со ссылками **848,62 с**; это сравнение разных
серий, без заявления о воспроизводимой современной скорости. Условия включения
по умолчанию не выполнены. Неудачный исходный P106-R4 показан отдельно.

После опыта точная диагностика ошибочного `/basis/run_id` добавлена в native
repair: отклонённый ответ устойчиво читается только для текущего claim/parent,
следующая попытка получает P079-обработанное значение и доверенный UUID. Ответ
не нормализуется, чужие полномочия не принимаются. Это проверено regression
через реальный executor; v5 и его отрицательные результаты не переписаны.
Транспортная ошибка также оставляет отправку unresolved после рестарта.

Gate v5 занял **263,66 с**, отдельная подготовка закреплённого binary —
**77,81 с**. Это расходы проверки, исключённые из времени автора. Полное
инженерное время создания и сопровождения checker не измерялось и не
подставлено как ноль. Production metrics/readback и принудительные разрешения
production provider должны быть доказаны до enrollment.

Каноническое поведение: [reference](../../reference/retained-proposal-drafts-and-repair.md).
Итог реализации и ограничений: [audit R2](../../proposals/114-retained-proposal-drafts-and-targeted-repair_IMPLEMENTATION_AUDIT_R2.md); [R1](../../proposals/114-retained-proposal-drafts-and-targeted-repair_IMPLEMENTATION_AUDIT_R1.md) сохранён как предыдущий checkpoint.
