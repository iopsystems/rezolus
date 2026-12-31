#!/usr/bin/env bash
# tests/viewer_smoke.sh — end-to-end smoke test for `rezolus view`.
#
# Spawns the viewer in five base configurations (upload-only, file mode, A/B
# file mode, N-way 3-recording .dendro, proxy enabled) on adjacent ports, hits
# the public API
# endpoints, and asserts the expected mode + payload shape. Also covers
# experiment attach / detach via /api/v1/captures/experiment.
#
# Live mode is intentionally skipped — it requires a running rezolus
# agent and isn't reproducible from a dev/CI machine without one.
#
# Requirements: cargo, bash 4+, curl, jq. Listens on 18500-18509; honours CARGO_TARGET_DIR.
# Exits 0 on full pass, 1 on first failed assertion (with the failing
# server's log printed for context).

set -euo pipefail
cd "$(dirname "$0")/.."

TARGET_DIR="${CARGO_TARGET_DIR:-./target}"
REZOLUS="$TARGET_DIR/debug/rezolus"
PORT_UPLOAD=18500
PORT_FILE=18501
PORT_AB=18502
PORT_PROXY=18503
PORT_NWAY=18504

RECORDING_FILE=site/viewer/data/cachecannon.dendro
RECORDING_AB_A=site/viewer/data/AB_base.dendro
RECORDING_AB_B=site/viewer/data/AB_base_pin.dendro

LOGDIR=$(mktemp -d -t rezolus-smoke-XXXXXX)
echo "logs: $LOGDIR"

# A 3-recording archive for the N-way (N > 2) section: redis / valkey / envoy,
# so `/api/v1/captures` should enumerate three named captures, not just the
# two A/B slots. Built by the rez crate's fixture example.
NWAY_REZ="$LOGDIR/three.dendro"

# Build before launching anything so a compile failure surfaces early.
# Examples include `gen_ab_fixtures`, the AB smoke section's fixture
# generator — kept out of the production binary.
cargo build --bin rezolus --example gen_ab_fixtures 2>&1 | tail -3

# Generate the N-way fixture (3 recordings). The example lives in the rez
# crate behind `test-support` so it never ships in the binary.
cargo run -q -p rez --features test-support --example write_fixture -- "$NWAY_REZ" 3 2>&1 | tail -1

# Don't pop browser tabs during the smoke test.
export REZOLUS_NO_OPEN=1

# Launch all five. Each writes its log to $LOGDIR so failures can be
# triaged without re-running.
"$REZOLUS" view \
    --listen 127.0.0.1:$PORT_UPLOAD \
    > "$LOGDIR/upload.log" 2>&1 &
PID_UPLOAD=$!

"$REZOLUS" view "$RECORDING_FILE" \
    --listen 127.0.0.1:$PORT_FILE \
    > "$LOGDIR/file.log" 2>&1 &
PID_FILE=$!

"$REZOLUS" view "$RECORDING_AB_A" "$RECORDING_AB_B" \
    --listen 127.0.0.1:$PORT_AB \
    > "$LOGDIR/ab.log" 2>&1 &
PID_AB=$!

"$REZOLUS" view "$NWAY_REZ" \
    --listen 127.0.0.1:$PORT_NWAY \
    > "$LOGDIR/nway.log" 2>&1 &
PID_NWAY=$!

"$REZOLUS" view \
    --proxy-allow=httpbin.org \
    --listen 127.0.0.1:$PORT_PROXY \
    > "$LOGDIR/proxy.log" 2>&1 &
PID_PROXY=$!

cleanup() {
    kill "$PID_UPLOAD" "$PID_FILE" "$PID_AB" "$PID_NWAY" "$PID_PROXY" 2>/dev/null || true
    wait 2>/dev/null || true
}
trap cleanup EXIT

# Wait for each port to accept connections (up to 30 s). Bash's
# /dev/tcp is built-in and works on both macOS and Linux.
wait_for_port() {
    local port=$1 tries=30
    while ! (echo > /dev/tcp/127.0.0.1/"$port") 2>/dev/null; do
        sleep 1
        tries=$((tries - 1))
        if [ "$tries" -le 0 ]; then
            echo "FAIL: port $port did not open within 30 s"
            return 1
        fi
    done
}

for port in $PORT_UPLOAD $PORT_FILE $PORT_AB $PORT_NWAY $PORT_PROXY; do
    wait_for_port "$port" || {
        echo "--- log for port $port ---"
        case $port in
            $PORT_UPLOAD) cat "$LOGDIR/upload.log" ;;
            $PORT_FILE)   cat "$LOGDIR/file.log" ;;
            $PORT_AB)     cat "$LOGDIR/ab.log" ;;
            $PORT_NWAY)   cat "$LOGDIR/nway.log" ;;
            $PORT_PROXY)  cat "$LOGDIR/proxy.log" ;;
        esac
        exit 1
    }
done

# Failure surfaces: print the failing assertion + the most relevant
# server log so triage doesn't need a re-run.
fail() {
    local label=$1 got=$2 want=$3 logfile=$4
    echo "FAIL: $label"
    echo "  got:  $got"
    echo "  want: $want"
    if [ -n "$logfile" ] && [ -s "$logfile" ]; then
        echo "--- $logfile ---"
        cat "$logfile"
    fi
    exit 1
}

eq() {
    local label=$1 got=$2 want=$3 logfile=${4:-}
    if [ "$got" != "$want" ]; then
        fail "$label" "$got" "$want" "$logfile"
    fi
}

mode_at() { curl -fsS "http://127.0.0.1:$1/api/v1/mode"; }

echo "==> /api/v1/mode (all five)"
mode=$(mode_at $PORT_UPLOAD)
eq "upload mode loaded"      "$(echo "$mode" | jq -r .loaded)"       "false"    "$LOGDIR/upload.log"
eq "upload mode url_loading" "$(echo "$mode" | jq -r .url_loading)"  "disabled" "$LOGDIR/upload.log"

mode=$(mode_at $PORT_FILE)
eq "file mode loaded"        "$(echo "$mode" | jq -r .loaded)"       "true"     "$LOGDIR/file.log"

mode=$(mode_at $PORT_AB)
eq "A/B compare_mode"        "$(echo "$mode" | jq -r .compare_mode)" "true"     "$LOGDIR/ab.log"

echo "==> /api/v1/captures lists the attached captures"
caps=$(curl -fsS "http://127.0.0.1:$PORT_AB/api/v1/captures")
eq "A/B captures count"      "$(echo "$caps" | jq -r 'length')"        "2"        "$LOGDIR/ab.log"
eq "A/B first capture id"    "$(echo "$caps" | jq -r '.[0].id')"       "baseline" "$LOGDIR/ab.log"
eq "A/B second capture id"   "$(echo "$caps" | jq -r '.[1].id')"       "experiment" "$LOGDIR/ab.log"
# A single-file server lists exactly the baseline.
caps1=$(curl -fsS "http://127.0.0.1:$PORT_FILE/api/v1/captures")
eq "single-file captures"    "$(echo "$caps1" | jq -r 'length')"       "1"        "$LOGDIR/file.log"
eq "single-file id"          "$(echo "$caps1" | jq -r '.[0].id')"      "baseline" "$LOGDIR/file.log"

# Named-id resolution: `?capture=experiment` must answer about the experiment,
# and an UNKNOWN id must error rather than silently returning the baseline
# (the pre-fix behavior, when CaptureId::parse_opt collapsed unknowns).
expmeta=$(curl -fsS "http://127.0.0.1:$PORT_AB/api/v1/metadata?capture=experiment")
eq "experiment metadata status" "$(echo "$expmeta" | jq -r .status)" "success" "$LOGDIR/ab.log"
unknown=$(curl -fsS "http://127.0.0.1:$PORT_AB/api/v1/metadata?capture=nope")
eq "unknown capture errors"  "$(echo "$unknown" | jq -r .status)"     "error"    "$LOGDIR/ab.log"
eq "unknown capture type"    "$(echo "$unknown" | jq -r .errorType)"  "capture_not_found" "$LOGDIR/ab.log"

echo "==> N-way (N > 2): a 3-recording archive opens as one combined view"
# Without `arm` labels the recordings of an archive are one combined view:
# one capture, every recording's series in it under its `source`.
ncaps=$(curl -fsS "http://127.0.0.1:$PORT_NWAY/api/v1/captures")
eq "N-way captures count"    "$(echo "$ncaps" | jq -r 'length')"       "1"        "$LOGDIR/nway.log"
eq "N-way capture id"        "$(echo "$ncaps" | jq -r '.[0].id')"      "baseline" "$LOGDIR/nway.log"
nq=$(curl -fsS "http://127.0.0.1:$PORT_NWAY/api/v1/query_range?query=sum%20by%20(source)%20(irate(cpu_cycles%5B2s%5D))&start=0&end=2000000000&step=1")
eq "N-way series per recording" "$(echo "$nq" | jq -r '[.data.result[].metric.source] | sort | join(",")')" "envoy,redis,valkey" "$LOGDIR/nway.log"
nbad=$(curl -fsS "http://127.0.0.1:$PORT_NWAY/api/v1/metadata?capture=nope")
eq "N-way unknown errors"    "$(echo "$nbad" | jq -r .errorType)"      "capture_not_found" "$LOGDIR/nway.log"

mode=$(mode_at $PORT_PROXY)
eq "proxy url_loading"       "$(echo "$mode" | jq -r .url_loading)"  "proxy"    "$LOGDIR/proxy.log"

echo "==> /api/v1/sections returns navigation"
sections=$(curl -fsS "http://127.0.0.1:$PORT_FILE/api/v1/sections")
echo "$sections" | jq -e '.data.sections | length > 0' >/dev/null \
    || fail "sections payload empty" "$sections" "non-empty .data.sections" "$LOGDIR/file.log"

echo "==> the built-in templates: the cachecannon recording carries no KPIs of its own"
# The cachecannon KPI section comes from the built-in cachecannon template,
# matched by the recording's source; with an empty built-in registry it is
# absent.
echo "$sections" | jq -e '[.data.sections[].route] | any(. == "/service/cachecannon")' >/dev/null \
    || fail "no built-in cachecannon KPI section" "$(echo "$sections" | jq -c '[.data.sections[].route]')" "/service/cachecannon" "$LOGDIR/file.log"

echo "==> /data/<section>.json returns groups"
overview=$(curl -fsS "http://127.0.0.1:$PORT_FILE/data/overview.json")
echo "$overview" | jq -e '.groups | length > 0' >/dev/null \
    || fail "overview payload empty" "$(echo "$overview" | head -c 200)" "non-empty .groups" "$LOGDIR/file.log"

echo "==> /api/v1/query_range returns matrix"
rq=$(curl -fsS "http://127.0.0.1:$PORT_FILE/api/v1/query_range?query=cpu_cores&start=0&end=10000000000&step=60")
eq "range query status" "$(echo "$rq" | jq -r .status)" "success" "$LOGDIR/file.log"

echo "==> /api/v1/fidelity measures the query's metrics"
fq=$(curl -fsS "http://127.0.0.1:$PORT_FILE/api/v1/fidelity?query=cpu_cores&start=0&end=10000000000&step=60&points=300")
eq "fidelity status" "$(echo "$fq" | jq -r .status)" "success" "$LOGDIR/file.log"
eq "fidelity metric" "$(echo "$fq" | jq -r '.data.metrics[0].metric')" "cpu_cores" "$LOGDIR/file.log"

echo "==> /api/v1/load_url forbidden when proxy disabled"
lu=$(curl -fsS -X POST -H 'content-type: application/json' \
     -d '{"url":"https://httpbin.org/bytes/100"}' \
     "http://127.0.0.1:$PORT_UPLOAD/api/v1/load_url")
eq "load_url forbidden envelope" "$(echo "$lu" | jq -r .errorType)" "forbidden" "$LOGDIR/upload.log"

echo "==> /api/v1/load_url proxies when allowed (httpbin returns no recording → invalid_recording)"
# Network test: tolerate a transient httpbin outage by warning rather
# than failing. The response shape (envelope with errorType) is what
# we're really verifying.
if lu=$(curl -fsS --max-time 10 -X POST -H 'content-type: application/json' \
        -d '{"url":"https://httpbin.org/bytes/100"}' \
        "http://127.0.0.1:$PORT_PROXY/api/v1/load_url"); then
    eq "load_url proxied errorType" "$(echo "$lu" | jq -r .errorType)" "invalid_recording" "$LOGDIR/proxy.log"
else
    echo "    (skipped: httpbin.org unreachable)"
fi

echo "==> POST /api/v1/captures/experiment attaches experiment"
curl -fsS -X POST --data-binary @"$RECORDING_AB_B" \
    -H 'Content-Type: application/octet-stream' \
    -H "x-rezolus-filename: $(basename "$RECORDING_AB_B")" \
    "http://127.0.0.1:$PORT_FILE/api/v1/captures/experiment" >/dev/null
sleep 1
mode=$(mode_at $PORT_FILE)
eq "experiment attached → compare_mode" "$(echo "$mode" | jq -r .compare_mode)" "true" "$LOGDIR/file.log"

echo "==> POST /api/v1/save_with_selection in two-file compare returns a .dendro"
# A report is a .dendro; a compare save holds both sides as recordings.
SAVE_RESP="$LOGDIR/two-file-save.dendro"
curl -fsS -X POST \
    -H 'Content-Type: application/json' \
    -d '{"entries":[{"chartId":"smoke","section":"overview","sectionName":"Overview","groupName":"smoke","promql_query":"cpu_cores","chartOpts":{}}],"trim_columns":false}' \
    "http://127.0.0.1:$PORT_FILE/api/v1/save_with_selection" \
    -o "$SAVE_RESP"

# It must be a .dendro archive holding both sides as recordings.
save_meta=$("$REZOLUS" recording metadata -i "$SAVE_RESP" 2>&1)
case "$save_meta" in
    *"2 recording(s)"*) : ;;
    *) fail "compare save: not a 2-recording .dendro" "$save_meta" "2 recording(s)" "$LOGDIR/file.log" ;;
esac
# Each side is labelled with its arm, so the report reopens as the comparison.
save_arms=$("$REZOLUS" recording metadata -i "$SAVE_RESP" --json \
    | jq -r '[.recordings[].labels.arm] | join(",")')
eq "compare save arms" "$save_arms" "baseline,experiment" "$LOGDIR/file.log"

echo "==> reload the saved .dendro, it re-opens as a 2-capture compare and re-saves"
PORT_ROUNDTRIP=18506
"$REZOLUS" view "$SAVE_RESP" \
    --listen 127.0.0.1:$PORT_ROUNDTRIP \
    > "$LOGDIR/roundtrip.log" 2>&1 &
PID_ROUNDTRIP=$!
trap 'kill $PID_UPLOAD $PID_FILE $PID_AB $PID_NWAY $PID_PROXY $PID_ROUNDTRIP 2>/dev/null || true; wait 2>/dev/null || true' EXIT

wait_for_port $PORT_ROUNDTRIP || {
    echo "--- log for round-trip viewer ---"
    cat "$LOGDIR/roundtrip.log"
    exit 1
}

# Reloaded as a compare: two captures, and the anchor carries the selection.
rtcaps=$(curl -fsS "http://127.0.0.1:$PORT_ROUNDTRIP/api/v1/captures")
eq "round-trip captures count" "$(echo "$rtcaps" | jq -r 'length')" "2" "$LOGDIR/roundtrip.log"
rtsel=$(curl -fsS "http://127.0.0.1:$PORT_ROUNDTRIP/api/v1/selection")
echo "$rtsel" | jq -e '.entries | length > 0' >/dev/null \
    || fail "round-trip: saved selection did not survive" "$(echo "$rtsel" | head -c 160)" "non-empty .entries" "$LOGDIR/roundtrip.log"

# Saving again still yields a 2-recording .dendro.
ROUNDTRIP_RESP="$LOGDIR/two-file-save-2.dendro"
curl -fsS -X POST \
    -H 'Content-Type: application/json' \
    -d '{"entries":[{"chartId":"smoke","section":"overview","sectionName":"Overview","groupName":"smoke","promql_query":"cpu_cores","chartOpts":{}}],"trim_columns":false}' \
    "http://127.0.0.1:$PORT_ROUNDTRIP/api/v1/save_with_selection" \
    -o "$ROUNDTRIP_RESP"
rt_meta=$("$REZOLUS" recording metadata -i "$ROUNDTRIP_RESP" 2>&1)
case "$rt_meta" in
    *"2 recording(s)"*) : ;;
    *) fail "round-trip re-save: not a 2-recording .dendro" "$rt_meta" "2 recording(s)" "$LOGDIR/roundtrip.log" ;;
esac

kill $PID_ROUNDTRIP 2>/dev/null || true
wait $PID_ROUNDTRIP 2>/dev/null || true

echo "==> DELETE /api/v1/captures/experiment detaches"
curl -fsS -X DELETE "http://127.0.0.1:$PORT_FILE/api/v1/captures/experiment" >/dev/null
sleep 1
mode=$(mode_at $PORT_FILE)
eq "experiment detached → compare_mode" "$(echo "$mode" | jq -r .compare_mode)" "false" "$LOGDIR/file.log"

echo "==> static assets respond 200"
for path in / /about /lib/style.css; do
    status=$(curl -fsS -o /dev/null -w '%{http_code}' "http://127.0.0.1:$PORT_UPLOAD$path" || true)
    eq "static $path" "$status" "200" "$LOGDIR/upload.log"
done

# `grep -q` exits at its first match. When the `echo` feeding it is still
# writing (a payload past the pipe buffer, 16 KiB on macOS before it grows),
# echo takes EPIPE, the pipeline fails under pipefail, and the `||` reports
# the string missing from a file that has it. Observed once on selection.js
# (62 KB); timing-dependent. A here-string has no writer to fail.
echo "==> served JS bundle carries the URL view-state module"
url_state_js=$(curl -fsS "http://127.0.0.1:$PORT_FILE/lib/ui/url_state.js")
grep -q "parseViewState" <<< "$url_state_js" \
    || fail "ui/url_state.js missing parseViewState" "" "parseViewState present" "$LOGDIR/file.log"

echo "==> served JS bundle has the Notebook rename + new Selection sidebar"
selection_js=$(curl -fsS "http://127.0.0.1:$PORT_FILE/lib/selection/selection.js")
grep -q "notebookStore" <<< "$selection_js" \
    || fail "selection.js missing notebookStore identifier" "" "notebookStore present" "$LOGDIR/file.log"
grep -q "loadedSelectionStore" <<< "$selection_js" \
    || fail "selection.js missing loadedSelectionStore identifier" "" "loadedSelectionStore present" "$LOGDIR/file.log"
grep -q "LoadedSelectionView" <<< "$selection_js" \
    || fail "selection.js missing LoadedSelectionView" "" "LoadedSelectionView present" "$LOGDIR/file.log"
# Sanity: the old identifiers should be gone (modulo the unrelated
# `toggleSelection`, `isSelected`, `selectionCardTitle`, etc. which
# stay — only the workspace-store identifiers were renamed).
if grep -E "(\bselectionStore\b|\bSelectionView\b|\bpersistSelection\b)" >/dev/null <<< "$selection_js"; then
    fail "selection.js still has old workspace identifiers" \
         "$(echo "$selection_js" | grep -nE '(\bselectionStore\b|\bSelectionView\b|\bpersistSelection\b)' | head -3)" \
         "no old store identifiers" "$LOGDIR/file.log"
fi

PORT_AB_COMBINED=18508
COMBINED_AB="$LOGDIR/combined-ab.dendro"

echo "==> recording combine --ab writes a .dendro the viewer opens as a compare"
# Single-source fixtures so --ab can unambiguously assign each input to a
# side. Generated at test time (see `examples/gen_ab_fixtures.rs`) rather
# than checked in — keeps the tree free of binary blobs whose meaning
# would silently drift from the writer.
# The example writes parquet, which `recording upgrade` converts.
AB_A="$LOGDIR/ab_source_a.parquet"
AB_B="$LOGDIR/ab_source_b.parquet"
"$TARGET_DIR/debug/examples/gen_ab_fixtures" "$AB_A" "$AB_B" \
    > "$LOGDIR/gen-ab.log" 2>&1 \
    || fail "gen_ab_fixtures failed" "$(cat "$LOGDIR/gen-ab.log")" "exit 0" "$LOGDIR/gen-ab.log"
# The parquet itself is refused, naming the upgrade.
if "$REZOLUS" recording combine "$AB_A" "$AB_B" -o "$LOGDIR/refused.dendro" \
    > "$LOGDIR/combine-legacy.log" 2>&1; then
    fail "combine of parquet inputs was not refused" "exit 0" "exit 1" "$LOGDIR/combine-legacy.log"
fi
grep -q 'recording upgrade' "$LOGDIR/combine-legacy.log" \
    || fail "the refusal does not name the upgrade" "$(cat "$LOGDIR/combine-legacy.log")" "recording upgrade" "$LOGDIR/combine-legacy.log"
for f in "$AB_A" "$AB_B"; do
    "$REZOLUS" recording upgrade "$f" >> "$LOGDIR/combine-ab.log" 2>&1 \
        || fail "recording upgrade failed" "$(cat "$LOGDIR/combine-ab.log")" "exit 0" "$LOGDIR/combine-ab.log"
done
AB_A="${AB_A%.parquet}.dendro"
AB_B="${AB_B%.parquet}.dendro"
"$REZOLUS" recording combine \
    "$AB_A" \
    "$AB_B" \
    -o "$COMBINED_AB" \
    --ab baseline=ab_source_a.dendro experiment=ab_source_b.dendro \
    > "$LOGDIR/combine-ab.log" 2>&1 \
    || fail "recording combine --ab failed" "$(cat "$LOGDIR/combine-ab.log")" "exit 0" "$LOGDIR/combine-ab.log"
# Outputs other than .dendro are refused, naming the .dendro to write.
if "$REZOLUS" recording combine "$AB_A" "$AB_B" -o "$LOGDIR/x.parquet.ab.tar" \
    --ab baseline=ab_source_a.dendro experiment=ab_source_b.dendro > "$LOGDIR/combine-tar.log" 2>&1; then
    fail "combine to a .parquet.ab.tar was not refused" "exit 0" "exit 1" "$LOGDIR/combine-tar.log"
fi
grep -q '.dendro' "$LOGDIR/combine-tar.log" \
    || fail "the refusal does not name .dendro" "$(cat "$LOGDIR/combine-tar.log")" ".dendro" "$LOGDIR/combine-tar.log"

"$REZOLUS" view "$COMBINED_AB" \
    --listen 127.0.0.1:$PORT_AB_COMBINED \
    > "$LOGDIR/ab-combined.log" 2>&1 &
PID_AB_COMBINED=$!
trap 'kill $PID_UPLOAD $PID_FILE $PID_AB $PID_NWAY $PID_PROXY $PID_AB_COMBINED 2>/dev/null || true; wait 2>/dev/null || true' EXIT

wait_for_port $PORT_AB_COMBINED || {
    echo "--- log for combined-AB viewer ---"
    cat "$LOGDIR/ab-combined.log"
    exit 1
}

mode=$(curl -fsS "http://127.0.0.1:$PORT_AB_COMBINED/api/v1/mode")
eq "combined-AB compare_mode" "$(echo "$mode" | jq -r .compare_mode)" "true" "$LOGDIR/ab-combined.log"
eq "combined-AB loaded"       "$(echo "$mode" | jq -r .loaded)"       "true" "$LOGDIR/ab-combined.log"

echo "==> Save as Report produces a trimmed .dendro"
PORT_REPORT=18505
# Pin one chart and POST a tiny selection that touches one column.
SELECTION=$(cat <<JSON
{
  "version": 1,
  "saved_at": "2026-05-12T00:00:00Z",
  "entries": [
    {"chartId": "cpu_cores", "section": "/cpu", "promql_query": "cpu_cores"}
  ]
}
JSON
)
REPORT_RECORDING="$LOGDIR/report.dendro"
curl -fsS -X POST -H 'content-type: application/json' \
     -d "$SELECTION" \
     "http://127.0.0.1:$PORT_FILE/api/v1/save_with_selection" \
     --output "$REPORT_RECORDING" \
     || fail "save_with_selection failed" "" "exit 0" "$LOGDIR/file.log"
[ -s "$REPORT_RECORDING" ] || fail "report is empty" "0" ">0" "$LOGDIR/file.log"
head -c 16 "$REPORT_RECORDING" | grep -q 'SQLite format 3' \
    || fail "report is not a .dendro (SQLite) archive" "$(head -c 16 "$REPORT_RECORDING" | od -c | head -1)" "SQLite format 3" "$LOGDIR/file.log"

echo "==> trimmed report loads in a fresh viewer with report mode active"
"$REZOLUS" view "$REPORT_RECORDING" \
    --listen 127.0.0.1:$PORT_REPORT \
    > "$LOGDIR/report.log" 2>&1 &
PID_REPORT=$!
trap 'kill $PID_UPLOAD $PID_FILE $PID_AB $PID_NWAY $PID_PROXY $PID_AB_COMBINED $PID_REPORT 2>/dev/null || true; wait 2>/dev/null || true' EXIT

wait_for_port $PORT_REPORT || {
    echo "--- log for report viewer ---"
    cat "$LOGDIR/report.log"
    exit 1
}

mode=$(curl -fsS "http://127.0.0.1:$PORT_REPORT/api/v1/mode")
eq "report mode flag"          "$(echo "$mode" | jq -r .report)"        "true" "$LOGDIR/report.log"
sections=$(curl -fsS "http://127.0.0.1:$PORT_REPORT/api/v1/sections")
section_count=$(echo "$sections" | jq -r '.data.sections | length')
eq "report mode section count" "$section_count"                          "0"    "$LOGDIR/report.log"

# Simple-capture mode: a non-Rezolus recording (Prometheus source),
# tests/fixtures/upgraded/simple_capture.dendro, the upgrade of the parquet
# fixture in tests/fixtures/legacy (see tests/fixtures/README.md). That
# parquet was made with a 5.x recorder:
#   cat > /tmp/metrics <<'PROM'
#   # HELP http_requests_total Total HTTP requests
#   # TYPE http_requests_total counter
#   http_requests_total{method="get",route="/"} 42
#   http_requests_total{method="post",route="/api"} 7
#   # HELP queue_depth Pending items
#   # TYPE queue_depth gauge
#   queue_depth 3
#   PROM
#   ( cd /tmp && python3 -m http.server 18651 >/dev/null 2>&1 & echo $! > /tmp/prom.pid )
#   sleep 1
#   rezolus record --interval 1s --duration 3s \
#       http://127.0.0.1:18651/metrics simple_capture.parquet
#   kill "$(cat /tmp/prom.pid)"
PORT_SIMPLE=18507
RECORDING_SIMPLE=tests/fixtures/upgraded/simple_capture.dendro
echo "==> simple-capture: non-Rezolus recording fixture"
"$REZOLUS" view "$RECORDING_SIMPLE" \
    --listen 127.0.0.1:$PORT_SIMPLE \
    > "$LOGDIR/simple.log" 2>&1 &
PID_SIMPLE=$!
trap 'kill $PID_UPLOAD $PID_FILE $PID_AB $PID_NWAY $PID_PROXY $PID_AB_COMBINED $PID_REPORT $PID_SIMPLE 2>/dev/null || true; wait 2>/dev/null || true' EXIT

wait_for_port $PORT_SIMPLE || {
    echo "--- log for simple-capture viewer ---"
    cat "$LOGDIR/simple.log"
    exit 1
}

BASE="http://127.0.0.1:$PORT_SIMPLE"

echo "==> simple-capture: /api/v1/metrics returns non-empty typed catalog"
metrics_json=$(curl -fsS "$BASE/api/v1/metrics")
echo "$metrics_json" | jq -e '.metrics | length > 0' >/dev/null \
    || fail "simple-capture metrics catalog empty" "$metrics_json" "non-empty .metrics" "$LOGDIR/simple.log"
echo "$metrics_json" | jq -e '.metrics[0] | has("name") and has("metric_type") and has("series_count")' >/dev/null \
    || fail "simple-capture metrics entry missing required fields" "$(echo "$metrics_json" | jq '.metrics[0]')" "name+metric_type+series_count" "$LOGDIR/simple.log"

echo "==> simple-capture: /api/v1/sections has /source/ entry, no /cpu built-in"
sections_json=$(curl -fsS "$BASE/api/v1/sections")
echo "$sections_json" | jq -e '[.data.sections[].route] | any(startswith("/source/"))' >/dev/null \
    || fail "simple-capture sections missing /source/ route" "$sections_json" "route starting with /source/" "$LOGDIR/simple.log"
echo "$sections_json" | jq -e '[.data.sections[].route] | any(. == "/cpu") | not' >/dev/null \
    || fail "simple-capture sections has /cpu built-in (should be suppressed)" "$sections_json" "no /cpu route" "$LOGDIR/simple.log"

echo "==> simple-capture: /api/v1/timestamps returns non-empty timestamps array"
timestamps_json=$(curl -fsS "$BASE/api/v1/timestamps?source=127.0.0.1-18651")
echo "$timestamps_json" | jq -e '.timestamps | length > 0' >/dev/null \
    || fail "simple-capture timestamps empty" "$timestamps_json" "non-empty .timestamps" "$LOGDIR/simple.log"

echo "==> a legacy file is converted on load and served"
LEGACY=tests/fixtures/legacy/simple_capture.parquet
PORT_LEGACY=18509
"$REZOLUS" view "$LEGACY" --listen 127.0.0.1:$PORT_LEGACY \
    > "$LOGDIR/legacy.log" 2>&1 &
PID_LEGACY=$!
trap 'kill $PID_UPLOAD $PID_FILE $PID_AB $PID_NWAY $PID_PROXY $PID_AB_COMBINED $PID_REPORT $PID_SIMPLE $PID_LEGACY 2>/dev/null || true; wait 2>/dev/null || true' EXIT
wait_for_port $PORT_LEGACY || {
    echo "--- log for legacy viewer ---"
    cat "$LOGDIR/legacy.log"
    exit 1
}
mode=$(mode_at $PORT_LEGACY)
eq "legacy view loaded"       "$(echo "$mode" | jq -r .loaded)"       "true"  "$LOGDIR/legacy.log"
eq "legacy view compare_mode" "$(echo "$mode" | jq -r .compare_mode)" "false" "$LOGDIR/legacy.log"
metrics_json=$(curl -fsS "http://127.0.0.1:$PORT_LEGACY/api/v1/metrics")
echo "$metrics_json" | jq -e '.metrics | length > 0' >/dev/null \
    || fail "legacy view metrics catalog empty" "$metrics_json" "non-empty .metrics" "$LOGDIR/legacy.log"
timestamps_json=$(curl -fsS "http://127.0.0.1:$PORT_LEGACY/api/v1/timestamps?source=127.0.0.1-18651")
echo "$timestamps_json" | jq -e '.timestamps | length > 0' >/dev/null \
    || fail "legacy view timestamps empty" "$timestamps_json" "non-empty .timestamps" "$LOGDIR/legacy.log"

echo "==> a legacy upload is converted and loaded"
up=$(curl -fsS -X POST --data-binary @"$LEGACY" \
    -H 'Content-Type: application/octet-stream' \
    -H 'x-rezolus-filename: old.parquet' \
    "http://127.0.0.1:$PORT_UPLOAD/api/v1/upload")
eq "legacy upload status"   "$(echo "$up" | jq -r .status)"        "success"     "$LOGDIR/upload.log"
eq "legacy upload filename" "$(echo "$up" | jq -r .data.filename)" "old.parquet" "$LOGDIR/upload.log"
mode=$(mode_at $PORT_UPLOAD)
eq "legacy upload loaded" "$(echo "$mode" | jq -r .loaded)" "true" "$LOGDIR/upload.log"

echo
echo "ALL VIEWER SMOKE TESTS PASSED"
