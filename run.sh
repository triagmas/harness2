#!/usr/bin/env bash
# Start the harness from the repository root, whatever the current directory is.
#
#   ./run.sh                       полноэкранный режим
#   ./run.sh run --message "..."   один ход
#   ./run.sh undo --list
#   ./run.sh doctor [--json]
#   ./run.sh improve --task-file TASK.md [--apply]   одна итерация рекурсии
#   ./run.sh eval-gate --suite S.json --baseline B.json --candidate C.json [--out DIR]
#
# Провайдер берётся из окружения или из `.harness.env` рядом с этим файлом (в репозиторий не
# попадает). Бинарь собирается, если его нет.
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$root"

if [ -f .harness.env ]; then
    set -a
    # shellcheck disable=SC1091
    . ./.harness.env
    set +a
fi

binary="target/release/harness"
# Собираем не только когда бинаря нет: иначе после правки кода `./run.sh` запускает вчерашний
# харнесс, и новая команда выглядит как «unknown argument».
stale() {
    [ ! -x "$binary" ] && return 0
    [ -n "$(find src Cargo.toml -newer "$binary" 2>/dev/null | head -n 1)" ]
}
if stale; then
    # rustup ставит cargo в ~/.cargo/bin, а не в системный PATH: без этого бинарь не собрать
    # в чистом окружении (cron, чужой терминал, скрипт).
    if ! command -v cargo >/dev/null 2>&1 && [ -x "$HOME/.cargo/bin/cargo" ]; then
        PATH="$HOME/.cargo/bin:$PATH"
    fi
    echo "собираю $binary" >&2
    cargo build --release
fi

if [ "$#" -eq 0 ]; then
    set -- chat
fi

# `--root` по умолчанию — каталог репозитория: инструменты разрешают пути от него, и запускать
# харнесс из другого каталога значит получить «файл не найден» на первом же шаге.
case "$1" in
    chat | run | route | undo | improve | doctor | --print | -h | --help)
        exec "./$binary" "$@" --root "$root"
        ;;
    *)
        exec "./$binary" "$@"
        ;;
esac
