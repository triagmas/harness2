# Third-party notices

Проект распространяется по лицензии MIT (см. [`LICENSE`](LICENSE)). Сторонний код не
vendor'ится в репозитории: зависимости загружаются через Cargo и npm в соответствии с
lock-файлами. Ниже перечислены прямые зависимости и их заявленные лицензии; полный набор
транзитивных зависимостей и версий зафиксирован в `Cargo.lock` и `web/package-lock.json`.
Тексты лицензий каждой зависимости доступны в её исходном пакете и upstream-репозитории.

## Rust (`Cargo.toml`)

| Крейт | Версия | Лицензия | Upstream |
|---|---|---|---|
| `argon2` | 0.5.3 | MIT OR Apache-2.0 | https://github.com/RustCrypto/password-hashes/tree/master/argon2 |
| `async-stream` | 0.3.6 | MIT | https://github.com/tokio-rs/async-stream |
| `axum` | 0.8.9 | MIT | https://github.com/tokio-rs/axum |
| `crossterm` | 0.29.0 | MIT | https://github.com/crossterm-rs/crossterm |
| `futures-util` | 0.3.34 | MIT OR Apache-2.0 | https://github.com/rust-lang/futures-rs |
| `getrandom` | 0.2.17 | MIT OR Apache-2.0 | https://github.com/rust-random/getrandom |
| `ratatui` | 0.30.2 | MIT | https://github.com/ratatui/ratatui |
| `serde` | 1.0.229 | MIT OR Apache-2.0 | https://github.com/serde-rs/serde |
| `serde_json` | 1.0.154 | MIT OR Apache-2.0 | https://github.com/serde-rs/json |
| `serde_norway` | 0.9.42 | MIT OR Apache-2.0 | https://github.com/cafkafk/serde-yaml |
| `sha2` | 0.10.9 | MIT OR Apache-2.0 | https://github.com/RustCrypto/hashes |
| `termios` | 0.3.3 | MIT | https://github.com/dcuddeback/termios-rs |
| `tokio` | 1.54.1 | MIT | https://github.com/tokio-rs/tokio |
| `tower-http` | 0.7.1 | MIT | https://github.com/tower-rs/tower-http |
| `ureq` | 3.5.0 | MIT OR Apache-2.0 | https://github.com/algesten/ureq |

## WebUI (`web/package.json`)

| Пакет | Версия | Лицензия |
|---|---|---|
| `@base-ui/react` | 1.9.0 | MIT |
| `@fontsource-variable/geist` | 5.3.0 | OFL-1.1 |
| `@fontsource-variable/inter` | 5.3.0 | OFL-1.1 |
| `@fontsource-variable/jetbrains-mono` | 5.3.0 | OFL-1.1 |
| `@tailwindcss/vite` | 4.3.4 | MIT |
| `class-variance-authority` | 0.7.1 | Apache-2.0 |
| `cn` | 0.5.2 | MIT |
| `lucide-react` | 1.70.0 | ISC |
| `react` | 19.3.1 | MIT |
| `react-dom` | 19.3.1 | MIT |
| `shadcn` | 4.23.0 | MIT |
| `sonner` | 2.0.8 | MIT |
| `tailwindcss` | 4.3.4 | MIT |
| `tw-animate-css` | 1.4.0 | MIT |
| `@eslint/js` | 10.0.1 | MIT |
| `@playwright/test` | 1.65.0 | Apache-2.0 |
| `@types/node` | 24.19.2 | MIT |
| `@types/react` | 19.3.0 | MIT |
| `@types/react-dom` | 19.3.0 | MIT |
| `@vitejs/plugin-react` | 6.2.1 | MIT |
| `eslint` | 10.14.0 | MIT |
| `eslint-plugin-react-hooks` | 7.1.1 | MIT |
| `eslint-plugin-react-refresh` | 0.5.7 | MIT |
| `globals` | 17.14.0 | MIT |
| `prettier` | 3.9.10 | MIT |
| `prettier-plugin-tailwindcss` | 0.8.1 | MIT |
| `typescript` | 6.0.3 | Apache-2.0 |
| `typescript-eslint` | 8.72.1 | MIT |
| `vite` | 8.3.6 | MIT |

## Идеи и сравнение

[Google Research Harness²](https://github.com/google-research/harness2) и работа
[arXiv:2610.14224](https://arxiv.org/abs/2610.14224) используются как источник идей и внешняя
рамка сравнения. Код не копируется и не является форком; цифры и результаты Google не
воспроизводились.

## Полезные исходные материалы

- [Rust](https://www.rust-lang.org/) и [Cargo](https://doc.rust-lang.org/cargo/)
- [Node.js](https://nodejs.org/), [npm](https://www.npmjs.com/), [Vite](https://vite.dev/)
- [React](https://react.dev/), [Tailwind CSS](https://tailwindcss.com/),
  [Base UI](https://base-ui.com/), [shadcn/ui](https://ui.shadcn.com/)
- [Playwright](https://playwright.dev/)
