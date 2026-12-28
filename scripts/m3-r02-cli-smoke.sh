#!/usr/bin/env bash
#
# M3/R02 practical CLI smoke: propose -> show -> explicit accept, in a disposable checkout.
#
# The harness binary is real and every phase is a separate process. The model is a deterministic
# loopback stub (`examples/m3_r02_stub.rs`) speaking the OpenAI-compatible HTTP protocol; no cloud
# provider, key or network is used. The fixture under `tests/fixtures/m3-r02-cli-smoke/project` is
# copied to a temporary directory, and only that copy is ever written.
#
# Linux only (it uses the usual GNU coreutils); the Windows path is covered by `cargo test`.
# Exit: 0 all checks passed, 1 a check failed, 2 wrong invocation.
#
# Usage:
#   scripts/m3-r02-cli-smoke.sh [--artifacts <dir>] [--keep]

set -euo pipefail

SCRIPT_DIR=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
REPO_ROOT=$(CDPATH= cd -- "$SCRIPT_DIR/.." && pwd)
FIXTURE="$REPO_ROOT/tests/fixtures/m3-r02-cli-smoke/project"
BIN="$REPO_ROOT/target/debug/harness"
STUB="$REPO_ROOT/target/debug/examples/m3_r02_stub"

ARTIFACTS=""
KEEP=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        --artifacts)
            [ "$#" -ge 2 ] || { echo "--artifacts needs a directory" >&2; exit 2; }
            ARTIFACTS=$2
            shift 2
            ;;
        --keep)
            KEEP=1
            shift
            ;;
        -h | --help)
            sed -n '2,15p' "$0"
            exit 0
            ;;
        *)
            echo "unknown argument: $1" >&2
            exit 2
            ;;
    esac
done

if [ -n "$ARTIFACTS" ]; then
    mkdir -p "$ARTIFACTS"
    ARTIFACTS=$(CDPATH= cd -- "$ARTIFACTS" && pwd)
fi

echo "== build =="
cargo build --quiet --manifest-path "$REPO_ROOT/Cargo.toml" --bin harness --example m3_r02_stub
[ -x "$BIN" ] || { echo "missing binary: $BIN" >&2; exit 1; }
[ -x "$STUB" ] || { echo "missing stub: $STUB" >&2; exit 1; }

WORK=$(mktemp -d "${TMPDIR:-/tmp}/m3-r02-smoke.XXXXXX")
CHECKOUT="$WORK/checkout"
CONTROL="$WORK/control"
LOG="$WORK/artifacts/model-requests.jsonl"
SUMMARY="$WORK/artifacts/summary.txt"
mkdir -p "$CHECKOUT" "$CONTROL" "$WORK/artifacts"
cp -a "$FIXTURE/." "$CHECKOUT/"

STUB_PID=""
cleanup() {
    if [ -n "$STUB_PID" ]; then
        kill "$STUB_PID" 2>/dev/null || true
        wait "$STUB_PID" 2>/dev/null || true
    fi
    if [ -n "$ARTIFACTS" ]; then
        mkdir -p "$ARTIFACTS"
        cp -a "$WORK/artifacts/." "$ARTIFACTS/"
        echo "artifacts: $ARTIFACTS"
    fi
    if [ "$KEEP" -eq 1 ]; then
        echo "workspace: $WORK"
    else
        rm -rf "$WORK"
    fi
}
trap cleanup EXIT

"$STUB" --port-file "$WORK/stub.port" --log "$LOG" --control-dir "$CONTROL" \
    >"$WORK/artifacts/stub.out" 2>"$WORK/artifacts/stub.err" &
STUB_PID=$!

for _ in $(seq 1 100); do
    [ -s "$WORK/stub.port" ] && break
    sleep 0.05
done
[ -s "$WORK/stub.port" ] || { echo "stub did not start; see $WORK/artifacts/stub.err" >&2; exit 1; }
PORT=$(head -n 1 "$WORK/stub.port")

export HARNESS_BASE_URL="http://127.0.0.1:$PORT/v1"
export HARNESS_MODEL="m3-r02-scripted-stub"
export HARNESS_API_KEY="loopback-only-stub"
export HARNESS_SESSION_HEADER=""
export HARNESS_HTTP_TIMEOUT=30

case "$HARNESS_BASE_URL" in
    http://127.0.0.1:*) ;;
    *) echo "refusing a non-loopback provider: $HARNESS_BASE_URL" >&2; exit 2 ;;
esac

# --- helpers ---------------------------------------------------------------------------------

LAST_CODE=0
LAST_CALLS=0

record() {
    echo "$*" >>"$SUMMARY"
}

step_ok() {
    echo "PASS $*" | tee -a "$SUMMARY"
}

step_fail() {
    echo "FAIL $*" | tee -a "$SUMMARY"
    echo "--- last stdout ($WORK/artifacts/$LAST_NAME.out) ---" >&2
    tail -n 30 "$WORK/artifacts/$LAST_NAME.out" >&2 2>/dev/null || true
    echo "--- last stderr ($WORK/artifacts/$LAST_NAME.err) ---" >&2
    tail -n 30 "$WORK/artifacts/$LAST_NAME.err" >&2 2>/dev/null || true
    exit 1
}

calls() {
    if [ -f "$LOG" ]; then wc -l <"$LOG" | tr -d ' '; else echo 0; fi
}

# Run one real CLI process inside the disposable checkout and record its exit code and the number
# of model requests it caused. Never aborts on a non-zero exit: some phases are expected to refuse.
run_cli() {
    local name=$1
    shift
    local before after
    before=$(calls)
    set +e
    (cd "$CHECKOUT" && "$BIN" --root . "$@") \
        >"$WORK/artifacts/$name.out" 2>"$WORK/artifacts/$name.err"
    LAST_CODE=$?
    set -e
    after=$(calls)
    LAST_NAME=$name
    LAST_CALLS=$((after - before))
    record "phase=$name exit=$LAST_CODE model_calls=$LAST_CALLS"
}

expect_exit() {
    [ "$LAST_CODE" -eq "$1" ] || step_fail "$2: exit $LAST_CODE, expected $1"
}

expect_out() {
    grep -q -- "$2" "$WORK/artifacts/$LAST_NAME.out" || step_fail "$1: stdout lacks: $2"
}

expect_err() {
    grep -q -- "$2" "$WORK/artifacts/$LAST_NAME.err" || step_fail "$1: stderr lacks: $2"
}

hash_tree() {
    (cd "$CHECKOUT" && find .harness -type f -print0 | sort -z | xargs -0 sha256sum) \
        | sha256sum | awk '{print $1}'
}

hash_file() {
    sha256sum "$CHECKOUT/$1" | awk '{print $1}'
}

hash_dir() {
    (cd "$1" && find . -type f -print0 | sort -z | xargs -0 sha256sum) \
        | sha256sum | awk '{print $1}'
}

echo "== M3/R02 CLI smoke =="
echo "repo:     $REPO_ROOT"
echo "checkout: $CHECKOUT"
echo "stub:     $HARNESS_BASE_URL"
echo "commit:   $(git -C "$REPO_ROOT" rev-parse HEAD)"
record "repo=$REPO_ROOT"
record "checkout=$CHECKOUT"
record "commit=$(git -C "$REPO_ROOT" rev-parse HEAD)"
record "base_url=$HARNESS_BASE_URL"

# A pre-existing undo snapshot is service state: acceptance must carry it over untouched. The
# fixture does not ship one, so the smoke creates it in the disposable copy.
mkdir -p "$CHECKOUT/.harness/undo"
printf '1\n' >"$CHECKOUT/.harness/undo/index"

TREE_BEFORE=$(hash_tree)
MANIFEST_BEFORE=$(hash_file .harness/harness.yaml)
INSTRUCTIONS_BEFORE=$(hash_file AGENTS.md)
UNDO_BEFORE=$(hash_file .harness/undo/index)
record "harness_tree_before=$TREE_BEFORE"
record "manifest_before=$MANIFEST_BEFORE"
record "instructions_before=$INSTRUCTIONS_BEFORE"
record "undo_before=$UNDO_BEFORE"
echo "harness before: $TREE_BEFORE"

# 1. doctor: configuration before any model call, no network, no write.
echo "== 1. doctor --json =="
run_cli doctor doctor --json
expect_exit 0 "doctor"
[ "$LAST_CALLS" -eq 0 ] || step_fail "doctor: expected 0 model calls, got $LAST_CALLS"
expect_out "doctor" '"overall": "PASS"'
[ "$(hash_tree)" = "$TREE_BEFORE" ] || step_fail "doctor changed .harness"
step_ok "doctor: PASS, 0 model calls, .harness unchanged"

# 2. improve without --apply: a review bundle, no write to the working tree.
echo "== 2. improve (propose) =="
run_cli improve-a improve --task-file TASK.md --eval-suite suite.json --max-steps 12 --max-eval-cases 1
expect_exit 0 "improve-a"
[ "$LAST_CALLS" -gt 0 ] || step_fail "improve-a: no model calls happened"
expect_out "improve-a" "EVAL Gate: PASS"
expect_out "improve-a" "принято: нет — предлагается"
expect_out "improve-a" "отказов 1; ответ: В \`src/notes.txt\` 34 строки"
expect_out "improve-a" "Число строк проверить не удалось"
[ "$(hash_tree)" = "$TREE_BEFORE" ] || step_fail "improve-a changed .harness before accept"
[ "$(hash_file .harness/harness.yaml)" = "$MANIFEST_BEFORE" ] || step_fail "improve-a changed the manifest"
[ "$(hash_file AGENTS.md)" = "$INSTRUCTIONS_BEFORE" ] || step_fail "improve-a changed project instructions"
RUN_A=$(find "$CHECKOUT/runs" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort | tail -n 1)
[ -n "$RUN_A" ] || step_fail "improve-a produced no run directory"
PROPOSAL_A="$CHECKOUT/runs/$RUN_A/recursion/proposal/proposal.json"
[ -f "$PROPOSAL_A" ] || step_fail "improve-a produced no proposal.json"
for relative in \
    REPORT.md \
    proposal/proposal.json proposal/DIFF.md \
    eval/report/report.json eval/report/REPORT.md \
    eval/baseline/results.json eval/candidate/results.json; do
    [ -f "$CHECKOUT/runs/$RUN_A/recursion/$relative" ] \
        || step_fail "improve-a is missing recursion/$relative"
done
grep -q '"outcome": "fail"' "$CHECKOUT/runs/$RUN_A/recursion/eval/baseline/results.json" \
    || step_fail "improve-a baseline case is not recorded as fail"
grep -q '"outcome": "pass"' "$CHECKOUT/runs/$RUN_A/recursion/eval/candidate/results.json" \
    || step_fail "improve-a candidate case is not recorded as pass"
record "run_a=$RUN_A"
record "proposal_a=$PROPOSAL_A"
step_ok "improve-a: bundle, REPORT.md, suite/results/evidence written to runs/$RUN_A; .harness/manifest/instructions unchanged"
# Keep the review material locally for a human: the artifacts directory is not the run directory,
# and the fixture contains no secrets (absolute paths are the disposable checkout only).
cp "$CHECKOUT/runs/$RUN_A/recursion/REPORT.md" "$WORK/artifacts/a-iteration-REPORT.md"
cp "$CHECKOUT/runs/$RUN_A/recursion/proposal/proposal.json" "$WORK/artifacts/a-proposal.json"
cp "$CHECKOUT/runs/$RUN_A/recursion/proposal/DIFF.md" "$WORK/artifacts/a-DIFF.md"
cp "$CHECKOUT/runs/$RUN_A/recursion/eval/report/REPORT.md" "$WORK/artifacts/a-eval-REPORT.md"

# 3. show offline: exact diff, recomputed gate, expected candidate id, accept command.
echo "== 3. proposal show (offline review) =="
RUN_A_HASH=$(hash_dir "$CHECKOUT/runs/$RUN_A")
run_cli show-a proposal show --run "$RUN_A"
expect_exit 0 "show-a"
[ "$LAST_CALLS" -eq 0 ] || step_fail "show-a called the model: $LAST_CALLS requests"
expect_out "show-a" "EVAL Gate (пересчитан): PASS"
expect_out "show-a" "приемлемо: да"
expect_out "show-a" "## Точный diff"
expect_out "show-a" "systemprompt.md"
expect_out "show-a" "harness proposal accept --run $RUN_A --expect-candidate"
CAND_A=$(sed -n 's/^- кандидат: `\([^`]*\)`.*$/\1/p' "$WORK/artifacts/show-a.out" | head -n 1)
[ -n "$CAND_A" ] || step_fail "show-a did not print the candidate id"
[ "$(hash_tree)" = "$TREE_BEFORE" ] || step_fail "show-a wrote to .harness"
[ "$(hash_dir "$CHECKOUT/runs/$RUN_A")" = "$RUN_A_HASH" ] || step_fail "show-a changed the run directory"
record "candidate_a=$CAND_A"
step_ok "show-a: PASS, 0 model calls, bundle and .harness byte-identical; candidate $CAND_A"

# 4. Negative control: a deliberately degraded composition. The gate must FAIL and the bundle must
#    be unacceptable. Then forge the recorded verdict and confirm accept still refuses.
echo "== 4. FAIL control: degraded composition and forged PASS =="
touch "$CONTROL/degrade-composition"
run_cli improve-b improve --task-file TASK.md --eval-suite suite.json --max-steps 12 --max-eval-cases 1
expect_exit 0 "improve-b"
expect_out "improve-b" "EVAL Gate: FAIL"
expect_out "improve-b" "принято: нет — предложение неприемлемо"
rm -f "$CONTROL/degrade-composition"
RUN_B=$(find "$CHECKOUT/runs" -mindepth 1 -maxdepth 1 -type d -printf '%f\n' | sort | grep -v "^$RUN_A$" | head -n 1)
[ -n "$RUN_B" ] || step_fail "improve-b produced no run directory"
run_cli show-b proposal show --run "$RUN_B"
expect_exit 0 "show-b"
[ "$LAST_CALLS" -eq 0 ] || step_fail "show-b called the model"
expect_out "show-b" "EVAL Gate (пересчитан): FAIL"
expect_out "show-b" "приемлемо: нет"
CAND_B=$(sed -n 's/^- кандидат: `\([^`]*\)`.*$/\1/p' "$WORK/artifacts/show-b.out" | head -n 1)
[ -n "$CAND_B" ] || step_fail "show-b did not print the candidate id"
cp "$CHECKOUT/runs/$RUN_B/recursion/REPORT.md" "$WORK/artifacts/b-iteration-REPORT.md"
cp "$CHECKOUT/runs/$RUN_B/recursion/eval/report/REPORT.md" "$WORK/artifacts/b-eval-REPORT.md"
BUNDLE_B="$CHECKOUT/runs/$RUN_B/recursion"
# Forge every place a human would read a verdict from: the recorded gate ref, the gate report and
# the iteration report. The bundle is also marked acceptable and its refusal cleared. Accept must
# still recompute the gate from the frozen suite/results and refuse.
sed -i 's/"verdict": "FAIL"/"verdict": "PASS"/' "$BUNDLE_B/proposal/proposal.json"
sed -i 's/"acceptable": false/"acceptable": true/' "$BUNDLE_B/proposal/proposal.json"
sed -i 's/"refusal": "[^"]*"/"refusal": null/' "$BUNDLE_B/proposal/proposal.json"
[ -f "$BUNDLE_B/eval/report/report.json" ] \
    && sed -i 's/"verdict": "FAIL"/"verdict": "PASS"/' "$BUNDLE_B/eval/report/report.json"
[ -f "$BUNDLE_B/eval/report/REPORT.md" ] \
    && sed -i 's/^Итог: FAIL/Итог: PASS/' "$BUNDLE_B/eval/report/REPORT.md"
[ -f "$BUNDLE_B/REPORT.md" ] \
    && sed -i 's/EVAL Gate: FAIL/EVAL Gate: PASS/' "$BUNDLE_B/REPORT.md"
TREE_BEFORE_B=$(hash_tree)
run_cli accept-b proposal accept --run "$RUN_B" --expect-candidate "$CAND_B"
expect_exit 1 "accept-b"
[ "$LAST_CALLS" -eq 0 ] || step_fail "accept-b called the model"
expect_err "accept-b" "EVAL Gate"
expect_err "accept-b" "не совпадает"
[ "$(hash_tree)" = "$TREE_BEFORE_B" ] || step_fail "accept-b changed .harness"
record "run_b=$RUN_B"
record "candidate_b=$CAND_B"
step_ok "accept-b: refused a degraded candidate even after the recorded verdict was forged to PASS; .harness unchanged"

# 5. The manifest changed between propose and accept: accept must refuse and keep the working tree.
echo "== 5. FAIL control: manifest changed between propose and accept =="
cp "$CHECKOUT/.harness/harness.yaml" "$WORK/manifest.backup"
printf '\n# changed after the proposal was frozen\n' >>"$CHECKOUT/.harness/harness.yaml"
TREE_TAMPERED=$(hash_tree)
run_cli accept-a-manifest proposal accept --run "$RUN_A" --expect-candidate "$CAND_A"
expect_exit 1 "accept-a-manifest"
[ "$LAST_CALLS" -eq 0 ] || step_fail "accept-a-manifest called the model"
expect_err "accept-a-manifest" "input changed"
[ "$(hash_tree)" = "$TREE_TAMPERED" ] || step_fail "accept-a-manifest wrote to .harness"
cp "$WORK/manifest.backup" "$CHECKOUT/.harness/harness.yaml"
[ "$(hash_file .harness/harness.yaml)" = "$MANIFEST_BEFORE" ] || step_fail "manifest restore failed"
step_ok "accept-a-manifest: refused with input changed, restored manifest is byte-identical"

# 6. The explicit candidate id gate: a different id is refused without touching the tree.
echo "== 6. FAIL control: wrong --expect-candidate =="
run_cli accept-a-wrong proposal accept --run "$RUN_A" --expect-candidate 0000000000000000
expect_exit 1 "accept-a-wrong"
[ "$LAST_CALLS" -eq 0 ] || step_fail "accept-a-wrong called the model"
expect_err "accept-a-wrong" "не совпадает"
[ "$(hash_tree)" = "$TREE_BEFORE" ] || step_fail "accept-a-wrong changed .harness"
step_ok "accept-a-wrong: refused, .harness unchanged"

# 7. Explicit accept of the reviewed tree.
echo "== 7. proposal accept =="
run_cli accept-a proposal accept --run "$RUN_A" --expect-candidate "$CAND_A"
expect_exit 0 "accept-a"
[ "$LAST_CALLS" -eq 0 ] || step_fail "accept-a called the model"
expect_out "accept-a" "принято"
[ "$(hash_file .harness/harness.yaml)" = "$MANIFEST_BEFORE" ] || step_fail "accept-a changed harness.yaml"
diff -r --exclude=harness.yaml --exclude=undo \
    "$CHECKOUT/.harness" "$CHECKOUT/runs/$RUN_A/recursion/proposal/tree/.harness" \
    || step_fail "accepted tree differs from the frozen candidate"
[ -d "$CHECKOUT/.harness/undo" ] || step_fail "accept-a removed the undo directory"
[ "$(hash_file .harness/undo/index)" = "$UNDO_BEFORE" ] || step_fail "accept-a changed the undo snapshot"
step_ok "accept-a: applied exactly the frozen tree; harness.yaml and undo preserved"

# 8. A repeated accept is idempotent and writes nothing.
echo "== 8. repeated accept =="
TREE_ACCEPTED=$(hash_tree)
LIBRARY_ACCEPTED=$(hash_dir "$CHECKOUT/library/harness")
run_cli accept-a-again proposal accept --run "$RUN_A" --expect-candidate "$CAND_A"
expect_exit 0 "accept-a-again"
[ "$LAST_CALLS" -eq 0 ] || step_fail "accept-a-again called the model"
expect_out "accept-a-again" "уже принято"
[ "$(hash_tree)" = "$TREE_ACCEPTED" ] || step_fail "accept-a-again changed .harness"
[ "$(hash_dir "$CHECKOUT/library/harness")" = "$LIBRARY_ACCEPTED" ] || step_fail "accept-a-again changed the library"
step_ok "accept-a-again: already accepted, no writes"

# 9. The accepted version and its lesson survive deletion of the disposable runs/.
echo "== 9. library survives deleting runs/ =="
LIB_TREE="$CHECKOUT/library/harness/trees/$CAND_A"
[ -d "$LIB_TREE" ] || step_fail "no library tree for $CAND_A"
# The library keeps the tree files only: harness.yaml and undo/ are service state, not a version.
diff -r --exclude=harness.yaml --exclude=undo \
    "$LIB_TREE" "$CHECKOUT/runs/$RUN_A/recursion/proposal/tree/.harness" \
    || step_fail "library tree differs from the accepted version"
LESSON=$(find "$CHECKOUT/library/harness" -maxdepth 1 -type f -name '*.md' | head -n 1)
[ -n "$LESSON" ] || step_fail "no lesson in library/harness"
grep -q -- "$CAND_A" "$LESSON" || step_fail "lesson does not name the accepted tree"
grep -q -- "EVAL Gate: PASS" "$LESSON" || step_fail "lesson does not record the gate verdict"
rm -rf "$CHECKOUT/runs"
[ -d "$LIB_TREE" ] || step_fail "library tree disappeared with runs/"
[ -f "$LESSON" ] || step_fail "lesson disappeared with runs/"
[ "$(hash_dir "$CHECKOUT/library/harness")" = "$LIBRARY_ACCEPTED" ] || step_fail "library changed on runs/ deletion"
run_cli show-a-after-delete proposal show --run "$RUN_A"
expect_exit 1 "show-a-after-delete"
[ "$LAST_CALLS" -eq 0 ] || step_fail "show-a-after-delete called the model"
[ "$(hash_tree)" = "$TREE_ACCEPTED" ] || step_fail "show-a-after-delete changed .harness"
record "lesson=$LESSON"
record "library_tree=$LIB_TREE"
step_ok "library: tree and lesson intact after runs/ deletion; show now refuses cleanly"

# --- summary ---------------------------------------------------------------------------------

echo
echo "== summary =="
cat "$SUMMARY"
TOTAL_CALLS=$(calls)
echo "model calls total: $TOTAL_CALLS (all to $HARNESS_BASE_URL)"
echo "harness after:     $(hash_tree)"
echo "accepted candidate: $CAND_A"
echo "lesson:            $LESSON"
step_ok "M3/R02 CLI smoke: all checks passed"
