# Фикстуры `harness eval-gate`

Настоящие, но маленькие данные: suite 1.0.0 объявляет пять обязательных кейсов и один явно
необязательный (`optional-latency`, `not_run`). `baseline.json` — сохранённые результаты базы,
остальные файлы — кандидаты. Evidence лежит рядом и проверяется гейтом на существование и
непустоту.

| Кандидат | Что проверяет | Ожидание |
|---|---|---|
| `candidate-reference.json` | те же поведения, что у baseline, но другое число шагов | `PASS`, exit 0 |
| `candidate-degraded.json` | провал ожидания вывода, отказ инструмента, прерванный прогон | `FAIL`, exit 1, три объяснённые регрессии |
| `candidate-not-run.json` | обязательный кейс не запускался | `FAIL`, exit 1 |
| `candidate-zero-steps.json` | `pass` при `steps=0` | `FAIL`, exit 1: противоречие не засчитывается |
| `candidate-missing.json` | результата одного кейса нет | `INCONCLUSIVE`, exit 3 |
| `candidate-extra-case.json` | лишний кейс, которого нет в suite | `INCONCLUSIVE`, exit 3 |
| `candidate-spec-mismatch.json` | кейс снят против другой спецификации | `INCONCLUSIVE`, exit 3 |
| `candidate-wrong-suite.json` | результаты от другой версии suite | `INCONCLUSIVE`, exit 3 |
| `candidate-missing-evidence.json` | `pass` со ссылкой на отсутствующий evidence | `FAIL`, exit 1 |
| `candidate-traversal-evidence.json` | evidence `../../../README.md` вне каталога результатов | `FAIL`, exit 1: путь отвергнут |
| `candidate-invalid.json` | битый JSON | `INCONCLUSIVE`, exit 3 |
| `zero-run/*.json` | мягкие rules, обе стороны `not_run` | `INCONCLUSIVE`, exit 3: нет фактического прогона |
| `all-fail/*.json` | мягкие rules, обе стороны `fail`, ни одного pass | `FAIL`, exit 1: нет подтверждённого pass |

`candidate-reference.json` и `candidate-degraded.json` — фальсифицирующий negative control: на
одних и тех же suite и baseline ухудшение обязано перевернуть вердикт из PASS в FAIL.

`candidate-traversal-evidence.json` показывает, что evidence не подтверждает `pass`, если путь
выходит за каталог результатов. `zero-run/` — отдельная мини-suite: её мягкие rules разрешают
`not_run`, но фиксированный инвариант достаточности не даёт PASS без единого реально пройденного
кейса; `all-fail/` показывает, что фактические провалы без единого pass дают FAIL. Symlink escape проверяется unit-тестом на Unix; Windows-тесты не создают symlink.

Запуск из корня репозитория:

```sh
cargo run -- eval-gate --suite tests/fixtures/eval-gate/suite.json \
  --baseline tests/fixtures/eval-gate/baseline.json \
  --candidate tests/fixtures/eval-gate/candidate-degraded.json --out runs/gate
```
