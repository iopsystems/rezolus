#!/usr/bin/env bash
# Measure the CPU time and peak RSS of `rezolus record` or `rezolus hindsight`
# over a fixed number of one-second passes of one running agent, alternating
# between builds. This is metriken-recorder's GO check 6 (metriken
# docs/journal/2026-10-12-metriken-recorder.md): CPU is utime+stime from
# /proc/<pid>/stat, peak RSS is VmHWM from /proc/<pid>/status, both polled
# once a second while the process runs; the last CPU reading and the largest
# VmHWM are kept.
#
# Usage:
#   scripts/recorder-cost.sh record|hindsight RUNS OUTDIR ARM=BINARY [ARM=BINARY ...]
#
# Each round runs every ARM once, in the order given, and there are RUNS
# rounds, so two arms alternate a, b, a, b, ... For an A/A pass give the same
# binary under two arm names. The agent must already be serving the stream
# at $AGENT (default http://127.0.0.1:4241). PASSES (default 300) sets the
# number of one-second passes.
#
# `record` runs `--url $AGENT --interval 1s --duration ${PASSES}s -o FILE`
# and exits by itself. `hindsight` runs with a lookback longer than the run
# and is stopped with SIGINT after PASSES seconds, which writes its dump.
#
# Each run prints one line on stdout:
#   RESULT tool=.. arm=.. round=.. exit=.. wall_s=.. cpu_s=.. utime_s=..
#          stime_s=.. vmhwm_kib=.. rusage_cpu_s=.. rusage_maxrss_kib=..
#          out_bytes=.. buffer_bytes=..
# cpu_s and vmhwm_kib are the check-6 figures. The last /proc poll can be up
# to a second before exit, so both can miss the finalize: cpu_s its CPU, and
# vmhwm_kib a peak in the final second (hindsight's dump at SIGINT).
# rusage_cpu_s and rusage_maxrss_kib come from wait4 (GNU time) and include
# it. out_bytes is record's output; hindsight writes its dump to a
# timestamped file, so it reports 0 there. The script first prints the
# version the agent at $AGENT reports on /status.
#
# SUMMARY lines count only runs that exited 0 and were polled at least once,
# and name how many did not (exit=nopoll for one that exited before its
# first poll).
# OUTDIR must not already hold a results.txt, so one summary never mixes
# runs of two invocations.
#
# Linux only. Needs GNU time at /usr/bin/time, bc, curl and procps (pgrep).

set -u

AGENT=${AGENT:-http://127.0.0.1:4241}
PASSES=${PASSES:-300}
TICK=$(getconf CLK_TCK)

if [ $# -lt 4 ]; then
    sed -n '2,39p' "$0" >&2
    exit 2
fi

tool=$1
runs=$2
outdir=$3
shift 3

case "$tool" in
record | hindsight) ;;
*)
    echo "unknown tool: $tool" >&2
    exit 2
    ;;
esac

[ -x /usr/bin/time ] || {
    echo "GNU time is needed at /usr/bin/time" >&2
    exit 2
}
for need in bc curl pgrep; do
    command -v "$need" >/dev/null || {
        echo "$need is needed" >&2
        exit 2
    }
done

if [ -e "$outdir/results.txt" ]; then
    echo "$outdir/results.txt exists; give an empty OUTDIR" >&2
    exit 2
fi
mkdir -p "$outdir"

version=$(curl -sf --max-time 5 "$AGENT/status" | grep -o '"version":"[^"]*"')
echo "AGENT $AGENT ${version:-no /status answer}"

# utime+stime in clock ticks, from fields 14 and 15 of /proc/<pid>/stat.
# Fields are counted after the last ')' since comm may hold spaces.
read_ticks() {
    local stat
    stat=$(cat "/proc/$1/stat" 2>/dev/null) || return 1
    stat=${stat##*) }
    # After "comm) " the state is field 3, so utime (14) is word 12.
    set -- $stat
    echo "${12} ${13}"
}

read_hwm() {
    awk '/^VmHWM:/ {print $2}' "/proc/$1/status" 2>/dev/null
}

# The child that /usr/bin/time forked.
child_of() {
    local parent=$1 pid i
    for i in $(seq 1 50); do
        pid=$(pgrep -P "$parent" | head -1)
        [ -n "$pid" ] && {
            echo "$pid"
            return 0
        }
        sleep 0.1
    done
    return 1
}

one_run() {
    local arm=$1 bin=$2 round=$3
    local dir="$outdir/$tool-$arm-$round"
    rm -rf "$dir"
    mkdir -p "$dir"

    local -a cmd
    if [ "$tool" = record ]; then
        cmd=("$bin" record --url "$AGENT" --interval 1s --duration "${PASSES}s" -o "$dir/out.dendro")
    else
        mkdir -p "$dir/buffer"
        cat >"$dir/hindsight.toml" <<EOF
[general]
interval = "1s"
duration = "$((PASSES * 2))s"
source = "${AGENT#http://}"
output = "$dir/out.dendro"
buffer_dir = "$dir/buffer"

[log]
level = "info"
EOF
        cmd=("$bin" hindsight "$dir/hindsight.toml")
    fi

    local start end
    start=$(date +%s.%N)
    /usr/bin/time -f '%e %U %S %M' -o "$dir/rusage" "${cmd[@]}" >"$dir/log" 2>&1 &
    local tpid=$!
    # Stop the child if this script is stopped mid-run: hindsight runs until
    # SIGINT, whatever its lookback.
    trap "pkill -INT -P $tpid; exit 130" INT TERM
    local pid
    pid=$(child_of "$tpid") || {
        echo "no child process for $arm round $round" >&2
        wait "$tpid"
        echo "RESULT tool=$tool arm=$arm round=$round exit=nochild" | tee -a "$outdir/results.txt"
        return 1
    }

    local ticks="" hwm=0 t h stopped=0 elapsed
    while kill -0 "$pid" 2>/dev/null; do
        t=$(read_ticks "$pid") && ticks=$t
        h=$(read_hwm "$pid")
        [ -n "$h" ] && [ "$h" -gt "$hwm" ] && hwm=$h
        if [ "$tool" = hindsight ] && [ "$stopped" = 0 ]; then
            elapsed=$(echo "$(date +%s.%N) - $start" | bc)
            if [ "$(echo "$elapsed >= $PASSES" | bc)" = 1 ]; then
                du -sb "$dir/buffer" | awk '{print $1}' >"$dir/buffer_bytes"
                kill -INT "$pid"
                stopped=1
            fi
        fi
        sleep 1
    done
    wait "$tpid"
    local rc=$?
    trap - INT TERM
    # A process that exited before its first poll has no /proc figures.
    [ "$rc" = 0 ] && [ -z "$ticks" ] && rc=nopoll
    end=$(date +%s.%N)

    local ut=0 st=0
    [ -n "$ticks" ] && read -r ut st <<<"$ticks"
    local cpu ru_wall ru_u ru_s ru_m
    cpu=$(echo "scale=2; ($ut + $st) / $TICK" | bc)
    read -r ru_wall ru_u ru_s ru_m < <(tail -1 "$dir/rusage")
    local out_bytes=0 buffer_bytes=0
    [ -e "$dir/out.dendro" ] && out_bytes=$(stat -c %s "$dir/out.dendro")
    [ -e "$dir/buffer_bytes" ] && buffer_bytes=$(cat "$dir/buffer_bytes")

    printf 'RESULT tool=%s arm=%s round=%s exit=%s wall_s=%.1f cpu_s=%s utime_s=%s stime_s=%s vmhwm_kib=%s rusage_cpu_s=%s rusage_maxrss_kib=%s out_bytes=%s buffer_bytes=%s\n' \
        "$tool" "$arm" "$round" "$rc" "$(echo "$end - $start" | bc)" "$cpu" \
        "$(echo "scale=2; $ut / $TICK" | bc)" "$(echo "scale=2; $st / $TICK" | bc)" \
        "$hwm" "$(echo "$ru_u + $ru_s" | bc)" "$ru_m" "$out_bytes" "$buffer_bytes" |
        tee -a "$outdir/results.txt"
}

for round in $(seq 1 "$runs"); do
    for spec in "$@"; do
        arm=${spec%%=*}
        bin=${spec#*=}
        one_run "$arm" "$bin" "$round"
    done
done

# Per arm: median and range of each figure over its runs.
summarize() {
    local key=$1
    awk -v tool="$tool" -v key="$key" '
        $1 == "RESULT" && index($0, "tool=" tool " ") {
            arm = ""; v = ""; rc = ""
            for (i = 2; i <= NF; i++) {
                split($i, kv, "=")
                if (kv[1] == "arm") arm = kv[2]
                if (kv[1] == "exit") rc = kv[2]
                if (kv[1] == key) v = kv[2]
            }
            if (rc == "0") print arm, v
            else print arm, "failed"
        }' "$outdir/results.txt" | sort -k1,1 -k2,2g |
        awk -v tool="$tool" -v key="$key" '
            $2 == "failed" { f[$1]++; next }
            { a[$1] = a[$1] " " $2; n[$1]++ }
            END {
                for (arm in f) if (!(arm in a)) printf "SUMMARY tool=%s arm=%s metric=%s runs=0 failed=%d\n", tool, arm, key, f[arm]
                for (arm in a) {
                    split(substr(a[arm], 2), v, " ")
                    k = n[arm]
                    med = (k % 2) ? v[(k + 1) / 2] : (v[k / 2] + v[k / 2 + 1]) / 2
                    printf "SUMMARY tool=%s arm=%s metric=%s runs=%d failed=%d median=%s min=%s max=%s\n", tool, arm, key, k, f[arm] + 0, med, v[1], v[k]
                }
            }'
}
summarize cpu_s
summarize rusage_cpu_s
summarize vmhwm_kib
summarize rusage_maxrss_kib
