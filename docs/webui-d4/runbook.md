# Runbook: D4 локально

Всё ниже работает без сети и без платных провайдеров: модель — локальный
`harness-stub`, проект — одноразовый каталог. Не запускайте проверки на реальном рабочем
проекте: D4 пишет артефакты в его `runs/`.

## 1. Сборка

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo build --bins
cd web && npm ci && npm run typecheck && npm run lint && npm run build
```

`harness` и `harness-stub` из `target/debug/` нужны и для ручного прогона, и для
Playwright-фикстуры.

## 2. Ручной прогон

```sh
harness-stub --port 4199 &
HARNESS_BASE_URL=http://127.0.0.1:4199 \
HARNESS_API_KEY=local-stub \
HARNESS_MODEL=local-stub \
harness serve --root . --web web/dist
```

В демо-проекте:

1. Создайте `known.txt` с содержимым `alpha`, `beta`, `gamma` на отдельных строках.
2. Отправьте `[diff] измени known.txt` — stub вызовет `edit`, изменив `beta` на `BETA`.
3. Откройте `#/diff` (последний прогон) или прямой `#/diff/<run_id>`.
4. Отправьте `[subagent] проверь known.txt` — stub вызовет `task` с ролью `reviewer`.
5. Откройте `#/subagents`.

Ожидаемо:

- на Diff виден один файл `known.txt`, статус `изменён`, `write`/`edit`, `+1 −1`,
  unified diff с `-beta`/`+BETA`, `calls: 1`, `verification: matched`, coverage
  `write/edit: complete`, `bash: not_used`, `final_scan: matched`;
- на Subagents — запись `reviewer`, статус `готово`, шаги, отчёт, длительность;
- перезагрузка страницы и рестарт `harness serve` показывают то же самое (артефакты на
  диске, не кэш браузера).

Проверить артефакты напрямую:

```sh
jq . runs/<run_id>/changes.json
jq . runs/<run_id>/subagents/*.json
curl -s 127.0.0.1:PORT/api/v1/runs/<run_id>/changes | jq .state
curl -s 127.0.0.1:PORT/api/v1/runs/<run_id>/subagents | jq .state
```

## 3. Сценарии отказа

- **Denied:** `[subagent-denied] проверь known.txt` — вложенный `bash echo denied`
  получает `deny`, не исполняется, в шаге `ran: false`; `changes` не содержит файлов, а
  `coverage.bash` не выдаёт ложный успех.
- **Нет изменений:** запустите `прочитай AGENTS.md` и откройте `#/diff/<run_id>`.
  Ожидаемо: `state: final`, 0 файлов, но текст честный («только чтение»), а не «изменений
  нет», если bash не вызывался. Для прогона до D4 — `state: unavailable`.
- **Нет субагентов:** тот же прогон на `#/subagents/<run_id>` — `Субагентов нет`, без
  демо-записей.
- **Обрезка:** создайте файл больше 1 МБ и измените его через `edit` — в списке будет
  `omitted: too_large`, без выдуманного диффа; в ответе API виден `truncated`.
- **Несколько правок:** `[diff-write-edit] перезапиши и отредактируй known.txt` —
  `write`, затем `edit`; ожидаем одну карточку `calls: 2` и дифф от исходного файла, а не
  от промежуточного.
- **Отмена:** `[diff-undo] измени и верни known.txt` — файл возвращается к исходному;
  ожидаем `files: 0`, `lines_added/removed: 0` и `notes` про «no net change».
- **Bash после правки:** `[diff-bash-after] измени known.txt, затем командой` — `bash`
  перезаписывает файл после `edit`; ожидаем `verification: post_tool_modified`,
  `attribution: uncertain`, `final_scan: mismatch`, пересобранный дифф по реальному концу.
- **Подменённый `subagents/`:** замените `runs/<run_id>/subagents` симлинком на другой
  каталог; `GET .../subagents` отвечает `500 subagents_unreadable`, чужие записи не
  показываются.

## 4. Автоматические проверки

```sh
cargo test --test serve_api d4_
cargo test --lib changes
cargo test --lib subagents
cd web && npm run test:ui
```

`test:ui` поднимает одноразовый проект, `harness serve` и `harness-stub` сам, через
`web/tests/fixtures/serve-stack.mjs`; порт по умолчанию 4173. Тесты D4 создают реальные
прогоны через API и проверяют экран после перезагрузки.

Скриншоты (не входят в `test:ui`; в репозиторий снимки не входят, пишутся локально):

```sh
cd web && npm run screenshots:d4
```

After-набор пишется в `docs/webui-d4/screenshots/after/`. Before-набор — это экраны D2
(заглушка «Not available in D2»); его можно получить на ревизии до D4. Снимайте обе темы и все
три viewport; не редактируйте PNG вручную.

## 5. Windows (PowerShell)

```powershell
cargo build --bins
$stub = Start-Process -FilePath .\target\debug\harness-stub.exe `
  -ArgumentList "--port","4199" -PassThru
$env:HARNESS_BASE_URL = "http://127.0.0.1:4199"
$env:HARNESS_API_KEY = "local-stub"
$env:HARNESS_MODEL = "local-stub"
.\target\debug\harness.exe serve --root . --web web\dist
# ...
Stop-Process -Id $stub.Id
```

В Windows пути разделяются `\`, junction и symlink проверяются тем же `resolve`; артефакты
и тесты те же. Каталоги `subagents/` и `deliverables/` дополнительно отвергают reparse
point (junction): подмена каталога даёт явную ошибку, а не чтение чужого пути. Создание
симлинка в тестах может требовать прав администратора; junction-тест пропускается, если
`mklink /J` недоступен. Для `npm run test:ui` нужен установленный Chromium Playwright.

## 6. Частые проблемы

- **Пустой экран после deep link:** проверьте, что `run_id` существует и belongs этому
  проекту; `404` показывается как ошибка, а не как пустой дифф.
- **`state: unavailable`:** прогон создан до D4 или `changes.json` удалён. Это не ноль
  изменений; перезапустите прогон.
- **Текст в Chromium не виден в контейнере:** у окружения нет fontconfig; задайте
  `FONTCONFIG_FILE` на конфиг с доступными шрифтами. Это проблема стенда, не приложения.
- **SSE не обновляет экран:** экран всё равно перечитывает артефакт по кнопке
  «Обновить»; SSE — только ускоритель. Рестарт сервера не теряет данные.
- **Порт занят:** задайте `PORT` для фикстуры и `--port` для сервера; не переиспользуйте
  чужой живой сервер.
