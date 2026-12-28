#!/usr/bin/env bash
# M4/R01 — a bounded live-pilot kit for one disposable checkout.
#
# `--preflight` is offline: it builds the binary, copies the frozen fixture into mktemp, and asks
# `harness improve --preflight` for the plan. It never calls a model.
#
# `--run` is for a future owner-approved live run. It refuses without M4_R01_OWNER_APPROVED=1 and
# the pilot environment, runs the same preflight first, never passes --apply, and never accepts a
# proposal. This script was not executed in the preparation Issue: NO LIVE CALLS PERFORMED.
set -euo pipefail

MODE=preflight
ARTIFACTS=""
KEEP=0
MAX_STEPS=12

usage() {
    cat <<'EOF'
usage: scripts/m4-r01-live-pilot.sh [--preflight | --run] [--artifacts DIR] [--keep]
                                   [--max-steps N]

  --preflight        (default) offline plan: no model request is made
  --run              future, owner-approved live run; requires M4_R01_OWNER_APPROVED=1 and
                     HARNESS_LIVE_PILOT_ALLOW=1, HARNESS_MAX_MODEL_REQUESTS=<n>,
                     HARNESS_BASE_URL, HARNESS_MODEL and HARNESS_API_KEY in the environment
  --artifacts DIR    keep stdout/stderr, the redacted request journal and the proposal here
  --keep             leave the mktemp checkout in place
  --max-steps N      tool steps per run (default 12)

Environment:
  M4_R01_WALL_TIMEOUT  hard wall limit in seconds, 1..3600 (default 900); SIGINT at the limit,
                       SIGKILL after a fixed 5 s grace
  M4_R01_HARNESS_BIN   use an already built harness binary instead of `cargo build`

The wrapper never writes into the lab checkout: it copies tests/fixtures/m4-live-pilot/project
into a fresh mktemp directory and works only there.
EOF
}

while [ $# -gt 0 ]; do
    case "$1" in
        --preflight) MODE=preflight ;;
        --run) MODE=run ;;
        --artifacts)
            shift
            [ $# -gt 0 ] || { echo "--artifacts needs a directory" >&2; exit 2; }
            ARTIFACTS=$1
            ;;
        --keep) KEEP=1 ;;
        --max-steps)
            shift
            [ $# -gt 0 ] || { echo "--max-steps needs a number" >&2; exit 2; }
            MAX_STEPS=$1
            ;;
        --help | -h) usage; exit 0 ;;
        *) echo "unknown argument: $1" >&2; usage >&2; exit 2 ;;
    esac
    shift
done

case "$MODE" in
    preflight | run) ;;
    *) echo "unknown mode: $MODE" >&2; exit 2 ;;
esac

LAB_ROOT=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)
FIXTURE="$LAB_ROOT/tests/fixtures/m4-live-pilot/project"
BIN=${M4_R01_HARNESS_BIN:-$LAB_ROOT/target/debug/harness}
WALL_SCRIPT="$LAB_ROOT/scripts/m4-r01-wall-time.sh"

if [ ! -d "$FIXTURE" ]; then
    echo "fixture not found: $FIXTURE" >&2
    exit 2
fi

# The wall-time limit is validated before anything else in run mode: an invalid or unbounded value
# must stop the wrapper before preflight and certainly before the first model call.
validate_wall() {
    case "$1" in
        '' | *[!0-9]*)
            echo "M4_R01_WALL_TIMEOUT: '$1' is not a positive integer" >&2
            exit 2
            ;;
    esac
    if [ "$1" -lt 1 ] || [ "$1" -gt 3600 ]; then
        echo "M4_R01_WALL_TIMEOUT: $1 is outside the allowed 1..3600 seconds" >&2
        exit 2
    fi
}

if [ "$MODE" = run ]; then
    WALL=${M4_R01_WALL_TIMEOUT:-900}
    validate_wall "$WALL"
    : "${HARNESS_BASE_URL:?--run needs HARNESS_BASE_URL (the explicitly approved endpoint)}"
    : "${HARNESS_MODEL:?--run needs HARNESS_MODEL}"
    : "${HARNESS_API_KEY:?--run needs HARNESS_API_KEY in the environment; it is never written}"
    : "${HARNESS_LIVE_PILOT_ALLOW:?--run needs HARNESS_LIVE_PILOT_ALLOW=1}"
    : "${HARNESS_MAX_MODEL_REQUESTS:?--run needs HARNESS_MAX_MODEL_REQUESTS=<n>}"
    if [ "${M4_R01_OWNER_APPROVED:-}" != "1" ]; then
        echo "refused: a live run needs the owner's explicit approval (M4_R01_OWNER_APPROVED=1)" >&2
        echo "and an agreed model, endpoint and budget. Preflight is offline and needs no approval." >&2
        exit 2
    fi
    if ! command -v timeout >/dev/null 2>&1; then
        echo "refused: the wall-time limit needs the 'timeout' command" >&2
        exit 2
    fi
    if [ ! -x "$WALL_SCRIPT" ]; then
        echo "refused: wall-time helper is missing or not executable: $WALL_SCRIPT" >&2
        exit 2
    fi
fi

if [ -z "${M4_R01_HARNESS_BIN:-}" ]; then
    echo "building $BIN"
    (cd "$LAB_ROOT" && cargo build --quiet --bin harness)
fi
if [ ! -x "$BIN" ]; then
    echo "harness binary is not executable: $BIN" >&2
    exit 2
fi

WORK=$(mktemp -d "${TMPDIR:-/tmp}/m4-r01-live-pilot.XXXXXX")
CHECKOUT="$WORK/checkout"
mkdir -p "$CHECKOUT"
cp -a "$FIXTURE/." "$CHECKOUT/"

if [ -z "$ARTIFACTS" ]; then
    ARTIFACTS="$WORK/artifacts"
fi
mkdir -p "$ARTIFACTS"
ARTIFACTS=$(cd "$ARTIFACTS" && pwd)

# The journal lives with the artifacts, and the value of the key never goes into it.
export HARNESS_MODEL_LOG="$ARTIFACTS/model-requests.jsonl"

preflight() {
    set +e
    "$BIN" --root "$CHECKOUT" improve --preflight \
        --task-file "$CHECKOUT/TASK.md" \
        --eval-suite "$CHECKOUT/suite.json" \
        --max-eval-cases 1 \
        --max-steps "$MAX_STEPS" \
        >"$ARTIFACTS/preflight.out" 2>"$ARTIFACTS/preflight.err"
    code=$?
    set -e
    cat "$ARTIFACTS/preflight.out"
    if [ -s "$ARTIFACTS/preflight.err" ]; then
        cat "$ARTIFACTS/preflight.err" >&2
    fi
    return "$code"
}

echo
echo "== preflight (offline, no model request) =="
if ! preflight; then
    echo >&2
    echo "preflight did not say GO — the live run is not started" >&2
    exit 1
fi

if [ "$MODE" = preflight ]; then
    echo
    echo "checkout:  $CHECKOUT"
    echo "artifacts: $ARTIFACTS"
    echo "NO LIVE CALLS PERFORMED — this was the offline plan."
    if [ "$KEEP" = 0 ]; then
        rm -rf "$WORK"
    fi
    exit 0
fi

echo
echo "== live run: one improve, no --apply, wall limit ${WALL}s (SIGINT, then SIGKILL after 5s) =="
set +e
"$WALL_SCRIPT" "$WALL" "$BIN" --root "$CHECKOUT" improve \
    --task-file "$CHECKOUT/TASK.md" \
    --eval-suite "$CHECKOUT/suite.json" \
    --max-eval-cases 1 \
    --max-steps "$MAX_STEPS" \
    >"$ARTIFACTS/improve.out" 2>"$ARTIFACTS/improve.err"
IMPROVE_CODE=$?
set -e
cat "$ARTIFACTS/improve.out"
if [ -s "$ARTIFACTS/improve.err" ]; then
    cat "$ARTIFACTS/improve.err" >&2
fi

RUN_ID=$(find "$CHECKOUT/runs" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' 2>/dev/null | sort | tail -n 1 || true)
SHOW_CODE=not_run
if [ -n "$RUN_ID" ]; then
    set +e
    "$BIN" --root "$CHECKOUT" proposal show --run "$RUN_ID" \
        >"$ARTIFACTS/proposal-show.out" 2>"$ARTIFACTS/proposal-show.err"
    SHOW_CODE=$?
    set -e
    cat "$ARTIFACTS/proposal-show.out"
    if [ -s "$ARTIFACTS/proposal-show.err" ]; then
        cat "$ARTIFACTS/proposal-show.err" >&2
    fi
fi

REQUESTS=$(wc -l <"$HARNESS_MODEL_LOG" 2>/dev/null || echo 0)
DENIED=$(grep -c '"outcome":"denied"' "$HARNESS_MODEL_LOG" 2>/dev/null || true)
DENIED=${DENIED:-0}
WALL_KILLED=no
case "$IMPROVE_CODE" in
    124 | 137) WALL_KILLED=yes ;;
esac
REQUESTS_LINE=$(grep -o '\[модельных запросов: [0-9]*[^]]*\]' "$ARTIFACTS/improve.out" 2>/dev/null | tail -n 1 || true)
TOKENS_LINE=$(grep -o '\[расход: [^]]*\]' "$ARTIFACTS/improve.out" 2>/dev/null | tail -n 1 || true)
GATE_LINE=$(grep -m1 '^EVAL Gate:' "$ARTIFACTS/improve.out" 2>/dev/null || true)

{
    echo "mode: run"
    echo "improve_exit: $IMPROVE_CODE"
    echo "proposal_show_exit: $SHOW_CODE"
    echo "run_id: ${RUN_ID:-none}"
    echo "cap: ${HARNESS_MAX_MODEL_REQUESTS}"
    echo "wall_timeout_seconds: ${WALL}"
    echo "wall_killed: ${WALL_KILLED}"
    echo "requests_logged: $REQUESTS"
    echo "requests_denied_by_cap: $DENIED"
    echo "requests_printed: ${REQUESTS_LINE:-unavailable}"
    echo "tokens: ${TOKENS_LINE:-unavailable}"
    echo "gate: ${GATE_LINE:-not observed}"
    echo "cost: unknown unless cost_usd is present in the journal or a tariff was configured separately"
    echo "proposal_accept: not performed (a live pilot never auto-accepts)"
    if [ "$WALL_KILLED" = yes ]; then
        echo "status: STOP/INCONCLUSIVE (wall-time limit)"
        echo "outcome: STOPPED by wall-time before a final answer; nothing was applied or accepted"
    elif [ "$IMPROVE_CODE" -ne 0 ]; then
        echo "status: STOP/INCONCLUSIVE"
        echo "outcome: STOPPED or INCONCLUSIVE — read improve.err; nothing was applied or accepted"
    else
        echo "status: FINISHED"
        echo "outcome: iteration finished; review proposal-show.out before any accept decision"
    fi
} >"$ARTIFACTS/summary.txt"
cat "$ARTIFACTS/summary.txt"

echo
echo "checkout:  $CHECKOUT"
echo "artifacts: $ARTIFACTS"
echo "NO proposal accept was performed."
if [ "$KEEP" = 0 ]; then
    rm -rf "$WORK"
fi
if [ "$IMPROVE_CODE" -ne 0 ]; then
    exit "$IMPROVE_CODE"
fi
exit 0
