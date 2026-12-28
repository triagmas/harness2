# API v1: контракт D3 (аддитивное расширение)

Базовый контракт D2 не менялся: те же `GET /api/v1/health`, `GET /api/v1/runs`,
`GET /api/v1/runs/{run_id}`, `POST /api/v1/runs`, `POST /api/v1/runs/{run_id}/cancel`,
SSE `GET /api/v1/runs/{run_id}/events`. D3 добавляет два типа событий и один маршрут.
Все ответы — JSON; ошибки — `{"error":{"code":"...","message":"..."}}`.

## Инварианты транспорта

- Сервер слушает только loopback (`127.0.0.1`/`::1`), проверяет `Host` (только loopback
  имена) и `Origin` (если он есть, host:port обязан совпасть с `Host`).
- Любая мутация требует `X-Harness-CSRF: 1`. Без него — `403 csrf_required`; чужой
  `Origin` — `403 bad_origin`; не-loopback `Host` — `403 bad_host`.
- CORS не включён. Кросс-доменный браузерный запрос не сможет ни прочитать ответ, ни
  выставить кастомный заголовок без preflight, который сервер не разрешает.
- `run_id` валидируется как id запуска; `request_id` — `perm_` + 32 hex
  (длина 37). Идентификатор запроса непредсказуем и дополнительно связан с серверным
  реестром: подставленный/угаданный id не даёт доступа к чужому вызову.
- Все сохраняемые события проходят ту же редакцию секретов провайдера, что и D2.

## Событие `permission.requested`

Пишется в `runs/<run_id>/events.jsonl` и приходит по SSE **до** того, как run-поток
начнёт ждать. `seq`/`id`/`ts` — стандартный конверт SSE D2.

```json
{
  "type": "permission.requested",
  "payload": {
    "run_id": "2026-11-07T03-23-40",
    "request_id": "perm_0123456789abcdef0123456789abcdef",
    "tool": "bash",
    "summary": "bash printf approved >> permission-proof.txt",
    "preview": "printf approved >> permission-proof.txt",
    "preview_truncated": false,
    "arguments": { "command": "printf approved >> permission-proof.txt" },
    "verdict": "ask",
    "deadline": "2026-11-07T03:25:40Z",
    "timeout_seconds": 120
  }
}
```

- `preview` — серверное, ограниченное 2000 символами представление уже
  провалидированного аргумента: для `bash` — `command`, для остальных — `path`, иначе
  JSON. UI обязан показывать его как текст; это не отдельный вызов.
- `preview_truncated` — `true`, если `preview` обрезан. Такой предпросмотр нельзя
  показывать как весь вызов и нельзя разрешать по нему (R01): UI скрывает обрезанный
  текст, показывает предупреждение и полные `arguments` в отдельном прокручиваемом
  диалоге; кнопка разрешения заблокирована, пока полный вызов не показан. Отказ
  доступен всегда. Данные после `[truncated]` не отбрасываются: `arguments` содержит
  тот же вызов целиком.
- `arguments` — полный аргумент того же вызова. Клиент не может предложить свои
  аргументы: тело resolve их не содержит.
- `verdict` всегда `"ask"`; `Allow`/`Deny` правил сюда не попадают.
- `deadline` — UTC ISO-8601 (`Z`), `timeout_seconds` — текущая настройка сервера.
- Запрос уже зарегистрирован на сервере к моменту публикации события. Если журнал
  отверг запись, событие не появляется, инструмент не выполняется, run завершается
  ошибкой журнала (fail closed).

## Событие `permission.resolved`

Пишется ровно один раз на запрос — перед тем, как run-поток вернётся к исполнению
(или отказу). Для таймаута и отмены тоже пишется `deny` с причиной.

```json
{
  "type": "permission.resolved",
  "payload": {
    "run_id": "2026-11-07T03-23-40",
    "request_id": "perm_0123456789abcdef0123456789abcdef",
    "tool": "bash",
    "summary": "bash printf approved >> permission-proof.txt",
    "arguments": { "command": "printf approved >> permission-proof.txt" },
    "decision": "allow_once",
    "reason": "user_allow_once",
    "deadline": "2026-11-07T03:25:40Z"
  }
}
```

| `decision` | `reason` | Значение |
|---|---|---|
| `allow_once` | `user_allow_once` | человек разрешил именно этот вызов |
| `deny` | `user_denied` | человек отклонил |
| `deny` | `timeout` | дедлайн истёк, никто не ответил |
| `deny` | `cancelled` | запуск отменён, пока вопрос ждал |

После `permission.resolved` ядро либо исполняет тот же вызов (`allow_once`), либо
пишет отказ инструмента (`deny`); в журнале это видно как обычный `tool.completed`.

R01: запись `permission.resolved` выполняется **до** публикации решения и до ответа
HTTP. Поэтому `200` означает «решение уже в журнале», а не «поставлено в очередь».
Если запись не удалась, решение не публикуется, инструмент не исполняется, run
завершается ошибкой журнала (fail closed).

## Событие `permission.suppressed`

Пишется, когда разрешение было зафиксировано, но исполнять его уже нельзя: отмена
или дедлайн наступили между коммитом решения и фактическим запуском инструмента.
Событие идёт после `permission.resolved`; `decision` в нём — `allow_once`, но вызов
не выполнялся. UI показывает карточку как «разрешение не исполнено».

```json
{
  "type": "permission.suppressed",
  "payload": {
    "run_id": "2026-11-07T03-23-40",
    "request_id": "perm_0123456789abcdef0123456789abcdef",
    "tool": "bash",
    "arguments": { "command": "printf approved >> permission-proof.txt" },
    "decision": "allow_once",
    "reason": "cancelled"
  }
}
```

`reason` — `cancelled` или `timeout`. Если журнал не принял и это событие, run всё
равно не исполняет вызов: отмена уже выставлена, а run завершается ошибкой журнала.

## `POST /api/v1/runs/{run_id}/permissions/{request_id}/resolve`

Одно решение для одного конкретного запроса.

Заголовки: `Content-Type: application/json`, `X-Harness-CSRF: 1`; `Origin`, если
передан, должен совпадать с `Host`.

```json
{ "decision": "allow_once" }
```

Допустимые значения: `"allow_once"` или `"deny"` (пробелы по краям обрезаются).
Других полей для выбора инструмента нет; лишние поля игнорируются, но не влияют на
исполнение — оно берётся из серверной записи.

| HTTP | `error.code` / `status` | Когда |
|---|---|---|
| `200` | `{"status":"resolved","journal_committed":true}` | решение впервые зафиксировано в журнале; run разбужен |
| `200` | `{"status":"already_resolved","journal_committed":true}` | повтор **того же** решения; второй раз ничего не исполняется |
| `409` | `permission_conflict` | запрос уже решён противоположным решением |
| `409` | `permission_stale`, `reason`: `cancelled`/`expired`/`unknown` | опоздавшее решение: запуск отменён, дедлайн истёк, запрос завершён/чужой/неизвестен |
| `500` | `permission_journal_failed` | решение не записано в журнал; оно не опубликовано и не исполняется |
| `422` | `invalid_decision` | `decision` не `allow_once`/`deny` |
| `403` | `csrf_required` / `bad_origin` / `bad_host` | не пройдена проверка транспорта |

Приоритет линеен и проверяется под тем же замком, что и коммит: отмена и дедлайн
сильнее любого решения. Поэтому `allow_once` после отмены/истечения получает
`409 permission_stale` и не исполняется даже при гонке с отменой. Ответ несёт
`reason`, чтобы UI различал отменённый и истёкший запрос.

`409 permission_stale` — ожидаемый ответ для опоздавшего разрешения после таймаута,
отмены или перезапуска. Клиент не должен повторять его как «успех» и не должен
показывать кнопки для такого запроса.

### Пример

```sh
curl -sS -X POST \
  -H 'Content-Type: application/json' \
  -H 'X-Harness-CSRF: 1' \
  -d '{"decision":"allow_once"}' \
  "http://127.0.0.1:4173/api/v1/runs/$RUN_ID/permissions/$REQUEST_ID/resolve"
```

## Health

`GET /api/v1/health` теперь сообщает режим разрешений:

```json
{
  "permissions": { "mode": "ask_each_time", "timeout_seconds": 120 }
}
```

`mode` фиксирован: постоянных грантов и «разрешить всё» API не предлагает.

## SSE и восстановление

- `permission.requested`, `permission.resolved` и `permission.suppressed` — обычные
  события журнала: они проигрываются при реконнекте (`Last-Event-ID`/`?after=`),
  поэтому перезагрузка страницы в пределах дедлайна восстанавливает ожидающий вопрос,
  а после отмены карточка не выглядит вечно ожидающей.
- Терминальное событие закрывает поток; detail возвращает тот же журнал.
- Если процесс сервера остановился, осиротевший `running` помечается `failed`; в
  журнале может остаться `permission.requested` без `permission.resolved`. UI обязан
  показать такое состояние как `stale` (без кнопок), а не как ожидающее решение.
