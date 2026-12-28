#!/usr/bin/env bash
# Hard wall-time limit: SIGINT at the limit, then SIGKILL after a fixed small grace.
# A child that ignores SIGINT cannot keep the wrapper alive past the limit, which is the property
# `scripts/m4-r01-live-pilot.sh --run` needs; the limit stays a testable, reusable step.
set -euo pipefail

usage() {
    echo "usage: scripts/m4-r01-wall-time.sh <seconds 1..3600> <command> [args...]" >&2
}

if [ $# -lt 2 ]; then
    usage
    exit 2
fi

WALL=$1
shift
case "$WALL" in
    '' | *[!0-9]*)
        echo "wall-time: '$WALL' is not a positive integer" >&2
        exit 2
        ;;
esac
if [ "$WALL" -lt 1 ] || [ "$WALL" -gt 3600 ]; then
    echo "wall-time: $WALL is outside the allowed 1..3600 seconds" >&2
    exit 2
fi

# Five seconds of graceful shutdown: enough for a signal handler, short enough that a hung child
# cannot hold the run for long.
exec timeout --foreground --signal=INT --kill-after=5 "${WALL}s" "$@"
