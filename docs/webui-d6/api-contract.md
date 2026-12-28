# WEBUI-D6: контракт API диалогов

Все маршруты — только на loopback-сервере `harness serve`. Мутации требуют
`X-Harness-CSRF: 1` и совпадающих `Origin`/`Host`; это те же проверки, что у D2–D5.
Ошибки — JSON `{"error":{"code","message"}}`. Версия API прежняя, `api_version` не менялся:
добавлены только поля и три маршрута, старые ответы остаются читаемыми.

## `run_id` и `session_id`

- `run_id` — один ход и его артефакты (`runs/<run_id>/`: журнал, шаги, changes, undo,
  снапшот). Он по-прежнему адресует `GET /runs/{id}`, SSE, Diff, Subagents и Undo.
- `session_id` — разговор, который переживает ходы. Новый диалог получает
  `s-<timestamp>[-n]`; это никогда не `run_id`.
- Каждый ход, отправленный с `session_id`, дополнительно пишет `session_id` в
  `runs/<run_id>/request.json`; ответ `POST /api/v1/runs` возвращает оба id.
- Standalone-прогон (без `session_id`) остаётся читаемым как диалог из одного хода:
  `legacy: true`, `turn_count: 1`, `last_run_id = run_id`. Продолжить его нельзя: запроса с
  этим `session_id` не было.

## `GET /api/v1/sessions`

Список диалогов, новые сверху. Читает `runs/sessions/` и связывает ходы по `session_id`.
Один и тот же список включает повреждённые записи и standalone-прогоны, без миграции.

```json
{
  "source": "sessions",
  "sessions": [
    {
      "session_id": "s-2026-11-08T09-20-00",
      "title": "[remember] alpha-42",
      "preview": "Запомнил: alpha-42",
      "status": "completed",
      "created_at": "2026-11-08T09:20:00",
      "updated_at": "2026-11-08T09:20:04",
      "turn_count": 2,
      "last_run_id": "2026-11-08T09-20-04",
      "legacy": false,
      "state": "readable"
    }
  ]
}
```

`status` — `running`, статус последнего хода (`completed`, `failed`, `cancelled`), `idle`
или `unreadable`. `state` — `readable` или `unreadable`; у повреждённой записи есть
`error`, а `turn_count` считается по найденным ходам. У standalone-прогона есть
дополнительный `run_id`, `legacy: true` и нет `state: unreadable`.

## `POST /api/v1/sessions`

Тело не требуется. Создаёт пустую запись и возвращает `201` с тем же объектом, что в
списке (`turn_count: 0`, `status: "idle"`).

```json
{
  "session_id": "s-2026-11-08T09-20-00",
  "title": "Новый диалог",
  "preview": null,
  "status": "idle",
  "created_at": "2026-11-08T09:20:00",
  "updated_at": "2026-11-08T09:20:00",
  "turn_count": 0,
  "last_run_id": null,
  "legacy": false,
  "state": "readable"
}
```

## `GET /api/v1/sessions/{session_id}`

Запись диалога и его завершённые (или выполняющийся) ходы, новые снизу.

```json
{
  "session_id": "s-2026-11-08T09-20-00",
  "title": "[remember] alpha-42",
  "preview": "Запомнил: alpha-42",
  "status": "completed",
  "turn_count": 2,
  "last_run_id": "2026-11-08T09-20-04",
  "legacy": false,
  "state": "readable",
  "turns": [
    {
      "run_id": "2026-11-08T09-20-00",
      "session_id": "s-2026-11-08T09-20-00",
      "title": "[remember] alpha-42",
      "status": "completed",
      "...": "сводка хода, как в GET /api/v1/runs"
    }
  ]
}
```

`turns` содержит только ходы `completed` и `running`: упавший или отменённый ход не стал
частью разговора, но остаётся доступен через `GET /api/v1/runs/{run_id}`. Для
standalone-прогона `turns` — один элемент с его `run_id`.

Ошибки:

- неизвестный `s-…` — `404 session_not_found`;
- запись есть, но не читается (битый JSON, чужая схема, ссылка) — `409
  session_state_unreadable`; пустая история не подставляется;
- `session_id`, который не является ни диалогом, ни standalone-прогоном — `404
  session_not_found`.

## `POST /api/v1/runs`

Прежний маршрут; добавлено необязательное поле `session_id`.

```json
{
  "message": "[recall] alpha-42",
  "session_id": "s-2026-11-08T09-20-00"
}
```

Ответ `202` (новый ход) или `200` (идемпотентный повтор):

```json
{
  "run_id": "2026-11-08T09-20-04",
  "session_id": "s-2026-11-08T09-20-00",
  "created": true,
  "status": "running",
  "events_url": "/api/v1/runs/2026-11-08T09-20-04/events"
}
```

Без `session_id` создаётся standalone-прогон, `session_id` в ответе равен `null`.
С `session_id` сервер обязан найти читаемую запись до запуска. Ошибки:

- `422 invalid_session_id` — id не проходит проверку компонента пути;
- `404 session_not_found` — записи нет (включая попытку продолжить standalone-прогон);
- `409 session_state_unreadable` — запись повреждена; новый пустой контекст не подставляется;
- `409 session_busy` — у диалога уже есть активный ход; второй запрос отклонён до запуска,
  история первого не теряется;
- `429 too_many_runs` — исчерпан глобальный лимит параллельных прогонов; отказ не оставляет
  reservation на `session_id`, поэтому после завершения активного прогона тот же диалог
  принимается с `202`, а не получает ложный `409 session_busy`;
- остальные ошибки сообщений, идемпотентности и CSRF — как в D2.

## `GET /api/v1/runs/{run_id}`

Добавлены `session_id` (или `null`) и `legacy` (boolean). `legacy: true` означает прогон,
созданный без диалога; он читается, но не продолжается. Остальные поля не менялись.

## Хранение

`runs/sessions/<session_id>/session.json`, схема `harness.dialogue.v1`:

```json
{
  "schema": "harness.dialogue.v1",
  "session_id": "s-2026-11-08T09-20-00",
  "created_at": "2026-11-08T09:20:00",
  "updated_at": "2026-11-08T09:20:04",
  "turns": 2,
  "last_run_id": "2026-11-08T09-20-04",
  "messages": [
    {"role": "user", "content": "[remember] alpha-42"},
    {"role": "assistant", "content": "Запомнил: alpha-42"},
    {"role": "user", "content": "[recall] alpha-42"},
    {"role": "assistant", "content": "Помню: alpha-42"}
  ]
}
```

`messages` — ровно та история, которую следующий ход передаёт провайдеру; system-промпт
не хранится и обновляется при `Conversation::begin`. Запись заменяется атомарно, только
после успешного терминального хода. Секреты прогоняются через тот же `redact_secrets`,
что и журнал; ключи провайдера в API, SSE и браузерное хранилище не попадают.
