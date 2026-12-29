# Harness² WebUI

Локальный WebUI для `harness serve`: React + TypeScript + Vite, Tailwind CSS, shadcn/ui на
Base UI, тёмная и светлая тема Graphite Blue. Сервер отдаёт статическую сборку и API v1/SSE
только на loopback; WebUI — представление, а не второй агентный движок.

## Стек

| Компонент | Версия |
|---|---|
| Node.js | 22.23.4 |
| npm | 10.9.9 |
| React / React DOM | 19.3.1 |
| TypeScript | 6.0.3 |
| Vite | 8.3.6 |
| Tailwind CSS | 4.3.4 |
| shadcn CLI / стиль | 4.23.0 / `base-nova` |
| Base UI | 1.9.0 |
| lucide-react | 1.70.0 |
| sonner | 2.0.8 |
| Playwright | 1.65.0 |
| Шрифты | Geist Variable, Inter Variable, JetBrains Mono Variable (5.3.0) |

Точные версии зафиксированы в `package-lock.json`; установка воспроизводится через `npm ci`.

## Запуск

```sh
cd web
npm ci
npm run dev        # http://localhost:5173
```

Сборка и запуск с Rust-сервером:

```sh
cd web
npm run build
cd ..
./run.sh serve     # http://127.0.0.1:8787; сервер отдаёт web/dist
```

Маршруты: `/#/chat`, `/#/diff`, `/#/subagents`, `/#/undo`, `/#/laboratory` (вкладки
`overview`, `experiments`, `candidates`, `quarantine`, `pilot`, `review`); `/#/promotion` и
`/#/pilot` — совместимые алиасы Laboratory (см. `src/lib/router.ts`). Роутер хешовый, без
серверной маршрутизации. Браузер работает только с loopback API; облачных вызовов и ключей в
нём нет.

## Проверки

```sh
cd web
npm run typecheck
npm run lint
npm run build
npm run check:contrast
npx playwright install chromium   # один раз
npm run test:ui
```

`check:contrast` проверяет токены темы из `src/index.css` по WCAG 2.1. `npm run test:ui`
запускает Playwright на собранном WebUI и самостоятельно выбирает свободный loopback-порт;
занятый порт можно задать через `PORT`, но он не переиспользуется молча. `npm run screenshots`,
`npm run screenshots:d3`, `npm run screenshots:d4` — отдельные генераторы снимков для
документации; снимки в репозиторий не входят и пишутся локально в `docs/webui-d*/screenshots`,
они не являются обязательной проверкой.

## Экраны

- **Чат** — список сессий, лента сообщений, карточки инструментов и подтверждений, субагенты,
  композер; отправка идёт в Rust-ядро через API.
- **Diff Review** — дерево изменённых файлов, унифицированный diff, панель проверок; изменения
  применяются только через разрешённые операции ядра, а не браузером напрямую.
- **Субагенты** — запуски, статусы, таймлайн, отчёт и стоимость.
- **Review/Evidence/Laboratory** — чтение proposal bundle, отчётов EVAL Gate и карантина без
  права записи в доверенное дерево.

Демо-моки и данные для изолированных UI-тестов лежат в `src/mocks/`.

## Структура

```text
src/components/    экраны и общие компоненты
src/lib/           API-клиент, роутер, форматирование и модель чата
src/mocks/         только для dev/UI-smoke
tests/             Playwright-сценарии
public/            статические файлы
```

См. также `docs/webui-d2/` … `docs/webui-d6/`: контракт API, runbook'и и модели угроз.
