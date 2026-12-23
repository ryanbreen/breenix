#!/bin/bash
# Structure-suite preflight for the boot gates and scripts/run-structure-tests.sh.
#
# It runs public_tree_structure and the tests/*_structure.rs suites that read a file the checkout
# changes from its merge base with origin/main: those whose source names the file, or quotes a
# directory above it, alone or as the start of a format string ("kernel/src/{entry}"). A checkout
# without that base runs every suite.
#
# Suites compile with scripts/run-structure-tests.sh, not `cargo test`, which would replace the
# kernel binary under target/ that a gate has just built. Logs and suite binaries go in a private
# directory under the caller's temporary directory and stay there for inspection.
#
# BREENIX_STRUCTURE_SUITE_TIMEOUT_SECS: per-suite budget, default 300 seconds
# (#890 P-2). Both jobs and timeout accept 1..999999 with the first digit in 1..9.
#
# BREENIX_STRUCTURE_JOBS: positive worker count; unset defaults to the host
# CPU count (nproc, then sysctl hw.ncpu, then 1), capped at 8. Set to 1
# to compile and run suites sequentially in sorted-stem order. Each worker
# keeps its own log; the final verdict follows worker completion.
#
# BREENIX_GATE_SKIP_STRUCTURE=1 skips the suites and says so.
#
# gate_structure_preflight <repo_root> <gate_tmp> prints one [GATE_PREFLIGHT:...] line and returns
# 0, or 1 when a suite failed or none was found; the caller decides what to do with it.
# critical_path_lines and pinned are printed for a reader and are not a verdict: the census itself
# is tests/critical_path_logging_census_structure.rs.

# Lexical bound avoids arithmetic on oversized inputs (#890 P-12a).
_gsp_valid_positive_int() {
    local value="$1"
    case "$value" in
        ''|*[!0-9]*|0*) return 1 ;;
    esac
    [ "${#value}" -le 6 ]
}

# Reduce the suite list on stdin to those that read a changed file, plus public_tree_structure.
_gsp_select() {
    local repo_root="$1" log_dir="$2" base path
    if ! base="$(git -C "$repo_root" merge-base HEAD origin/main 2>/dev/null)"; then
        cat
        return
    fi
    {
        git -C "$repo_root" diff --name-only "$base"
        git -C "$repo_root" ls-files --others --exclude-standard
    } >"$log_dir/changed"
    while IFS= read -r path; do
        printf '%s\n' "$path"
        while [[ "$path" == */* ]]; do
            path="${path%/*}"
            # "dir/{ is a format string: the suite lists its files relative to dir.
            printf '"%s"\n"%s/"\n"/%s"\n"/%s/"\n"%s/{\n' "$path" "$path" "$path" "$path" "$path"
        done
    done <"$log_dir/changed" | sort -u >"$log_dir/patterns"
    while IFS= read -r path; do
        if [ "$path" = public_tree_structure ] || grep -qxF "tests/$path.rs" "$log_dir/changed" ||
            grep -qF -f "$log_dir/patterns" "$repo_root/tests/$path.rs"; then
            printf '%s\n' "$path"
        fi
    done
}

gate_structure_preflight() {
    local repo_root="$1"
    local gate_tmp="${2:-/tmp}"

    if [ -n "${BREENIX_GATE_SKIP_STRUCTURE:-}" ]; then
        echo "[GATE_PREFLIGHT:skipped=1:reason=BREENIX_GATE_SKIP_STRUCTURE set]"
        return 0
    fi

    local runner="$repo_root/scripts/run-structure-tests.sh"
    if [ ! -f "$runner" ]; then
        echo "[GATE_PREFLIGHT:skipped=1:reason=scripts/run-structure-tests.sh not found at $runner]"
        return 0
    fi
    if ! command -v rustc >/dev/null 2>&1; then
        echo "[GATE_PREFLIGHT:skipped=1:reason=rustc not found on PATH -- cannot compile tests/*_structure.rs]"
        return 0
    fi

    local tests_dir="$repo_root/tests"
    # #890 P-1: private logs and runner binaries for concurrent invocations.
    mkdir -p "$gate_tmp" 2>/dev/null || true
    local log_dir
    log_dir="$(mktemp -d "$gate_tmp/breenix_gate_structure_preflight.XXXXXX" 2>/dev/null)" || {
        echo "GATE_PREFLIGHT: FAIL (could not create a private preflight directory under $gate_tmp)" >&2
        return 1
    }

    # Export a canonical TMPDIR: trailing separators and macOS /var aliases
    # must not give nested runners different names for the same directory.
    log_dir="$(cd "$log_dir" && pwd -P)" || return 1

    # BSD and GNU xargs both support -P; /bin/bash on macOS is still 3.2.
    # Pass paths through the environment instead of interpolating shell code.
    local jobs="${BREENIX_STRUCTURE_JOBS-}"
    if [ -z "${BREENIX_STRUCTURE_JOBS+x}" ]; then
        jobs="$(nproc 2>/dev/null || sysctl -n hw.ncpu 2>/dev/null || echo 1)"
        [ "$jobs" -le 8 ] || jobs=8
    fi
    if ! _gsp_valid_positive_int "$jobs"; then
        echo "GATE_PREFLIGHT: invalid BREENIX_STRUCTURE_JOBS (expected a positive integer no greater than 999999): $jobs" >&2
        return 1
    fi

    # #890 P-2: bound compilation and execution of each suite.
    local suite_timeout="${BREENIX_STRUCTURE_SUITE_TIMEOUT_SECS:-300}"
    if ! _gsp_valid_positive_int "$suite_timeout"; then
        echo "GATE_PREFLIGHT: invalid BREENIX_STRUCTURE_SUITE_TIMEOUT_SECS (expected a positive integer number of seconds, no greater than 999999): $suite_timeout" >&2
        return 1
    fi

    local stems_file="$log_dir/stems"
    (cd "$tests_dir" 2>/dev/null && find . -maxdepth 1 -type f -name '*_structure.rs' -print 2>/dev/null | sed 's|^\./||; s/\.rs$//' | sort) | _gsp_select "$repo_root" "$log_dir" >"$stems_file" || true
    if [ -s "$stems_file" ]; then
        (
            export GSP_RUNNER="$runner" GSP_LOG_DIR="$log_dir" GSP_TIMEOUT="$suite_timeout" TMPDIR="$log_dir"
            tr '\n' '\0' <"$stems_file" | xargs -0 -n 1 -P "$jobs" /bin/bash -c '
                stem="$1"
                budget="$GSP_TIMEOUT"
                for attempt in 1 2; do
                    start=$SECONDS
                    rc=0
                    timeout "$budget" bash "$GSP_RUNNER" "$stem" >"$GSP_LOG_DIR/$stem.attempt-$attempt.log" 2>&1 || rc=$?
                    wall=$((SECONDS - start))
                    cat "$GSP_LOG_DIR/$stem.attempt-$attempt.log" >>"$GSP_LOG_DIR/$stem.log"
                    echo "[GATE_SUITE:stem=$stem:attempt=$attempt:timeout_s=$budget:wall_s=$wall:exit=$rc]" >>"$GSP_LOG_DIR/$stem.metrics"
                    if [ "$rc" -eq 124 ]; then
                        load=$(uptime)
                        echo "[GATE_SUITE_TIMEOUT:stem=$stem:wall_s=$wall:host_load=$load]" >>"$GSP_LOG_DIR/$stem.metrics"
                        if [ "$attempt" -eq 1 ]; then
                            budget=$((budget * 2))
                            continue
                        fi
                    fi
                    break
                done
                echo "$rc" >"$GSP_LOG_DIR/$stem.status"
            ' _
        ) || true
    fi

    # After xargs finishes, aggregate in discovery order, including
    # missing status files as red if a worker could not finish.
    local total=0
    local green=0
    local red_stems=""
    local stem
    while IFS= read -r stem; do
        [ -n "$stem" ] || continue
        cat "$log_dir/$stem.metrics" 2>/dev/null || true
        total=$((total + 1))
        if [ "$(cat "$log_dir/$stem.status" 2>/dev/null)" = 0 ]; then
            green=$((green + 1))
        else
            red_stems="$red_stems $stem"
        fi
    done <"$stems_file"

    local critical_path_lines=0
    local checker="$repo_root/scripts/check-critical-path-violations.sh"
    if [ -f "$checker" ]; then
        critical_path_lines="$(bash "$checker" >"$log_dir/check-critical-path-violations.log" 2>&1; wc -l <"$log_dir/check-critical-path-violations.log" | tr -d ' ')"
    fi

    local pinned=""
    local census_file="$tests_dir/critical_path_logging_census_structure.rs"
    if [ -f "$census_file" ]; then
        pinned="$(sed -nE 's/^const CRITICAL_PATH_LOG_TOTAL: usize = ([0-9]+);$/\1/p' "$census_file")"
    fi

    echo "[GATE_PREFLIGHT:structure_suites=$green/$total:critical_path_lines=$critical_path_lines:pinned=${pinned:-0}]"

    if [ "$total" -eq 0 ]; then
        echo "GATE_PREFLIGHT: FAIL (found no tests/*_structure.rs suite to run under $tests_dir)" >&2
        return 1
    fi
    if [ "$green" -ne "$total" ]; then
        echo "GATE_PREFLIGHT: FAIL ($((total - green)) of $total structure suite(s) red:$red_stems -- per-suite logs under $log_dir)" >&2
        return 1
    fi
    return 0
}
