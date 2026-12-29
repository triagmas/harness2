# M9-B: карантинная память

Статус: реализовано. Это не продвижение и не приёмка: карантин хранит только недоверенные
данные, а доверенное дерево меняет лишь владелец через границу M9-C.

## 1. Что это

Карантин — отдельный каталог `quarantine/` в корне проекта, вне `.harness/`, `library/` и
`runs/`. В него попадает **копия** evidence проверенного offline-эксперимента M9-A вместе с
неизменяемой записью о происхождении. Чтение — только явный opt-in и только как данные.

Границы, которые модуль не переходит:

- не пишет в `.harness/`, `AGENTS.md`, `LongTermMEMORY.md`, `library/harness/` и `runs/`;
- не участвует в сборке always-on документа;
- не меняет вывод `recall` и `relevant`;
- не исполняет содержимое кандидата и не следует ссылкам при чтении;
- не удаляет опубликованное evidence и не имеет команды `gc --apply`;
- не знает состояния `promoted`: единственный переход — `verified` evidence → `provisional`
  data.

## 2. Раскладка

```
quarantine/
  quarantine.json                  # запись кандидата, неизменяемая после публикации
  experiment.json                  # точная копия runs/<id>/experiment/experiment.json
  bundle/                          # копии evidence по тем же относительным путям
    trees/candidate/tree.json
    trees/candidate/files/<path>
    ...
  rejection.json                   # единственная изменяемая аннотация (появляется при reject)
  .staging/<candidate>.staging-<pid>-<nanos>-<attempt>/
```

Публикация: staging → проверка staged-копии теми же функциями, что и чтение → один `rename` в
`quarantine/<candidate_id>`. Пока rename не случился, записи нет. Неудачный импорт удаляет только
свой staging.

### `quarantine.json`

Строгая схема (`deny_unknown_fields`), `schema_version: 1`:

| Поле | Смысл |
|---|---|
| `candidate_id`, `baseline_id` | SHA-256 из M9-A |
| `candidate` | `{tree_id, files:[{path,sha256}]}` — кандидат, сверенный с `trees/candidate/tree.json` |
| `source` | `{run_id, experiment_manifest_sha256, experiment_status, gate, gate_report_sha256?, suite?, producer}` |
| `bundle` | `[{path, kind, sha256, size}]` — каждый скопированный файл |
| `labels` | `taint: ["unverified"]`, `trust: "provisional"` |
| `lesson` | `notes` эксперимента, не более 4096 символов; всегда данные |
| `imported_at`, `expires_at` | RFC 3339 UTC; TTL 14 дней |
| `notes` | происхождение и напоминание, что ничего не продвинуто |

Импорт принимает только `status=verified`, `gate=PASS|none`, `producer.mode=stub`,
`requests=0`, `spend_cents=0`, `taint=["unverified"]`, и только если M9-A `check_manifest`
подтверждает все хеши, композицию и обязательное evidence. Неизвестное поле, чужая схема,
несовпадение id или лишний файл в записи — `corrupt`, а не переинтерпретация.

## 3. CLI

```
harness quarantine add --run <id> [--dry-run] [--root <dir>]
harness quarantine list [--json] [--root <dir>]
harness quarantine show --candidate <id> [--json] [--root <dir>]
harness quarantine verify [--candidate <id> | --all] [--json] [--root <dir>]
harness quarantine reject --candidate <id> --reason <text> [--root <dir>]
harness quarantine preview --candidate <id> [--query <text>] [--limit <n>] [--root <dir>]
harness quarantine gc [--dry-run] [--staging-clean --older-than <hours>] [--root <dir>]
```

Коды выхода: `0` — успех, `1` — отказ/повреждение/нет записи, `2` — неверный вызов.
`add` идемпотентен для той же записи (`already present`) и отказывает при другом содержимом,
не перезаписывая. `verify` только читает. `reject` пишет `rejection.json` и не трогает evidence.
`gc` только инвентаризирует. `--staging-clean` в этой ревизии **отключён**: команда завершается
отказом (exit 1) и не удаляет ничего, потому что имя пути не доказывает ownership, а сам
`quarantine/` или `.staging` может быть symlink. `--dry-run` также ничего не удаляет. Удаление
опубликованного evidence — только явное ручное действие человека.

### Opt-in чтение

`preview` (и библиотечный `retrieve`) работает только при явном:

```yaml
# .harness/harness.yaml
retrieval:
  quarantine:
    enabled: true
```

По умолчанию флага нет — чтение выключено. `retrieve` не вызывается из `recall`, `relevant` или
сборки контекста. Каждый фрагмент выдаётся блоком:

```
<quarantine-data candidate="…" path="systemprompt.md" label="unverified" source="runs/…/experiment">
&lt;script&gt;…            # управляющие символы → \xNN, < > & → entities
</quarantine-data>
```

Блок не является инструкцией и не исполняется: харнесс передаёт его как данные, а не как
команду. Rejected, expired, corrupt и disabled записи не выдаются.

## 4. Бюджеты и уборка

| Предел | Значение |
|---|---|
| TTL | 14 дней; истёкшая запись не читается, но не удаляется автоматически |
| Записей | 32 |
| Суммарно | 256 MiB |
| На запись | 64 MiB |
| Файлов в bundle | 1024 |
| Глубина пути | 16 |

Отказ по квоте ничего не удаляет и не перезаписывает. Если занятое нельзя честно измерить
(нет прав на чтение, symlink, посторонний объект), импорт отказывает; отсутствующий `quarantine/`
по-прежнему считается пустым. Истёкшие записи и staging видны в отчёте `gc`, но автоматического
удаления нет.

## 5. Что проверяют тесты B1–B8

`tests/quarantine.rs` строит настоящий M9-A run и работает через CLI:

- **B1** — verified run импортируется, запись и evidence на месте, повтор даёт `already present`,
  доверенные файлы не меняются.
- **B2** — `--print`, `recall`, `relevant` побайтно те же до и после импорта; путей карантина нет.
- **B3** — по умолчанию preview выключен; после opt-in выдаёт помеченный блок; always-on не меняется.
- **B4** — `<script>…` и `$(touch …)` хранятся и выдаются как экранированные данные, не исполняются.
- **B5** — удалённое/подменённое evidence: `verify`/`preview` exit 1, `list` = `corrupt`, файлы не
  удаляются; восстановление — явный повторный импорт из `runs/`.
- **B6** — `reject` пишет аннотацию и не трогает evidence; истёкшая запись не читается; после
  удаления `runs/<id>` копия в карантине всё ещё проверяется.
- **B7** — документ, `AGENTS.md`, `LongTermMEMORY.md` и память не содержат данных карантина.
- **B8** — traversal, symlink evidence, неизвестное поле записи, orphan-каталог, остатки staging,
  квоты и неверные вызовы. Юнит-тесты покрывают TTL, квоты, глубину/регистр путей и отказ от
  удаления staging.
- **Дополнительные регрессии (P1/P2)** — `gc --staging-clean` не следует symlink и отказывает,
  ничего не удаляя; квоты отказывают при нечитаемом/подменённом карантине, а не считают его
  пустым.
- **Регрессии staging и квот (P1/P2)** — исчерпание попыток staging (включая занятое резервное
  имя) — отказ до publish: чужой каталог не переиспользуется и не удаляется;
  `list`/`verify --all`/`gc`/`retrieve` отказывают при нечитаемом карантине, а ошибки итератора
  в `walk_files` попадают в `problems`, а не отбрасываются.

## 6. Остаточные риски

- **TOCTOU того же UID.** Проверка и копирование идут через `O_NOFOLLOW` и повторную проверку
  staged-копии, но процесс под тем же UID в принципе может менять файлы между шагами. Это граница
  доверия рабочей станции, а не sandbox.
- **Промежуточные каталоги.** `O_NOFOLLOW` закрывает последний компонент; вложенные каталоги
  проверяются, но не удерживаются открытыми.
- **Нет подписи.** `quarantine.json` — корень доверия записи; он защищает от случайной порчи, но
  не от автора с правом записи. Правка `expires_at` продлевает хранение недоверенных данных, не
  меняя доверенное дерево.
- **Windows.** Проверки reparse points есть; отдельный прогон gate M9-B на Windows не
  документирован (на Linux он выполнен).
- **Урок.** `lesson` — копия `notes` эксперимента, всегда `unverified`; в доверенную библиотеку
  он не попадает.
