# WEBUI-D2: запуск и проверка

Всё локально. Внешних вызовов модели нет: провайдер — детерминированный
OpenAI-совместимый stub на loopback. Ключ провайдера не нужен; переменная с любым
значением остаётся только в окружении процесса `harness serve`.

## Что нужно

- Rust toolchain (edition 2024) и Node.js 22+
- собранные бинарники: `harness`, `harness-stub`
- собранный WebUI: `web/dist/index.html`

## Один раз собрать

Linux/macOS/WSL:

```bash
cd /path/to/harness2
cargo build --bins
cd web && npm ci && npm run build && cd ..
```

Windows PowerShell (без зашитых дисков; путь от домашнего каталога):

```powershell
cd "$env:USERPROFILE\src\harness2"
cargo build --bins
cd web
npm ci
npm run build
cd ..
```

## Сценарий: stub + serve + WebUI

Терминал 1 — локальная модель:

```bash
./target/debug/harness-stub --port 9099
# stub: http://127.0.0.1:9099/v1
```

Терминал 2 — сервер, который отдаёт и API, и собранный WebUI:

```bash
HARNESS_BASE_URL=http://127.0.0.1:9099/v1 \
HARNESS_API_KEY=stub-key \
HARNESS_MODEL=stub-model \
./target/debug/harness serve --root "$PWD" --port 8787 --web "$PWD/web/dist"
# harness serve: http://127.0.0.1:8787 (api v1, root ...)
```

Windows PowerShell:

```powershell
$env:HARNESS_BASE_URL = "http://127.0.0.1:9099/v1"
$env:HARNESS_API_KEY = "stub-key"
$env:HARNESS_MODEL = "stub-model"
.\target\debug\harness.exe serve --root $PWD --port 8787 --web "$PWD\web\dist"
```

Открыть `http://127.0.0.1:8787/`, отправить запрос в композере. Stub на текст без
маркеров отвечает чтением `AGENTS.md`; `[denied] ...` просит запрещённый `bash`, поэтому
шаг виден как «запрещено» и не выполняется; `[slow] ...` даёт время нажать «Стоп».

Порт по умолчанию — 8787; `--port 0` выбирает свободный. `--host` принимает только
loopback (`127.0.0.1`, `localhost`, `::1`), иначе exit 2. `--max-runs` ограничивает
параллельные запуски (по умолчанию 2), `--max-steps` — шаги агента (по умолчанию 8).

Остановка: Ctrl-C / SIGTERM. Сервер завершает приём, отменяет активные запуски (`cancelled`) и выходит.

## Dev-режим WebUI

```bash
cd web
npm run dev
```

Vite слушает `http://127.0.0.1:5173`. Неявного прокси нет: относительный `/api/v1`
на этом origin отсутствует, поэтому UI честно уходит в демо-режим с баннером. Для
реальной связки используйте собранный `web/dist` через `harness serve` (выше) либо
явно настройте proxy в своём локальном Vite-конфиге, например:

```ts
server: {
  proxy: { "/api": { target: "http://127.0.0.1:8787", changeOrigin: false } },
}
```

Прокси меняет origin API; сервер принимает только loopback `Host`, поэтому
`changeOrigin: true` с внешним хостом не пройдёт — это осознанно.

## Проверки

Rust:

```bash
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
cargo test --test serve_api
```

`tests/serve_api.rs` поднимает настоящие `harness serve` и `harness-stub`, одноразовый
корень проекта и проверяет: health, список/детали, живой SSE, реконнект по
`Last-Event-ID`, повтор POST с тем же `Idempotency-Key`, запрещённый инструмент,
отмену, CSRF/Origin/Host, отсутствие утечки ключа и выход `run_id` за пределы `runs/`.

Web:

```bash
cd web
npm run typecheck
npm run lint
npm run build
npm run test:ui        # Playwright на настоящем стеке
npm run screenshots    # отдельно; пишет снимки локально в docs/webui-d2/screenshots
```

`test:ui` запускает `web/tests/fixtures/serve-stack.mjs`: настоящий `harness serve` на
4173 с `web/dist` и stub, во временном корне с `deny: bash:*`. Поэтому UI-тесты
проверяют реальные статусы, шаги и SSE, а не моки. Перед ними нужны
`cargo build --bins` и `npm run build`.

`npm run screenshots` — отдельная команда, которая пишет PNG локально; снимки не хранятся в
репозитории, а обычный `test:ui` их не трогает.

## CI

`.github/workflows/checks.yml` в публичном репозитории запускает только Linux Rust
(`fmt`, `clippy`, `test`) на стандартном runner'е с правами `contents: read`. Windows-гейт и
Web-проверки (typecheck, lint, build, Playwright) выполняются локально. Секреты и ключи модели
не используются; stub запускается на loopback.

## Ограничения и безопасность

- Только loopback; входящий `Host`/`Origin` проверяются, CORS не включён.
- Мутации требуют `X-Harness-CSRF: 1`; POST без него — 403.
- Ключ провайдера не попадает в JSON, SSE, логи и браузерное хранилище.
- Инструменты выполняются с реальными `.harness/permissions.yaml`; `ask` в D2 не
  подтверждается и считается отказом (в текущем WebUI подтверждение реализовано, см.
  [`docs/webui-d3/`](../webui-d3/README.md)). Записи вне проекта запрещены (`confine`).
- Diff Review, Subagents, токены и стоимость в D2 не подключены: экраны показывают
  `Not available in D2`, значения не выдумываются (реальные Diff/Subagents добавлены в D4).
