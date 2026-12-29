# Harness² — harness_2

Тонкий локальный агентный харнесс на Rust: один бинарник, CLI и TUI, локальный WebUI и
**харнесс как дерево редактируемых файлов**. Поведение агента задают markdown- и YAML-файлы в
`.harness/`: системный промпт, guardrails, память, описания инструментов, скиллы, роли
субагентов и права. Их можно править без пересборки программы.

Это независимая реализация. Исследование
[Google Research Harness²](https://github.com/google-research/harness2) используется как источник
идей и внешняя рамка сравнения; код не является форком и не содержит кода Google. Проект не
связан с Google и не является официальным релизом Google. Бенчмарки, судейство и результаты
Google не воспроизводились.

## Что можно делать

- Вести диалог и выполнять задачи в терминале: `chat`, один ход `run`, `route`, `undo`, `doctor`.
- Запустить локальный WebUI: `serve` (только loopback) с чатом, подтверждениями инструментов,
  diff review, субагентами, откатом, Review/Laboratory и пилотом.
- Проверить дерево и окружение без модели, сети и записи: `doctor`.
- Сравнить сохранённые baseline и candidate по версионируемой suite: `eval-gate`.
- Прогнать offline-механику рекурсии и пилота: `experiment`, `improve`, `proposal show`, `pilot`,
  `quarantine`.
- Управлять продвижением изменений в доверенное дерево: Manual по умолчанию и opt-in Full Auto
  с паролем владельца; пароль читается только со stdin и сверяется с Argon2id-хэшем в
  `~/.harness/owner.argon2` (Unix: файл `0600`).
- Проверить каталог версионируемых уроков: `library verify`.

## Требования

- Rust `1.99.1` (edition 2024) и Cargo; в публичном CI используется стабильный toolchain.
- `git` и POSIX `sh`.
- Для WebUI — Node.js 22 и npm; версии зафиксированы в `web/package-lock.json`.
- Любой OpenAI-совместимый endpoint и ключ к нему. Ключ задаётся переменной окружения, а не
  хранится в репозитории.
- Python 3 — только если ваши планы пилота проверяют команды через `python3`.

Проверенные окружения: Linux (WSL Ubuntu) и Windows 11 `x86_64-pc-windows-msvc`.
macOS не проверялся. Интерактивный TUI на Windows не проверялся.

## Быстрый старт: Linux, WSL, macOS

```sh
cp .harness.env.example .harness.env   # один раз: endpoint, модель, ключ
chmod 600 .harness.env                 # ключ не должен быть доступен другим пользователям
./run.sh doctor                        # проверка дерева и окружения, без сети
./run.sh chat                          # полноэкранный режим
```

Для сборки WebUI:

```sh
cd web && npm ci && npm run build && cd ..
./run.sh serve                         # http://127.0.0.1:8787
```

`run.sh` — bash-скрипт. Он загружает `.harness.env`, при необходимости собирает
`target/release/harness` и для `chat`/`run`/`route`/`undo`/`improve`/`doctor`/`--print`
подставляет `--root` на корень репозитория. Сам бинарник `harness` файл `.harness.env` не
читает: при прямом запуске бинарника загрузите переменные в окружение процесса (например,
`set -a; . ./.harness.env; set +a` в POSIX shell) или задайте их вручную.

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

## Как использовать

### CLI: чат, один ход, маршрутизация, откат

```sh
./run.sh doctor
./run.sh chat
./run.sh run --message "Проверь README.md и исправь ссылки" --max-steps 12
./run.sh route --message "Запусти cargo test" --print-context
./run.sh --print                     # собранный always-on документ и его бюджет
./run.sh undo --list
./run.sh undo 1
```

`run` и `chat` показывают запрос на подтверждение инструмента, если правило не разрешает вызов
явно. `--no-ask` подходит для неинтерактивного запуска: он отказывает любому вызову, который не
разрешён правилами, а не спрашивает человека.

### Права и подтверждения shell/инструментов

Права лежат в `.harness/permissions.yaml`. Формат — `<инструмент>:<шаблон>`, шаблон — глоб со
`*`; порядок решений: **`deny` старше `allow`, всё непокрытое — вопрос человеку**. Пример:

```yaml
deny:
  - "bash:rm -rf *"
  - "write:.env*"
allow:
  - "read:*"
  - "bash:cargo *"
  - "bash:git status*"
```

- Для `bash` решается каждая часть командной строки (`&&`, `||`, `;`, `|`), и запрещённая часть
  запрещает всю строку. Авторазрешение не выдаётся командам с подстановками, перенаправлениями,
  подоболочками и обёртками вроде `sh`, `bash`, `eval`, `xargs`, `env`, `find`, `python`, `node`.
- В TUI непокрытый вызов — это вопрос с точной командой; ответ `a` запоминает вид вызова до конца
  сессии. В WebUI человек разрешает один конкретный вызов («Разрешить один раз» / «Отклонить») до
  дедлайна; постоянных грантов и «разрешить всё» в WebUI нет.
- **Это граница правил, а не песочница ОС.** `bash` исполняет то, что разрешил пользователь, с
  правами пользователя; сессия не изолирована в каталоге проекта. Изоляция — задача ОС.
- Автоматическое удаление файлов не включено.

### Manual и Full Auto

`Manual` — режим по умолчанию. Каждое продвижение (`proposal accept`, `promote apply`,
`improve --apply`) требует пароль владельца на запись: он читается только со stdin (на TTY без
эха) и сверяется с Argon2id-хэшем в `~/.harness/owner.argon2` (файл `0600`, каталог `0700`).
Без owner store запись отказывает `OWNER_AUTH_NOT_CONFIGURED`, с неверным паролем —
`OWNER_AUTH_FAILED`; дерево не меняется. `--approve-code` из argv запрещён
(`OWNER_AUTH_ARGV_FORBIDDEN`) — пароль в командной строке небезопасен.

```sh
./run.sh mode init                    # один раз: сохранить Argon2id-хэш пароля
./run.sh mode set full-auto           # пароль владельца со stdin
./run.sh mode status --json
./run.sh mode set manual              # пароль не требуется
```

`Full Auto` — opt-in: режим сохраняется в `owner-policy.json` в owner home и переживает рестарт;
выключение в `Manual` пароля не требует. `HARNESS_OWNER_HOME` меняет только расположение owner
store, а не authority. Веб-пути входа/одобрения (`web-login`, `approve`) закрыты: одноразовая
cookie или ссылка выдаётся тем же процессом и uid и не является отдельной личностью владельца.
**Граница доверия честная:** пароль, хэш и проверяющий процесс живут под тем же uid, что и
исполнитель, поэтому это защита от случайной автоматической записи, а не от вредоносного кода с
тем же uid; отдельного OS-principal/демона нет.

### WebUI

```sh
cd web && npm ci && npm run build && cd ..
./run.sh serve --root . --web web/dist --port 8787
```

Сервер слушает только loopback и отдаёт API v1/SSE и статическую сборку с одного origin.
Маршруты: `#/chat`, `#/diff`, `#/subagents`, `#/undo`, `#/laboratory` (вкладки `overview`,
`experiments`, `candidates`, `quarantine`, `pilot`, `review`); `#/promotion` и `#/pilot` —
совместимые алиасы Laboratory. Браузер не содержит второго агентного цикла, не вызывает модель и
не получает ключ провайдера. Явный демо-режим — `?demo=1` или кнопка «Показать демо-макет»;
если API недоступен, экран уходит в демо и говорит об этом. Подробности — в
[`web/README.md`](web/README.md) и [`docs/webui-d2/`](docs/webui-d2/README.md) …
[`docs/webui-d6/`](docs/webui-d6/README.md).

### Offline-пилот

Offline-планы не используют сеть, провайдера и деньги: модель заменяет детерминированная
заглушка, поэтому проверяется оркестрация, бюджеты и fail-closed, а не качество модели.

```sh
cargo build --bins
./run.sh pilot prepare --plan examples/m9d-pilot/plan.offline.json --mode offline
./run.sh pilot run --plan examples/m9d-pilot/plan.offline.json --mode offline
./run.sh pilot report --run <id> --json
```

В `examples/m9d-pilot/` 17 планов: 11 stub-планов проходят `prepare --mode offline`, 6
real-only планов штатно требуют real-режим и отдельное разрешение владельца. Real-режим
дополнительно требует `plan.owner` (provider, model, endpoint, pricing), файл approval вне
рабочего дерева и `HARNESS_PILOT_APPROVAL`, а также `HARNESS_LIVE_PILOT_ALLOW=1`,
`HARNESS_MAX_MODEL_REQUESTS` и `HARNESS_MODEL_LOG`. Без них запуск останавливается с
`REAL_PILOT=WAITING_OWNER_AUTH` до первого запроса. Подробности и границы — в
[`docs/m9d-pilot.md`](docs/m9d-pilot.md) и
[`docs/m4-r01-live-pilot-plan.md`](docs/m4-r01-live-pilot-plan.md).

### EVAL Gate и рекурсивное улучшение

```sh
./run.sh eval-gate --suite tests/fixtures/eval-gate/suite.json \
  --baseline tests/fixtures/eval-gate/baseline.json \
  --candidate tests/fixtures/eval-gate/candidate-degraded.json --out runs/gate
./run.sh improve --task-file TASK.md --eval-suite suite.json
./run.sh proposal show --run <id>
```

`improve` без `--apply` ничего не меняет в рабочем дереве; `proposal show` читает сохранённый
bundle офлайн и пересчитывает вердикт gate; `proposal accept` пишет ровно проверенное дерево
после пароля владельца. `experiment` выполняет offline Propose → Probe → Compose и публикует
неизменяемый манифест; `experiment verify` перепроверяет его хеши.

## Конфигурация

Скопируйте `.harness.env.example` в `.harness.env` (файл не попадает в git) и заполните.
Помните: `run.sh` загружает этот файл сам, а прямой запуск `harness`/`harness.exe` читает только
переменные окружения процесса — загрузите их перед запуском (см. разделы выше).

| Переменная | Назначение |
|---|---|
| `HARNESS_BASE_URL` | адрес OpenAI-совместимого API без `/chat/completions` |
| `HARNESS_MODEL` | имя модели |
| `HARNESS_API_KEY` | ключ; имя переменной задаётся в `.harness/harness.yaml` (`provider.api_key_env`) |
| `HARNESS_SESSION_HEADER` | необязательное имя заголовка маршрутизации; пустая строка отключает |
| `HARNESS_HTTP_TIMEOUT` | предел одного запроса в секундах (код-дефолт 60; в `.harness/harness.yaml` — 180) |
| `HARNESS_MAX_TOKENS` | предел длины ответа |
| `HARNESS_GIT_ROOT` | Windows: корень существующей установки Git for Windows (с `bin\sh.exe`/`usr\bin\sh.exe`) |
| `HARNESS_OWNER_HOME` | каталог owner store; по умолчанию `~/.harness` |
| `HARNESS_PILOT_APPROVAL` | путь к файлу approval вне рабочего дерева для real-пилота |
| `HARNESS_MAX_MODEL_REQUESTS`, `HARNESS_LIVE_PILOT_ALLOW`, `HARNESS_MODEL_LOG` | opt-in ограничения и redacted-журнал live-пилота |

Провайдер, адрес и модель по умолчанию в репозитории не заданы: используются только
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
Публичный CI (`.github/workflows/checks.yml`) не содержит секретов и self-hosted runner'ов и
запускает только Linux-проверки Rust (`fmt`, `clippy`, `test`) на стандартном `ubuntu-latest` с
правами `contents: read`. На момент выпуска `v0.1.0` workflow ещё не запускался; Windows-гейт и
WebUI-проверки выполняются локально. Полный Rust- и Playwright-прогон требует сборки/браузера и
на точном публичном дереве не выполнялся; выполненные минимальные проверки и границы
доказательств описаны в [`RELEASE_NOTES.md`](RELEASE_NOTES.md).

## Статус и ограничения

- **Версия:** `0.1.0`, source-only; тег и релиз —
  [`v0.1.0`](https://github.com/triagmas/harness2/releases/tag/v0.1.0). Готовых бинарников и
  архивов в релизе нет.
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
- **Платформы:** Linux и Windows проверялись локально; macOS не запускался. Интерактивный TUI на
  Windows не проверялся. Полный набор Rust- и WebUI-тестов не перезапускался на точном публичном
  дереве из-за ограничения свободного места на сборочном хосте; минимальные проверки и границы
  доказательств описаны в [`RELEASE_NOTES.md`](RELEASE_NOTES.md).
- **Визуальная приёмка WebUI и полный rollback drill** отложены владельцем и не считаются
  выполненными.
- **Планы:** [`ROADMAP.md`](ROADMAP.md) — что реализовано и проверено, что отложено и почему.
  Roadmap не объявлен завершённым.

## Документация

- [`ROADMAP.md`](ROADMAP.md) — крупные этапы: реализовано, проверено, отложено.
- [`goal-and-requirements.md`](goal-and-requirements.md) — зачем проект и его границы.
- [`architecture.md`](architecture.md) — как устроены ядро, память, рекурсия, права и WebUI.
- [`docs/m9d-pilot.md`](docs/m9d-pilot.md) — offline-пилот, его доказательства и границы.
- [`docs/m9-recursion-governance.md`](docs/m9-recursion-governance.md) — кандидаты, карантин и
  ручное продвижение.
- [`docs/m9-quarantine.md`](docs/m9-quarantine.md) — provisional-память и opt-in чтение.
- [`docs/m9f-inprocess-promotion-r01.md`](docs/m9f-inprocess-promotion-r01.md) — Manual/Full Auto
  и парольная граница владельца.
- [`docs/improvement-harness-r01.md`](docs/improvement-harness-r01.md) — версионируемые уроки
  `library/harness/*.json`.
- [`docs/m4-r01-live-pilot-plan.md`](docs/m4-r01-live-pilot-plan.md) — безопасный план live-пилота.
- [`docs/webui-d2/`](docs/webui-d2/README.md) … [`docs/webui-d6/`](docs/webui-d6/README.md) —
  API, runbook'и и модели угроз WebUI.
- [`web/README.md`](web/README.md) — сборка и проверка WebUI.
- [`RELEASE_NOTES.md`](RELEASE_NOTES.md) — заметки к версии `0.1.0`.
- [`AGENTS.md`](AGENTS.md) — правила работы в этом репозитории.
- [`LICENSE`](LICENSE) — MIT.
- [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md) — прямые зависимости и их лицензии.

## Участие

Публичные issues и pull requests в
[`triagmas/harness2`](https://github.com/triagmas/harness2) открыты для сообщества. Пишите на
русском или английском, прикладывайте воспроизведение и результаты проверок; не публикуйте
секреты, ключи, приватные логи и персональные данные. Изменения — отдельной веткой от `main`;
релизные теги и ассеты без решения владельца не меняются.

## Лицензия и происхождение

Код распространяется по лицензии MIT (см. [`LICENSE`](LICENSE)); `Cargo.toml` объявляет MIT,
copyright `triagmas` (`Copyright (c) 2026 triagmas`). Сторонние зависимости не vendor'ятся:
Rust-зависимости перечислены в [`Cargo.lock`](Cargo.lock), JavaScript-зависимости — в
[`web/package-lock.json`](web/package-lock.json) и [`web/package.json`](web/package.json). Список
прямых зависимостей и ссылок на их лицензии — в [`THIRD_PARTY_NOTICES.md`](THIRD_PARTY_NOTICES.md).
