#!/usr/bin/env bash
# Run the simulator's calibration gate on a quiet host: wait for the 1-minute
# load average to fall below QUIET (default 8), run full and quick, and accept
# the run only if the load stayed below LIMIT (default 12) at its end.
# Up to TRIES runs (default 4). Writes OUT/full.json, OUT/full.txt and
# OUT/gate.log; prints the accepted run's timings.
#
#   tools/breenfs-sim/quiet-gate.sh WORKTREE OUT
set -uo pipefail
W="$1"; OUT="$2"; QUIET="${QUIET:-8}"; LIMIT="${LIMIT:-12}"; TRIES="${TRIES:-4}"
mkdir -p "$OUT"
load1() { sysctl -n vm.loadavg | awk '{print $2}'; }
below() { awk -v a="$1" -v b="$2" 'BEGIN { exit !(a < b) }'; }
for try in $(seq 1 "$TRIES"); do
    waited=0
    until below "$(load1)" "$QUIET"; do
        sleep 20; waited=$((waited + 20))
        if [ "$waited" -ge 1800 ]; then echo "try $try: load stayed >= $QUIET for 30 min" >> "$OUT/gate.log"; break; fi
    done
    before=$(load1)
    s=$(date +%s)
    "$W/scripts/breenfs-sim.sh" full --json "$OUT/full-$try.json" > "$OUT/full-$try.txt" 2>&1
    full=$(( $(date +%s) - s ))
    s=$(date +%s)
    "$W/scripts/breenfs-sim.sh" quick > "$OUT/quick-$try.txt" 2>&1
    quick=$(( $(date +%s) - s ))
    after=$(load1)
    echo "try $try: load $before -> $after, full ${full}s, quick ${quick}s" >> "$OUT/gate.log"
    if below "$after" "$LIMIT"; then
        cp "$OUT/full-$try.json" "$OUT/full.json"; cp "$OUT/full-$try.txt" "$OUT/full.txt"
        echo "accepted try $try full_secs=$full quick_secs=$quick" | tee -a "$OUT/gate.log"
        exit 0
    fi
done
echo "no quiet run in $TRIES tries" | tee -a "$OUT/gate.log"
exit 1
