# API v1: контракт D4 (аддитивное расширение)

Контракт D2/D3 не менялся: те же `GET /health`, `GET /runs`, `GET /runs/{run_id}`,
`POST /runs`, `POST /runs/{run_id}/cancel`, SSE `GET /runs/{run_id}/events`,
`POST /runs/{run_id}/permissions/{request_id}/resolve`. D4 добавляет только два GET-маршрута
и два refresh-события. Все ответы — JSON; ошибки — `{"error":{"code":"...","message":"..."}}`.

## Транспорт и защита

- Только loopback (`127.0.0.1`/`::1`); `Host` обязан быть loopback-именем, `Origin` — при
  наличии совпадать с `Host`. CORS не включён.
- Новые маршруты — только чтение, поэтому CSRF-заголовок не требуется; мутации D2/D3
  по-прежнему требуют `X-Harness-CSRF: 1`.
- `run_id` валидируется тем же `safe_run_dir`: путь не выходит из `runs/`, `..`, `.` и
  абсолютные пути отвергаются, неизвестный id — `404 run_not_found`.
- Оба ответа ограничены по объёму. Полный артефакт остаётся на диске; API-страница
  помечает усечение.

## `GET /api/v1/runs/{run_id}/changes`

Отдаёт `runs/<run_id>/changes.json`, трансформированный для браузера.

- `200` — файл есть и валиден. `state` — `running`, `final`, `interrupted` или `unavailable`.
- `200` c `state: "unavailable"` — прогон существует, но `changes.json` нет (прогон до D4
  или артефакт удалён). Это **не** «изменений нет»; `reason` объясняет, `coverage` — все
  `unavailable`, `summary` пуст.
- `200` c `state: "interrupted"` — прогон уже терминален, но финальная сверка не
  закоммитилась; отдан последний живой снимок, в `notes` добавлена причина.
- `404 run_not_found` — нет такого прогона или id небезопасен.
- `500 changes_unreadable` — файл есть, но не читается или схема не
  `harness.changes.v1`. Экран покажет ошибку, а не пустоту.

### Форма

```json
{
  "schema": "harness.changes.v1",
  "run_id": "2026-11-07T03-23-40",
  "state": "final",
  "revision": 4,
  "updated_at": "2026-11-07T03:23:52Z",
  "baseline": {
    "captured_at": "2026-11-07T03:23:40Z",
    "files": 128,
    "complete": true,
    "truncated": false
  },
  "coverage": {
    "write_edit": "complete",
    "bash": "not_used",
    "scan": "complete",
    "external": "none_detected",
    "final_scan": "matched"
  },
  "limits": {
    "max_files": 200,
    "max_file_bytes": 1048576,
    "max_diff_chars": 65536,
    "max_total_diff_chars": 524288,
    "max_snapshot_bytes": 67108864
  },
  "summary": {
    "files": 1,
    "attributed": 1,
    "unattributed": 0,
    "added": 0,
    "modified": 1,
    "deleted": 0,
    "renamed": 0,
    "binary": 0,
    "redacted": 0,
    "lines_added": 1,
    "lines_removed": 1,
    "truncated": false
  },
  "files": [
    {
      "path": "known.txt",
      "change": "modified",
      "source": "edit",
      "attribution": "exact",
      "binary": false,
      "redacted": false,
      "sensitive": false,
      "size_before": 17,
      "size_after": 16,
      "lines_added": 1,
      "lines_removed": 1,
      "diff": "--- a/known.txt\n+++ b/known.txt\n@@ -1,3 +1,3 @@\n alpha\n-beta\n+BETA\n gamma\n",
      "diff_truncated": false,
      "baseline_match": true,
      "calls": 1,
      "verification": "matched",
      "notes": []
    }
  ],
  "unattributed": [],
  "notes": [],
  "errors": [],
  "truncated": false,
  "view": {
    "files_total": 1,
    "files_shown": 1,
    "unattributed_total": 0,
    "unattributed_shown": 0,
    "diff_truncated": false,
    "limits": {
      "files": 100,
      "unattributed": 100,
      "diff_chars": 32000,
      "diff_total_chars": 400000
    }
  }
}
```

Поля файла:

- `change`: `added`, `modified`, `deleted`, `renamed`. `created` встречается только у
  `unattributed` (создание вне `write`/`edit`).
- `source`: последний инструмент (`write` или `edit`), который писал файл.
- `calls`: сколько отслеженных вызовов свелось в эту карточку. `1` — один вызов; больше —
  несколько `write`/`edit` по одному пути.
- `attribution`: `exact` только когда baseline совпал и между вызовами файл не менялся
  никем, кроме `write`/`edit`; иначе `uncertain` с причиной в `notes`. Флаг
  межоперационного вмешательства **накопительный**: если хотя бы один переход между
  отслеженными вызовами показал чужое состояние, карточка остаётся `uncertain` до конца
  прогона, даже когда последующие переходы чистые и финальный скан совпал. Нетто-дифф
  может скрыть текст внешней правки (`one→two`, внешнее `two→outside`, `outside→three`,
  `three→four`), поэтому возврат к `exact` был бы ложью. `unattributed` в `files` не
  встречается — такие изменения лежат в `unattributed`.
- `verification`: итог сверки с финальным сканом — `matched`, `unverified`,
  `post_tool_modified`, `post_tool_deleted` или `post_tool_created`. Поле отсутствует, пока
  прогон жив (финального скана ещё не было).
- `omitted`: `sensitive`, `binary`, `too_large` или `unreadable`; при нём `diff` обычно
  `null`, а причина честно объясняет отсутствие текста.
- `baseline_match`: `true`/`false`, `null` — сравнение невозможно (двоичный/большой файл
  или baseline без хэша).
- `diff` — unified diff **от состояния на старте прогона до текущего конца**. Правки
  сворачиваются: `write` «one» + `edit` «one»→«two» дают один дифф `alpha`→`two`, а не
  карточку последнего вызова. Если содержимое на старте не сохранилось (бюджет снимков,
  секрет, двоичный файл), дифф относится к последнему вызову и карточка честно `uncertain`.
  `diff_truncated` — обрезан лимитом артефакта или API.

### Кумулятивный итог и финальная сверка

- Карточка файла — это **сеть** изменений относительно старта прогона. Возврат к исходному
  содержимому, а также создание и удаление файла в одном прогоне дают **ноль**: карточки
  нет, `summary.lines_added/removed` не растут, в `notes` появляется объяснение.
- Финальный скан **не пропускает** уже атрибутированные пути. Ожидаемое состояние после
  последнего `write`/`edit` (хэш и размер) сравнивается с реальным концом прогона:
  - `matched` — файл не менялся после отслеженного вызова;
  - `post_tool_modified` / `post_tool_deleted` / `post_tool_created` — файл изменился,
    исчез или появился после вызова (bash, внешний редактор, другой прогон). `attribution`
    становится `uncertain`, дифф пересобирается по реальному концу, `coverage.final_scan`
    становится `mismatch`, а `coverage.external` — `unattributed_bash_or_external`/
    `unattributed_external_excluded`;
  - `unverified` — проверить нельзя (двоичный/большой/секретный файл, исключённая область
    вроде `target/` или `node_modules/`, усечённый скан). Это не «изменений нет»:
    `coverage.final_scan` становится `partial`.
- `coverage.final_scan`: `pending` (прогон жив), `matched`, `partial` или `mismatch`.

### Coverage

| Поле | Значения | Смысл |
| --- | --- | --- |
| `write_edit` | `complete`, `partial`, `unavailable` | все ли `write`/`edit` удалось захватить |
| `bash` | `not_used`, `untracked`, `unavailable` | shell не трассируется; `untracked` — bash вызывался, `not_used` — не вызывался |
| `scan` | `complete`, `partial`, `unavailable` | обход дерева на старте/финише |
| `external` | `none_detected`, `unattributed_bash_or_external`, `unattributed_external_excluded`, `unknown`, `unavailable` | есть ли изменения вне прогона (включая `post_tool_*` у атрибутированных файлов) |
| `final_scan` | `pending`, `matched`, `partial`, `mismatch`, `unavailable` | сверка ожидаемого конца после последнего `write`/`edit` с реальным финальным сканом |

Если `bash` — `untracked`, отсутствие `files` **не означает** «изменений нет»: это явно
написано и в `coverage`, и в UI.

### Привязка и пути

`changes.json` обязан содержать `run_id` запрошенного прогона; иначе API отвечает ошибкой
`500 changes_unreadable`, а не показывает чужой артефакт. Все `files[].path/old_path` и
`unattributed[].path/old_path` дополнительно проверяются как относительные пути проекта:
абсолютные пути, диски `C:` и `..` выбрасываются, в `notes[]` появляется предупреждение;
управляющие символы в путях также не принимаются. Записи субагентов с чужим `run_id` не показываются (`state: "partial"`,
объяснение в `errors[]`); их `deliverable`/`transcript` обнуляются, если путь не
относительный.

### Unattributed

```json
{
  "path": "build/out.txt",
  "change": "created",
  "reason": "bash_untracked",
  "size_after": 12,
  "binary": false,
  "sensitive": false
}
```

`reason` — `bash_untracked` (был bash, точную команду сопоставить нельзя) или `external`
(прогон bash не использовал). Диффа здесь нет by design: источник изменения неизвестен.
Переименование содержит `old_path`.

### Refresh-событие

После `tool.completed` для `write`/`edit`/`bash` сервер пишет в журнал:

```json
{"type": "changes.updated", "payload": {"run_id": "...", "tool": "edit", "ran": true}}
```

Событие не содержит диффа и не является источником истины. Потерянный кадр ничего не
ломает: экран перечитывает `GET .../changes`; SSE-реплей доставит событие заново.

## `GET /api/v1/runs/{run_id}/subagents`

Отдаёт все структурированные записи `runs/<run_id>/subagents/*.json`.

- `state`: `ok`, `empty`, `partial`, `unavailable`.
  - `empty` — прогон существует, записей и старого markdown нет.
  - `partial` — часть записей не прочиталась/повреждена; `errors[]` содержит причины.
  - `unavailable` — есть только legacy markdown (D3 и раньше); `legacy_markdown: true`.
- `404`/`500` — как у `changes`. `500 subagents_unreadable` также возвращается, если
  `runs/<id>/subagents/` подменён симлинком/junction или его реальный путь уходит за пределы
  каталога прогона: API не читает чужой каталог и не выдаёт его записи за историю прогона.
- Запись публикуется атомарно (временный файл + `rename`), поэтому параллельное чтение не
  видит обрезанный JSON. Отдельный файл-симлинк внутри `subagents/` по-прежнему отвергается.
- Запись `running` у терминального прогона превращается в `interrupted`: вложенный запуск
  не отчитался, и спиннер навсегда был бы ложью.
- Не больше 100 записей; при усечении `truncated: true`, а `summary.total` остаётся
  настоящим числом.

```json
{
  "schema": "harness.subagents.v1",
  "run_id": "2026-11-07T03-23-40",
  "state": "ok",
  "reason": null,
  "legacy_markdown": false,
  "records": [
    {
      "schema": "harness.subagent.v1",
      "id": "1762485820123-001-reviewer",
      "run_id": "2026-11-07T03-23-40",
      "role": "reviewer",
      "description": "Ревьюит готовый дифф или участок кода",
      "task": "проверь known.txt",
      "status": "completed",
      "started_at": "2026-11-07T03:23:41Z",
      "finished_at": "2026-11-07T03:23:43Z",
      "duration_ms": 1840,
      "depth": 1,
      "tools": ["read", "bash"],
      "model": "local-stub",
      "steps": [
        {
          "summary": "read AGENTS.md",
          "tool": "read",
          "verdict": "allow",
          "ran": true,
          "output": "…",
          "output_truncated": false,
          "arguments": {"path": "AGENTS.md"}
        }
      ],
      "step_count": 1,
      "steps_truncated": false,
      "report": "Готово: …",
      "report_truncated": false,
      "error": null,
      "deliverable": "deliverables/reviewer.md",
      "transcript": "subagents/reviewer.md"
    }
  ],
  "summary": {
    "total": 1,
    "shown": 1,
    "running": 0,
    "completed": 1,
    "failed": 0,
    "cancelled": 0,
    "incomplete": 0,
    "interrupted": 0,
    "steps": 1,
    "duration_ms": 1840,
    "roles": ["reviewer"]
  },
  "errors": [],
  "truncated": false
}
```

`steps` — реальные `Step` вложенного `Agent`: `verdict` (`allow`/`deny`/`ask`), `ran`
(`false` для запрещённого вызова), `output` (обрезан до 4000 символов с флагом),
`arguments` (редактированные). `report` — финальный текст роли (до 32 000 символов),
`deliverable` — путь относительно каталога прогона. Задача и отчёт проходят редакцию
секретов.

### Refresh-событие

```json
{"type": "subagent.updated", "payload": {"run_id": "...", "tool": "task", "ran": true}}
```

Так же, как `changes.updated`, это только сигнал перечитать артефакт.

## Граница каталога субагентов

Перед чтением и **каждой** записью `subagents/` и `deliverables/` проверяется, что это
настоящий каталог (не симлинк, не Windows junction/reparse point), а его канонический
путь — прямой ребёнок канонического каталога прогона. Иначе операция падает с явной
ошибкой: субагент не может прочитать или записать данные другого прогона или проекта.

`Invocation` не держит путь записи, полученный в `begin`: он хранит каталог прогона и
выводит `<id>.json` заново. `finish` вызывается после произвольного по длительности
вложенного прогона, поэтому перед записью повторяет `safe_run_subdir` и
`check_record_path`. Если между `begin` и `finish` каталог `subagents/` заменён
симлинком/junction на существующий внешний каталог, `finish` возвращает явный отказ и не
создаёт ни `.<id>.json.tmp`, ни `<id>.json` снаружи. Запись `begin` при этом остаётся в
реальном каталоге как честный `running`; она не переносится и не удаляется.

Предсказуемое имя `<id>.json.tmp` — тоже цель подмены: `write_atomic` отказывается писать
через существующий симлинк/reparse point и через не-обычный файл, потому что `fs::write`
следует финальному компоненту. Остаточный TOCTOU (подмена каталога или файла между
проверкой и системным вызовом локальным атакующим) задокументирован в `threat-model.md`:
std не даёт `openat`, поэтому гарантия — против уже подменённого каталога/файла, а не против
активного локального гонщика.

## Чего в API нет

- Нет `POST .../changes/apply`, `.../revert`, `.../commit` и любых мутаций по диффу.
- Нет записи диффа в SSE: поток остаётся журналом шагов, а не каналом данных.
- Нет доступа к путям вне `runs/<run_id>/`: оба маршрута используют общий безопасный
  читатель и не перечисляют другие проекты.
