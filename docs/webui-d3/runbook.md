# WEBUI-D3: запуск и проверка

Всё локально: loopback `harness serve` + детерминированный OpenAI-совместимый stub.
Ключ провайдера и интернет не нужны. Person-сценарий: человек видит ожидающий `Ask` и
принимает одно решение.

## Требования

- Rust (edition 2024) и Cargo.
- Node.js 22+ и npm для WebUI.
- Свободные loopback-порты (по умолчанию сервер сам выбирает и печатает URL; в примерах
  ниже 4173).
- Linux/macOS/WSL или Windows PowerShell. Скрипты ниже — POSIX; для Windows дан
  эквивалент.

## Сборка

```sh
cargo build --bins
cd web
npm ci
npm run build
cd ..
```

Бинарники: `target/debug/harness`, `target/debug/harness-stub` (Windows — `.exe`).

## Запуск (Linux/macOS/WSL)

```sh
./target/debug/harness-stub --port 4199 &
export HARNESS_BASE_URL=http://127.0.0.1:4199
export HARNESS_API_KEY=local-stub-key
export HARNESS_MODEL=local-stub-model
./target/debug/harness serve --root . --web web/dist --port 4173
```

Откройте напечатанный `http://127.0.0.1:4173/`. В демо-проекте stub понимает маркеры:

- `[ask] ...` — `bash`-вызов, требующий подтверждения;
- `[denied] ...` — вызов, запрещённый правилом `deny` (вопрос не появляется);
- `[slow] ...` — долгий запуск для проверки отмены.

Пример: `[ask] запиши доказательство` → карточка «Требуется подтверждение» с точной
командой `printf approved >> permission-proof.txt`, дедлайном и кнопками
**«Разрешить один раз»** / **«Отклонить»**. После «Разрешить один раз» команда
выполняется ровно один раз, в проекте появляется `permission-proof.txt`; после
«Отклонить» файла нет.

## Windows PowerShell

```powershell
Start-Process .\target\debug\harness-stub.exe -ArgumentList '--port','4199'
$env:HARNESS_BASE_URL = 'http://127.0.0.1:4199'
$env:HARNESS_API_KEY = 'local-stub-key'
$env:HARNESS_MODEL = 'local-stub-model'
.\target\debug\harness.exe serve --root . --web web\dist --port 4173
```

Остановить stub: `Stop-Process -Name harness-stub` (или закройте его окно).

## Флаги разрешений

- `--permission-timeout <secs>` — дедлайн ожидания, `1..=3600`, по умолчанию `120`.
  Применяется к каждому `Ask`; по истечении — `deny`/`timeout`.
- Отдельного флага «разрешить всё» нет и не будет: постоянных грантов в D3 нет.
- `--max-runs` ограничивает число одновременных запусков; ожидающий `Ask` занимает слот
  до решения/дедлайна. Если все слоты заняты, создание нового run вернёт `429`.

Короткий таймаут удобен для проверки отказа:

```sh
./target/debug/harness serve --root . --web web/dist --permission-timeout 10
```

## Проверки

Из корня репозитория:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

Из `web/`:

```sh
npm run typecheck
npm run lint
npm run build
npm run test:ui
```

`npm run test:ui` сам поднимает настоящий `harness serve` и stub на 4173 (fixture
`tests/fixtures/serve-stack.mjs`) и гоняет Playwright, включая 8 D3-сценариев. Если
порт занят, освободите его или задайте другой `PORT` (и `baseURL` в конфиге) — fixture
публикует фактический корень проекта в `%TEMP%/harness-webui-e2e-root-<port>.txt`.

Отдельные D3-тесты:

```sh
cd web
npx playwright test tests/ui.spec.ts -g "interactive permission"
```

Скриншоты (не входят в `test:ui`; пишутся только по явной команде, в репозиторий не входят):

```sh
cd web
npm run screenshots:d3   # локально в docs/webui-d3/screenshots, 1280/1440/1920, light/dark
```

## Что делать, если…

- **Карточка не появилась.** Проверьте, что сообщение содержит `[ask]`, а stub
  запущен и `HARNESS_BASE_URL` указывает на него; `GET /api/v1/health` должен отдавать
  `permissions.mode = "ask_every_time"`. Правило `bash:...` в `deny` не создаёт вопрос —
  это ожидаемо.
- **Кнопки исчезли, статус «устарел».** Запрос истёк, был отменён или сервер
  перезапускался. Это fail-closed: разрешить задним числом нельзя, запустите новый run.
  Ответ `409 permission_stale` содержит `reason`: `cancelled`, `expired` или `unknown`.
- **Длинная команда: кнопка «Разрешить» недоступна.** `preview_truncated` означает, что
  обрезанный предпросмотр нельзя показывать как весь вызов. Нажмите «Показать полный
  вызов»: в диалоге будут точная команда и сырой JSON; после этого разрешение доступно.
  Отказ доступен всегда. Если полных аргументов нет в журнале, разрешение невозможно.
- **Все слоты заняты (`429`).** Дождитесь дедлайна ожидающих вопросов или ответьте на
  них; `--max-runs` можно увеличить при старте.
- **Перезагрузка страницы.** В пределах дедлайна вопрос восстановится с теми же
  кнопками; после решения кнопок нет. Перезапуск `harness serve` вопрос не восстанавливает.
- **Потеря SSE.** UI показывает баннер «Соединение с журналом потеряно» и продолжает
  сверяться с detail. Вопрос остаётся действительным до дедлайна; это не разрешение и не
  отказ, пока не истечёт срок.
- **Ошибка `403` на resolve.** Проверьте `X-Harness-CSRF: 1`, loopback `Host` и
  совпадение `Origin`, если браузер его присылает.
- **Нет системных шрифтов (минимальный Linux-контейнер).** Playwright-скриншоты могут
  отрисовать пустой текст; установите `fonts-liberation` и настройте fontconfig. На
  само приложение это не влияет.

## Границы

Нет TLS, удалённой аутентификации, мультипроектности и постоянных разрешений. `runs/`
обязан быть настоящим каталогом внутри проекта; один `harness serve` на проект
(OS-lock). Не запускайте сервер на не-loopback адресе — D3 это отвергает.
