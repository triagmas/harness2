# Harness² — harness_2

Тонкий локальный агентный харнесс на Rust: один бинарник, CLI и TUI, локальный WebUI и
**харнесс как дерево редактируемых файлов**. Поведение агента задают markdown- и YAML-файлы в
`.harness/`: системный промпт, guardrails, память, описания инструментов, скиллы, роли
субагентов и права. Их можно править без пересборки программы.

Это независимая реализация. Исследование
[Google Research Harness²](https://github.com/google-research/harness2) используется как источник
идей и внешняя рамка сравнения; код не является форком и не содержит кода Google. Проект не
связан с Google и не является официальным релизом Google.

## Что можно делать

- Вести диалог и выполнять задачи в терминале: `chat`, один ход `run`, `route`, `undo`.
- Запустить локальный WebUI: `serve` (только loopback) с чатом, diff review, субагентами,
  откатом, Review и read-only Laboratory.
- Проверить дерево и окружение без модели, сети и записи: `doctor`.
- Сравнить сохранённые baseline и candidate по версионируемой suite: `eval-gate`.
- Прогнать offline-механику рекурсии и пилота: `experiment`, `improve`, `proposal show`, `pilot`.
- Управлять продвижением изменений в доверенное дерево: Manual по умолчанию и opt-in Full Auto
  с паролем владельца; пароль читается только со stdin и сверяется с Argon2id-хэшем в
  `~/.harness/owner.argon2` (Unix: файл `0600`).

## Требования

- Rust `1.99.1` (edition 2024) и Cargo.
- `git` и POSIX `sh`.
- Для WebUI — Node.js 22 и npm; версии зафиксированы в `web/package-lock.json`.
- Любой OpenAI-совместимый endpoint и ключ к нему. Ключ задаётся переменной окружения, а не
  хранится в репозитории.

Проверенные окружения: Linux (WSL Ubuntu) и Windows 11 `x86_64-pc-windows-msvc`.
macOS не проверялся. Интерактивный TUI на Windows не проверялся.

## Быстрый старт: Linux, WSL, macOS

```sh
cp .harness.env.example .harness.env   # один раз: endpoint, модель, ключ
./run.sh doctor                        # проверка дерева и окружения, без сети
./run.sh chat                          # полноэкранный режим
```

Для сборки WebUI:

```sh
cd web && npm ci && npm run build && cd ..
./run.sh serve                         # http://127.0.0.1:8787
```

`run.sh` — bash-скрипт. Он загружает `.harness.env`, при необходимости собирает
`target/release/harness` и подставляет `--root` на корень репозитория. Сам бинарник
`harness` файл `.harness.env` не читает: при прямом запуске бинарника загрузите переменные в
окружение процесса (например, `set -a; . ./.harness.env; set +a` в POSIX shell) или задайте их
вручную.

## Быстрый старт: Windows

1. Установите Rust (MSVC toolchain), Node.js 22 (для WebUI) и Git for Windows. Python 3 нужен,
   если планы пилота проверяют команды через `python3`.
2. Если Git for Windows установлен в нестандартное место, укажите корень существующей установки
   в `HARNESS_GIT_ROOT` (каталог, содержащий `bin\sh.exe` или `usr\bin\sh.exe` и `cmd\git.exe`):

   ```powershell
   $env:HARNESS_GIT_ROOT = 'C:\Tools\Git'
   ```

3. Заполните `.harness.env` (он не попадает в git) и загрузите переменные в **окружение
   текущего процесса**: бинарник `harness.exe` файл `.harness.env` сам не читает. Пример ниже
   ничего не печатает и не меняет глобальный `PATH` или системные настройки:

   ```powershell
   Copy-Item .harness.env.example .harness.env   # заполните .harness.env в редакторе
   $envFile = Join-Path (Get-Location) '.harness.env'
   if (Test-Path $envFile) {
     Get-Content $envFile | ForEach-Object {
       if ($_ -match '^\s*([A-Za-z_][A-Za-z0-9_]*)\s*=\s*(.*?)\s*$') {
         $name = $Matches[1]
         $value = $Matches[2].Trim().Trim('"').Trim("'")
         [Environment]::SetEnvironmentVariable($name, $value, 'Process')
       }
     }
   }
   ```

4. Соберите и запустите бинарник напрямую (или используйте WSL/Git Bash для `run.sh`):

   ```powershell
   cargo build --release
   .\target\release\harness.exe doctor --root .
   .\target\release\harness.exe chat --root .
   ```

   Не коммитьте `.harness.env` и не выводите его содержимое в терминал или CI.

Команды инструментов — строки POSIX shell; на Windows они исполняются через `sh.exe` из
Git for Windows. Абсолютные пути в инструментах отклоняются, рабочие пути — относительно корня
проекта. Для WebUI на Windows выполните `cd web; npm ci; npm run build; cd ..`, загрузите окружение
тем же способом и запустите `.\target\release\harness.exe serve --root . --web web\dist`.

## Конфигурация

Скопируйте `.harness.env.example` в `.harness.env` (файл не попадает в git) и заполните.
Помните: `run.sh` загружает этот файл сам, а прямой запуск `harness`/`harness.exe` читает только
переменные окружения процесса — загрузите их перед запуском (см. разделы выше).

| Переменная | Назначение |
|---|---|
| `HARNESS_BASE_URL` | адрес OpenAI-совместимого API без `/chat/completions` |
| `HARNESS_MODEL` | имя модели |
| `HARNESS_API_KEY` | ключ; имя переменной задаётся в `.harness/harness.yaml` |
| `HARNESS_SESSION_HEADER` | необязательный заголовок маршрутизации; пустая строка отключает |
| `HARNESS_HTTP_TIMEOUT` | предел одного запроса в секундах |
| `HARNESS_MAX_TOKENS` | предел длины ответа |
| `HARNESS_MAX_MODEL_REQUESTS`, `HARNESS_LIVE_PILOT_ALLOW`, `HARNESS_MODEL_LOG` | opt-in ограничения для live-пилота |

Провайдер, адрес и модель по умолчанию в публичном пакете не заданы: используются только
значения из вашего окружения или вашего `.harness.env`. Примеры планов в `examples/` используют
только заведомо нерабочие адреса вида `https://api.example.com/v1`.

## Проверка

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test
```

WebUI:

```sh
cd web
npm ci
npm run typecheck
npm run lint
npm run build
npm run check:contrast
npm run test:ui      # Playwright; требуется установленный Chromium
```

Платные API-вызовы для этих проверок не нужны: провайдер в тестах — локальная заглушка.
Публичный CI (`.github/workflows/checks.yml`) намеренно не содержит секретов и self-hosted
runner'ов и запускает только Linux-проверки на стандартном runner'е с правами `contents: read`.
Перед публикацией он не запускался. Windows-гейт выполняется локально. Полный Rust- и
Playwright-прогон требует сборки/браузера и в минимальную проверку этого пакета не входит; см.
`RELEASE_NOTES.md`.

## Статус и ограничения

- **Версия:** `0.1.0`, source-only. Готовых бинарников и архивов в релизе нет.
- **Offline-доказательство, не качество модели.** Механика рекурсии и пилота проверена на
  детерминированных заглушках и локальных фикстурах. Влияние реальной модели на улучшение
  харнесса **не измерено**: ранее выполненные живые прогоны не дали доказанного улучшения, а
  показатели переноса — `NO_TRANSFER_EVIDENCE`/`NOT_MEASURED`. Цифры Google Research Harness² не
  воспроизводились.
- **Реализовано:** sequential multi-k `k=1..4`; parallel multi-k не реализован.
- **Границы безопасности:** `.harness/permissions.yaml` — это граница правил, а не sandbox ОС.
  `bash` исполняет то, что разрешил пользователь; сессия не изолирована в каталоге проекта.
  Owner-пароль и Full Auto работают в одном процессе и под одним uid; это не изоляция
  OS-principal. Автоматическое удаление файлов не включено.
- **Платформы:** Linux и Windows проверялись локально; macOS не запускался. Полный набор
  Rust- и WebUI-тестов не перезапускался на публичном экспорте из-за ограничения свободного места
  на сборочном хосте; минимальные проверки экспорта и границы доказательств описаны в
  `RELEASE_NOTES.md` и `docs/m9d-pilot.md`.

## Документация

- [`goal-and-requirements.md`](goal-and-requirements.md) — зачем проект и его границы.
- [`architecture.md`](architecture.md) — как устроены ядро, память, рекурсия, права и WebUI.
- [`docs/m9d-pilot.md`](docs/m9d-pilot.md) — offline-пилот, его доказательства и границы.
- [`docs/m9-recursion-governance.md`](docs/m9-recursion-governance.md) — кандидаты, карантин и
  ручное продвижение.
- [`docs/m9-quarantine.md`](docs/m9-quarantine.md) — provisional-память и opt-in чтение.
- [`docs/m9f-inprocess-promotion-r01.md`](docs/m9f-inprocess-promotion-r01.md) — Manual/Full Auto
  и парольная граница владельца.
- [`docs/m4-r01-live-pilot-plan.md`](docs/m4-r01-live-pilot-plan.md) — безопасный план live-пилота.
- [`docs/webui-d2/`](docs/webui-d2/README.md) … [`docs/webui-d6/`](docs/webui-d6/README.md) —
  API, runbook'и и модели угроз WebUI.
- [`web/README.md`](web/README.md) — сборка и проверка WebUI.
- [`RELEASE_NOTES.md`](RELEASE_NOTES.md) — заметки к версии `0.1.0`.
- [`LICENSE`](LICENSE) — MIT.
- [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) — прямые зависимости и их лицензии.

## Лицензия и происхождение

Код распространяется по лицензии MIT (см. [`LICENSE`](LICENSE)); `Cargo.toml` объявляет MIT,
файл лицензии и copyright `triagmas` подготовлены для этого пакета и подлежат окончательному
подтверждению владельцем перед публикацией. Сторонние зависимости не vendor'ятся:
Rust-зависимости перечислены в [`Cargo.lock`](Cargo.lock), JavaScript-зависимости — в
[`web/package-lock.json`](web/package-lock.json) и [`web/package.json`](web/package.json). Список
прямых зависимостей и ссылок на их лицензии — в [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
