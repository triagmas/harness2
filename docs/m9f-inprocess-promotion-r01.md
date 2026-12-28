---
id: m9f-inprocess-promotion-r01
type: architecture-decision
status: accepted-owner-direction
parent: architecture
title: "M9-F R06: аппрув улучшений встроен в харнесс"
---

# M9-F R06: аппрув улучшений встроен в харнесс

**Решение владельца (2026-11-27):** аппрув улучшений —
**часть харнесса**, а не отдельная программа. Никаких установок на хосте: OS principal,
systemd-юнит, отдельный store/socket не нужны и ставиться не будут.

Этот ADR заменяет модель R02/R03 (`harness2-promoter` как отдельный процесс и OS principal).
Контракт продвижения сохранён: замороженный bundle кандидата, атомарное применение, rollback,
audit-журнал. Изменилось только то, **где живёт authority**: пароль проверяется тем же процессом
`harness`, который пишет доверенное дерево.

## 1. Модель

| | Manual (по умолчанию) | Full Auto (opt-in) |
|---|---|---|
| Кто решает | владелец на каждого кандидата | владелец один раз, паролем |
| Где | в процессе `harness` | `harness mode set full-auto` |
| Пароль | stdin на каждую запись, проверяется по argon2-хэшу | stdin один раз, тем же хэшем |
| Запись дерева | паролем владельца; нет store — `OWNER_AUTH_NOT_CONFIGURED` | в процессе `harness`, по policy |

**Manual — режим по умолчанию и не меняется.** Ручной per-candidate promotion (`proposal
accept`, `promote apply`, `improve --apply`) требует пароля владельца на запись: он читается
только со stdin (на TTY без эха) и сверяется с тем же Argon2id-хэшем в `~/.harness`, что и Full
Auto. Без owner store запись отказывает `OWNER_AUTH_NOT_CONFIGURED`, с неверным паролем —
`OWNER_AUTH_FAILED`; в обоих случаях дерево не меняется. Ручной режим не становится Full Auto:
одобряется ровно один review, и `promotion::promote` не меняется.

`promotion::review` пересчитывается из bundle до и после проверки пароля, поэтому согласие
привязано к тому дереву, для которого пароль вводили: сдвиг любого замороженного байта даёт
`TOCTOU`, а `--confirm-high-risk <review_id>` для high-risk кандидата проверяется до чтения
пароля. `--approve-code` удалён из argv-пути: флаг даёт usage-ошибку
`OWNER_AUTH_ARGV_FORBIDDEN` «пароль в argv запрещён, читайте stdin», потому что argv читается
через `ps` и историю shell. WebUI `approve` и `web-login` остаются закрытыми: cookie и ссылку
минтит тот же процесс и uid, поэтому они не являются owner-личностью.

**Full Auto — opt-in на прогон.** Режим хранится в `owner-policy.json` в owner home и
применяется к каждому следующему продвижению; после рестарта процесса он сохраняется, а не
сбрасывается. Выключение (`mode set manual`) пароля не требует: остановить автоматические записи
должно быть можно всегда.

## 2. Хранение пароля

- Хэш: `~/.harness/owner.argon2`, Argon2id PHC (salt 16 B, m=64 MiB, t=3, p=1), файл `0600`,
  каталог `0700`, владелец — тот же uid.
- Пароль: только stdin (`harness mode init`, `harness mode set full-auto`, поле пароля в WebUI,
  которое уходит на этот же локальный сервер). Он не пишется в argv, env, лог, audit-журнал или
  Git, не хранится в памяти дольше проверки.
- Каталог owner home переопределяется `HARNESS_OWNER_HOME` — это только *локация* store, authority
  она не даёт: без совпадения с хэшем переключение отказывает.

Небезопасный owner home отказывает: симлинк, mode не `0700`, чужой uid, каталог внутри проекта,
`owner.argon2` не `0600`, симлинк вместо файла, не-PHC содержимое.

## 3. Что происходит при продвижении

Один вызов `full_auto::promote(root, run, expect_candidate)` в процессе `harness`:

1. читает owner store и policy; при `Manual` — отказ `MODE_MANUAL`, при `paused` — `POLICY_PAUSED`;
2. читает замороженный bundle и **пересчитывает** review из его байтов
   (`promotion::review_loaded`), сверяет `review_id` и evidence digest (TOCTOU-отказ);
3. проверяет `verdict`/gate/coverage/baseline (`RUN_TIMEOUT`, `PARTIAL_SUCCESS`,
   `RUN_NOT_COMPLETE`, `UNMEASURED`, `STALE_BASELINE`, `GATE_NOT_PASS`), symlink-и в `.harness`;
4. применяет `policy::admit` (поверхности, лимиты, high-risk, дневной бюджет, `DISK_BUDGET_EXCEEDED`);
5. снимает снимок `.harness` в owner home (`undo/<run>-<review>`), применяет дерево атомарно через
   существующий `proposal::accept_loaded`, делает health check (`harness doctor` или HTTP-проба);
6. при неудаче — побайтовый rollback с `failed-harness` как evidence; каждый исход пишется в
   `~/.harness/audit.jsonl` (`0600`, append-only).

Повторное подтверждение идемпотентно (`PROMOTION_ALREADY`): дерево не двигается, второй
`applied`-строки в audit нет. Ручная приёмка того же правила: повторный `accept` уже принятого
кандидата отвечает `already`, не просит пароль и ничего не пишет, а не отказывает.

### 3.1. Audit ручной приёмки

`promotion/audit.jsonl` пишет строку с `surface` (`promote apply`, `proposal accept`,
`improve --apply`, `Full Auto`, `WebUI`), `outcome`, `review_id`, `candidate_id` и
`via=stdin-password`. Пароль, его хэш и соль в audit не попадают; `--approve-code` не оставляет
строки вообще, потому что отказывает до чтения bundle как usage-ошибка.

## 4. Что удалено

- бинарь `harness2-promoter` (`src/bin/promoter.rs`, `src/promoter.rs`);
- Unix-socket клиент и его использование (`src/promoter_client*.rs`);
- `deploy/promoter/` (unit, tmpfiles, `install.sh`, provisioning guide) и шаг установки;
- `tests/windows_promoter.rs` и `tests/promoter_deploy_script.rs`: их предмет — несуществующий
  сервис.

`src/promotion.rs` сохраняет семантику (frozen bundle → verify → atomic apply → rollback → audit);
изменилось только имя grant-типа и то, что его минтит `src/full_auto.rs`, а не socket-сервер.

## 5. Граница доверия — честно

Пароль, хэш и процесс, который их проверяет, живут под тем же uid, что и исполнитель. Это **не**
криптографическая граница против вредоносного кода, запущенного тем же пользователем: такой код
может прочитать хэш (но не восстановить пароль) и может вызвать библиотеку напрямую. Модель
защищает от *случайной* автоматической записи и от подмены решения через env/cookie/чекбокс; она
не защищает от произвольного кода с тем же uid. Поэтому Manual — это знание пароля владельца, а
не отдельный OS-principal: ручной promotion и Full Auto используют один и тот же хэш, и Manual не
превращается в Full Auto — одобряется один конкретный review. WebUI-пути (cookie, `web-login`)
закрыты жёстко: их минтит тот же процесс, и TTY/ссылка не являются owner-личностью.

## 6. Проверки

- `cargo fmt --all --check`, `cargo clippy --all-targets -- -D warnings`, `cargo test`,
  `cargo build --bins`, `npm --prefix web run test:ui`.
- `tests/full_auto_inprocess.rs`: unconfigured owner home отказывает и ничего не staging-ует;
  неверный пароль не включает Full Auto и не пишет; пароль не хранится в файле; успешное
  продвижение, идемпотентный повтор, health failure → побайтовый rollback, disk budget.
- Unit-тесты `src/owner.rs`: PHC-хэш, отсутствие хэша, неверный пароль, `0600`/`0700`, симлинк,
  чужой mode, owner home внутри проекта, rollback-state в статусе.
- `tests/proposal.rs`: нет store — `OWNER_AUTH_NOT_CONFIGURED` и дерево не изменилось; неверный
  пароль — `OWNER_AUTH_FAILED` и дерево не изменилось; верный пароль — записано ровно
  проверенное дерево, audit содержит `surface`/`via` и не содержит пароль; повторный accept
  идемпотентен; high-risk без `--confirm-high-risk` отказывает до записи; `--approve-code
  <secret>` — usage-ошибка без эха секрета.
