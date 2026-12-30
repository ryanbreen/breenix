#!/bin/bash
BREENIX_HOST_ENTRY="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/$(basename "${BASH_SOURCE[0]}")"
BREENIX_HOST_ARGS=("$@")
# ARM64 production-profile boot negative control for #584/B1.
#
# This proves the production aarch64 profile shipped by
# scripts/parallels/build-efi.sh is not wedged by boot_tests-only futex oracle
# plumbing: the unarmed driver must time out its probe, init must resume, and
# sshd must start.
#
# Before building that profile, this gate runs each tests/*_structure.rs
# suite (docker/qemu/lib/gate-structure-preflight.sh) and fails if any is
# red. BREENIX_GATE_SKIP_STRUCTURE=1 skips that step loudly.

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
source "$SCRIPT_DIR/lib/run-inspector-import.sh" || :
BREENIX_RUNS_GATE_ARGV=("$0" "$@")
BREENIX_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# #826/R181: this gate's qemu-system-aarch64 boot(s) run behind the
# host-wide lock in lib/qemu-host-lock.sh, so at most one aarch64 QEMU is
# active on this host for the boot's duration.
# shellcheck source=lib/qemu-host-lock.sh
source "$SCRIPT_DIR/lib/qemu-host-lock.sh"
# #827: per-boot host-side facts (wall-clock window, host QEMU count and
# load average at start/kill, QEMU's own CPU time, the guest's last
# heartbeat, and which bound ended the boot) -- the same shape the strict
# gate now records, so a boot that ran out of its host-side wall-clock
# budget and a boot that genuinely wedged score identically no longer.
# shellcheck source=lib/gate-boot-facts.sh
source "$SCRIPT_DIR/lib/gate-boot-facts.sh"
# failure-trace-capture PR-5: on a non-PASS outcome, drains the guest's
# BXCAP capture (if one is open) before this gate's own kill line runs. This
# profile builds with no features (see the BXCAP_SELFTEST_COUNT assertion
# below, which requires that self-test edge stay ABSENT here), so a real
# capture on this gate is categorically `absent` today -- it becomes
# meaningful once PR-4 wires the panic/fault edges into the shipped kernel.
# shellcheck source=lib/gate-capture-drain.sh
source "$SCRIPT_DIR/lib/gate-capture-drain.sh"
# R191/PR-1 (gate-tooling round): runs each tests/*_structure.rs suite via
# scripts/run-structure-tests.sh's rustc --test path (not cargo test -- see
# that file's own header for why the kernel-swap hazard does not apply to
# it) before this gate's own production kernel build, further down.
# shellcheck source=lib/gate-structure-preflight.sh
source "$SCRIPT_DIR/lib/gate-structure-preflight.sh"

# #825: two concurrent runs of this gate (e.g. two worktrees on the same
# host) each hardcoded the identical /tmp/breenix_aarch64_prod_profile path,
# so one run's rm -rf/mkdir could delete and rewrite the serial another run
# was mid-boot writing to, and both booted from the same ext2-writable.img
# either could be rewriting. Defaulting to /tmp keeps a caller that leaves it unset
# byte-identical; a concurrent-lane launcher sets this to a per-worktree
# directory instead.
BREENIX_GATE_TMP="${BREENIX_GATE_TMP:-/tmp}"
# Must be absolute: a relative value would resolve against whatever
# directory happens to be current when it is read (the same F6 guard PR
# #801 gave the x86 gate scripts for #797).
case "$BREENIX_GATE_TMP" in
    /*) ;;
    *) echo "FAIL: BREENIX_GATE_TMP must be an absolute path, got: $BREENIX_GATE_TMP" >&2; exit 1 ;;
esac

# -110 is -ETIMEDOUT. Exactly one occurrence proves the unarmed kernel honoured
# the driver's probe timeout and that the seam-absent path actually executed.
PROD_SEAM_ABSENT_LITERAL='[FUTEX_HANDOFF_ORACLE_DRIVER:seam_absent:probe=-110]'
# This boot_tests-only kernel marker must be wholly absent from the unarmed run.
KERNEL_ORACLE_LITERAL='[FUTEX_HANDOFF_ORACLE:'
# These boot_tests-only scheduler strand markers must also be absent from the
# shipped production profile.
SCHED_STRAND_ORACLE_LITERAL='[SCHED_STRAND_ORACLE:'
STRAND_INJECT_ORACLE_LITERAL='[STRAND_INJECT_ORACLE:'
# #796's contention oracle is boot_tests-only for a reason that matters on this
# profile: it holds the process-manager lock on a peer CPU on purpose. This is
# the 4th boot_tests-only marker asserted absent here, and it is asserted for the
# same reason as the other 3: a count of 0 on the shipped profile is a reading,
# where a silent absence would be an assumption.
FCNTL_PM_ORACLE_LITERAL='[FCNTL_PM_CONTENTION_ORACLE:'
# #812's IRQ-hold oracle is boot_tests-only for the same reason: it holds the
# process-manager lock on a peer CPU with interrupts masked on purpose. This is
# the 5th boot_tests-only marker asserted absent here, and for the same reason
# as the other 4 -- a count of 0 on the shipped profile is a reading, where a
# silent absence would be an assumption.
IRQ_HOLD_ORACLE_LITERAL='[IRQ_HOLD_ORACLE:'
UDP_LOCK_ORACLE_LITERAL='[UDP_LOCK_ORACLE:'
UDP_PORTS_LOCK_ORACLE_LITERAL='[UDP_PORTS_LOCK_ORACLE:'
# #821's TTY input IRQ oracle is boot_tests-only for the same reason as the two
# above: it clears the console's foreground process group, parks a peer CPU on
# the process-manager lock and pushes bytes through the input IRQ entry on
# purpose. A count of 0 on the shipped profile is a reading, where a silent
# absence would be an assumption.
TTY_IRQ_PM_ORACLE_LITERAL='[TTY_IRQ_PM_ORACLE:'
# #822's oracle is boot_tests-only for the same reason: it parks a peer CPU
# on the console TTY's foreground_pgrp and pushes bytes through the input IRQ
# entry on purpose. A count of 0 on the shipped profile is a reading.
TTY_IRQ_FG_ORACLE_LITERAL='[TTY_IRQ_FG_ORACLE:'
# failure-trace-capture PR-2's ring-span self-check is boot_tests-only for the
# same reason as the oracles above -- it lives in
# kernel/src/tracing/providers/irq.rs behind `#[cfg(feature = "boot_tests")]`
# -- so this is the 6th boot_tests-only marker asserted absent here, and a
# count of 0 on the shipped profile is a reading, not an assumption.
RING_SPAN_LITERAL='[RING_SPAN:cpu='
# #766's wake-to-dispatch latency leg is boot_tests-only for the same reason as
# the oracles above: it makes 8 kernel threads CPU-bound on purpose. This is the
# 7th boot_tests-only marker asserted absent here, and a count of 0 on the
# shipped profile is a reading, not an assumption.
TIMER_WAKE_LATENCY_ORACLE_LITERAL='[TIMER_WAKE_LATENCY_ORACLE:'
# failure-trace-capture PR-3's BXCAP self-test edge is `capture_selftest`-only
# (kernel/Cargo.toml; the feature is NOT implied by boot_tests and no gate
# builds it), so this is the 7th test-only marker asserted absent here. Pinned
# on the `edge=SELFTEST` VALUE rather than on the `[BXCAP:` token: the emitter
# itself is not feature-gated, because PR-4 wires it to the panic and fault
# edges of the SHIPPED kernel. Asserting `[BXCAP:` absent would then be
# asserting the absence of a production fault, which is a different claim and
# one this gate's crash-marker checks already make properly. What is
# boot-profile-specific is the self-test edge, and that is what this counts.
BXCAP_SELFTEST_LITERAL='edge=SELFTEST'
# This proves init resumed after waiting for the self-limiting driver.
INIT_EXIT_LITERAL='[init] futex_handoff_oracle exited pid='
# This proves init's earlier oracle also completes on the unarmed profile.
BLOCK_EINTR_ORACLE_LITERAL='[BLOCK_EINTR_ORACLE:'
# This proves init's earlier oracle did not self-report a failure.
BLOCK_EINTR_ORACLE_FAIL_LITERAL='[BLOCK_EINTR_ORACLE:FAIL'
# #568: init's blocking-poll-on-connected-TCP oracle runs on this profile too --
# it is launched from init, not from a boot_tests-only seam -- so the production
# profile is where a lost poll wake would show up on a shipped kernel. Pinned as
# a pair: presence, then absence-of-FAIL.
POLL_TCP_ORACLE_LITERAL='[POLL_TCP_ORACLE:'
POLL_TCP_ORACLE_FAIL_LITERAL='[POLL_TCP_ORACLE:FAIL'
# #693: the kernel's own report from `sys_poll`. READY_LOST is the contradiction
# -- readiness published inside a blocking poll's window, still buffered, and
# not reported -- and TIMEOUT is the ordinary line the same function emits on
# each boot, pinned so that a dead reporting path cannot pass for a clean one.
POLL_TCP_READY_LOST_LITERAL='[POLL_TCP_READY_LOST]'
POLL_TCP_TIMEOUT_LITERAL='[POLL_TCP_TIMEOUT]'
# Green-program arc 4: the TTY evidence leg. /usr/libexec/breenix/tty_oracle is launched from
# init, not from a boot_tests-only seam, so the production profile is where the
# shipped kernel's PTY / line-discipline / termios surface is actually driven.
# Pinned as a pair, like the oracles above: presence, then absence-of-FAIL.
TTY_ORACLE_LITERAL='[TTY_ORACLE:COMPLETE:'
TTY_ORACLE_FAIL_LITERAL='[TTY_ORACLE:FAIL'
# This proves init progressed through to the production SSH service.
SSHD_LITERAL='sshd: listening'
# Any one of these literals means the production boot crashed or locked up.
# claim-lint:ok: 0 of 3 boots at this head match any of them --
# planning/green-program/aarch64-testing/serials/asid-ratchet/04-prod-boot1.txt
# and its 2 siblings
# #786 follow-on: the TTBR0 ASID census, emitted before userspace and at every
# process exit. `untagged` counts publishes into `saved_process_cr3`/`next_cr3`
# of a process root whose ASID field is not the userspace ASID -- the value the
# `.Lrestore_saved_ttbr` arm of `syscall_entry.S` would install verbatim, which
# is what put returns to EL0 on ASID 0 for five hours of `main`. Three
# assertions, not one: the line must be present, no line may report a non-zero
# `untagged`, and at least one line must report a non-zero `tagged`, because a
# census that counted no process-root publish at all would report `untagged=0`
# for the same reason a dead counter does.
# claim-lint:ok: this gate goes red on the raw-operand mutation with
# 12 of 14 census lines reporting untagged>0 --
# planning/green-program/aarch64-testing/serials/asid-ratchet/02-runtime-anti-vacuity-prod-gate.txt
ASID_CENSUS_PATTERN='\[TTBR0_ASID_CENSUS:untagged=[0-9]+:tagged=[0-9]+:kernel=[0-9]+:cleared=[0-9]+\]'
ASID_CENSUS_UNTAGGED_PATTERN='\[TTBR0_ASID_CENSUS:untagged=[1-9][0-9]*:'
ASID_CENSUS_PUBLISHED_PATTERN='\[TTBR0_ASID_CENSUS:untagged=[0-9]+:tagged=[1-9][0-9]*:'
# Slice 3d: the pinned-placement census. Three assertions rather than one, for
# the reason the ASID block above gives: the line must be present, no line may
# report a field above zero, and the one-shot first-hold marker must be absent
# -- the census is emitted on a period, so a hold after the last emission would
# otherwise be invisible while the marker fires whenever the first one happens.
# A census line is scored by comparing it against the all-zero literal rather
# than by matching each field, so a field added to the line later is gated on
# the day it appears rather than on the day someone remembers to widen a regex.
# claim-lint:ok: 3 of 3 strict boots and 3 of 3 production boots at this head
# read the all-zero literal, and the forced-hold leg reddens this gate --
# planning/green-program/aarch64-testing/serials/slice3d/01-strict-x3.txt,
# 02-prod-boot1.txt and its 2 siblings, 05-runtime-anti-vacuity-strict-gate.txt
PINNED_CENSUS_PATTERN='\[PINNED_HOME_CPU_UNAVAILABLE:count=[0-9]+:publish_discarded=[0-9]+:hold_pen_migrated=[0-9]+:delivered=[0-9]+:migration_refused=[0-9]+:stack_home_conflict=[0-9]+\]'
PINNED_CENSUS_ZERO_LITERAL='[PINNED_HOME_CPU_UNAVAILABLE:count=0:publish_discarded=0:hold_pen_migrated=0:delivered=0:migration_refused=0:stack_home_conflict=0]'
PINNED_FIRST_HOLD_LITERAL='[PINNED_HOME_CPU_UNAVAILABLE:first:'

# Slice 3e's pin-guard oracle is boot-tests scaffolding. The production kernel
# builds with no features at all, so the line must not be here -- its presence
# would mean a boot-tests-only probe reached a shipped kernel.
PIN_GUARD_ORACLE_LITERAL='[PIN_GUARD_ORACLE:'
CRASH_MARKERS_PATTERN='KERNEL PANIC|panic!|DATA_ABORT|INSTRUCTION_ABORT|Unhandled sync exception|soft lockup detected'

OUTPUT_DIR="$BREENIX_GATE_TMP/breenix_aarch64_prod_profile"
SERIAL_FILE="$OUTPUT_DIR/serial.txt"
QEMU_PID=""

# Scoring-only entry point, the same shape run-aarch64-boot-test-strict.sh has
# carried as BREENIX_STRICT_SCORE_ONLY. R157/ASID-01: without it the only thing
# a test could say about this gate's verdict rules was that the script CONTAINS
# some pattern strings, which stays true after every assertion using them is
# deleted. With it, the verdict block below is what runs -- unchanged, on the
# serial named here -- so deleting an assertion changes the exit status a test
# can read.
# claim-lint:ok: 3 of 3 assertions in this gate were deleted as a mutation and the test
# caught it; the leg is section 12 of planning/green-
# program/aarch64-testing/TTBR0-ASID-RATCHET-2026-09-05.md
#
# The boot is skipped, not the scoring: everything between here and the verdict
# is guarded on this variable being empty, and the verdict block itself is not
# guarded at all.
SCORE_ONLY_SERIAL="${BREENIX_PROD_SCORE_ONLY:-}"
if [ -n "$SCORE_ONLY_SERIAL" ]; then
    SERIAL_FILE="$SCORE_ONLY_SERIAL"
    if [ ! -f "$SERIAL_FILE" ]; then
        echo "FAIL: BREENIX_PROD_SCORE_ONLY names no readable serial: $SERIAL_FILE"
        exit 1
    fi
fi

marker_count() {
    local serial_file="$1"
    local literal="$2"
    if [ ! -f "$serial_file" ]; then
        echo 0
        return
    fi
    grep -F -c "$literal" "$serial_file" 2>/dev/null || true
}

pattern_count() {
    local serial_file="$1"
    local pattern="$2"
    if [ ! -f "$serial_file" ]; then
        echo 0
        return
    fi
    grep -aE -c "$pattern" "$serial_file" 2>/dev/null || true
}

# Census lines that differ from the zero literal. Scored by comparison rather
# than by a per-field pattern, so a field added to the line later is gated the
# day it appears rather than the day someone remembers to widen a regex.
# claim-lint:ok: 5 of 5 legs of
# both_aarch64_gates_fail_on_a_pinned_placement_refusal run this gate's own
# verdict code, and 2 of those 5 vary a census field
pinned_nonzero_count() {
    local serial_file="$1"
    if [ ! -f "$serial_file" ]; then
        echo 0
        return
    fi
    grep -aoE "$PINNED_CENSUS_PATTERN" "$serial_file" 2>/dev/null | grep -cvxF "$PINNED_CENSUS_ZERO_LITERAL" || true
}

crash_count() {
    local serial_file="$1"
    if [ ! -f "$serial_file" ]; then
        echo 0
        return
    fi
    grep -iE -c "$CRASH_MARKERS_PATTERN" "$serial_file" 2>/dev/null || true
}

print_observed_values() {
    local serial_file="$1"
    echo "Observed seam-absent marker count: $(marker_count "$serial_file" "$PROD_SEAM_ABSENT_LITERAL")"
    echo "Observed kernel oracle marker count: $(marker_count "$serial_file" "$KERNEL_ORACLE_LITERAL")"
    echo "Observed scheduler strand oracle marker count: $(marker_count "$serial_file" "$SCHED_STRAND_ORACLE_LITERAL")"
    echo "Observed strand injection oracle marker count: $(marker_count "$serial_file" "$STRAND_INJECT_ORACLE_LITERAL")"
    echo "Observed fcntl contention oracle marker count: $(marker_count "$serial_file" "$FCNTL_PM_ORACLE_LITERAL")"
    echo "Observed IRQ-hold oracle marker count: $(marker_count "$serial_file" "$IRQ_HOLD_ORACLE_LITERAL")"
    echo "Observed UDP-socket-lock oracle marker count: $(marker_count "$serial_file" "$UDP_LOCK_ORACLE_LITERAL")"
    echo "Observed UDP-ports-lock oracle marker count: $(marker_count "$serial_file" "$UDP_PORTS_LOCK_ORACLE_LITERAL")"
    echo "Observed TTY input IRQ oracle marker count: $(marker_count "$serial_file" "$TTY_IRQ_PM_ORACLE_LITERAL")"
    echo "Observed TTY foreground-pgrp oracle marker count: $(marker_count "$serial_file" "$TTY_IRQ_FG_ORACLE_LITERAL")"
    echo "Observed BXCAP self-test edge count: $(marker_count "$serial_file" "$BXCAP_SELFTEST_LITERAL")"
    echo "Observed init-resumed marker count: $(marker_count "$serial_file" "$INIT_EXIT_LITERAL")"
    echo "Observed block EINTR oracle marker count: $(marker_count "$serial_file" "$BLOCK_EINTR_ORACLE_LITERAL")"
    echo "Observed block EINTR oracle failure count: $(marker_count "$serial_file" "$BLOCK_EINTR_ORACLE_FAIL_LITERAL")"
    echo "Observed poll TCP oracle marker count: $(marker_count "$serial_file" "$POLL_TCP_ORACLE_LITERAL")"
    echo "Observed poll TCP oracle failure count: $(marker_count "$serial_file" "$POLL_TCP_ORACLE_FAIL_LITERAL")"
    echo "Observed kernel poll timeout report count: $(marker_count "$serial_file" "$POLL_TCP_TIMEOUT_LITERAL")"
    echo "Observed kernel lost-readiness report count: $(marker_count "$serial_file" "$POLL_TCP_READY_LOST_LITERAL")"
    echo "Observed TTY oracle marker count: $(marker_count "$serial_file" "$TTY_ORACLE_LITERAL")"
    echo "Observed TTY oracle failure count: $(marker_count "$serial_file" "$TTY_ORACLE_FAIL_LITERAL")"
    echo "Observed sshd marker count: $(marker_count "$serial_file" "$SSHD_LITERAL")"
    echo "Observed TTBR0 ASID census marker count: $(pattern_count "$serial_file" "$ASID_CENSUS_PATTERN")"
    echo "Observed TTBR0 ASID census untagged-publish line count: $(pattern_count "$serial_file" "$ASID_CENSUS_UNTAGGED_PATTERN")"
    echo "Observed pinned-placement census marker count: $(pattern_count "$serial_file" "$PINNED_CENSUS_PATTERN")"
    echo "Observed pinned-placement non-zero census line count: $(pinned_nonzero_count "$serial_file")"
    echo "Observed crash marker count: $(crash_count "$serial_file")"
    if [ -f "$serial_file" ]; then
        grep -iE "$CRASH_MARKERS_PATTERN" "$serial_file" 2>/dev/null || true
    fi
}

cleanup() {
    local status="$1"
    local timestamp
    local failure_dir

    trap - EXIT
    set +e
    if [ -n "$QEMU_PID" ]; then
        # failure-trace-capture PR-5: this branch is the ABNORMAL-abort kill
        # site -- it only fires when something ended the script (a
        # SIGTERM/SIGINT, or a set -e/ERR trip) DURING the boot-poll window,
        # before the main flow below ever reached its own explicit kill (that
        # kill clears QEMU_PID to "" right after it runs, so this branch
        # being taken at all means that kill did not run).
        # Reaching this branch IS the non-PASS outcome -- there is no
        # "confirmed pass" reading to skip draining for here, unlike the
        # main flow's own kill further down -- so this branch drains
        # unconditionally, the same
        # way run-x86-prod-profile-boot-test.sh's report_gate_failure does
        # for the identical shape.
        CAPTURE_LINES="$(gcd_drain_and_report "${SERIAL_FILE:-$OUTPUT_DIR/serial.txt}")"
        printf '%s\n' "$CAPTURE_LINES"
        kill "$QEMU_PID" 2>/dev/null || true
        wait "$QEMU_PID" 2>/dev/null || true
    fi
    # F1: this function ends in `exit "$status"` below, which terminates the
    # shell immediately -- when this cleanup runs because
    # qemu-host-lock.sh's own chained EXIT trap invoked it (a SIGTERM/SIGINT
    # delivered during the boot-poll window, or any set -e/ERR abort in that
    # same window, while the lock is held), the rest of that chained trap
    # string (`qemu_host_lock_release; _qhl_verdict_banner`) sits AFTER this
    # call in the composed trap and would not run. Releasing here,
    # immediately after the kill+wait above has confirmed QEMU_PID is gone,
    # closes that gap without racing a concurrent acquirer against a still-
    # dying QEMU: both calls are idempotent no-ops on the normal path, where
    # the outer script already released the lock at line ~334 before this
    # trap ever fires.
    qemu_host_lock_release
    _qhl_verdict_banner

    # #827: only when this run actually reached the launch line above --
    # PROD_HOST_MS_END is unset on a path that aborted before boot (a
    # kernel-build failure, a missing ext2 disk), where there is no boot to
    # report facts about, and it stays unset by construction if `set -e`
    # aborted from inside the poll loop's own body before this function's
    # own post-loop sampling ran.
    local facts_line=""
    if [ -n "${PROD_HOST_MS_END:-}" ]; then
        local guest_uptime_ms ended_by
        guest_uptime_ms="$(gbf_last_heartbeat_uptime_ms "$SERIAL_FILE")"
        # ended_by, from the same control flow the assertion chain above
        # already ran -- no new stop condition, no changed deadline:
        #   crash_marker   -- the crash-marker break fired
        #   scored_pass    -- either the sshd break fired and the full
        #                     assertion chain (unchanged, above) still
        #                     exits 0, OR neither break fired (the loop's
        #                     own kill -0 check ended the loop, or its 120
        #                     iterations ran out) but sshd's listening
        #                     line landed in the gap between this
        #                     function's pre-kill sampling calls and the
        #                     assertion chain that reads $status -- the
        #                     mirror of the scored_fail race below,
        #                     resolved the same way: $status, not the
        #                     loop's now-stale classification, wins -- the
        #                     case block right below checks $status -eq 0
        #                     before it falls through to
        #                     poll_exhausted/hard_timeout, so a $status
        #                     of 0 lands on scored_pass, matching the
        #                     PASS line the assertion chain already printed
        #   scored_fail    -- the sshd break fired, but a later assertion in
        #                     that chain rejected the boot anyway (status=1)
        #   hard_timeout   -- neither break fired, $status is not 0, and
        #                     QEMU was already dead when this point was
        #                     reached -- either the wrapping `timeout 120`
        #                     killed it, or the loop's own `! kill -0`
        #                     break already caught QEMU exiting on its own
        #                     (a crash that missed CRASH_MARKERS_PATTERN,
        #                     an OOM kill, a triple fault under -no-reboot
        #                     that also failed to print a recognized
        #                     marker) --
        #                     both leave QEMU dead here, so this label
        #                     covers both, not only the `timeout` wrapper
        #   poll_exhausted -- neither break fired, $status is not 0, and
        #                     the loop's own 120 iterations ran out with
        #                     QEMU still alive (this script's own kill
        #                     ends it)
        case "${PROD_ENDED_BY_LOOP:-}" in
            crash)
                ended_by="crash_marker"
                ;;
            early_pass)
                if [ "$status" -eq 0 ]; then
                    ended_by="scored_pass"
                else
                    ended_by="scored_fail"
                    # review finding
                    # aarch64-gates-drain-decision-uses-provisional-not-final-verdict,
                    # half (a): PROD_ENDED_BY_LOOP="early_pass" chose the
                    # 0-cost gcd_pass_report path (sshd had reached), but
                    # the assertion chain below it went on to reject the
                    # boot anyway -- a genuine scored_fail. QEMU is already
                    # dead here (the main flow's own kill, above, already
                    # ran before any of those assertions could run), so no
                    # further wait is useful, but the frozen
                    # file's ACTUAL capture state is real evidence for what
                    # is, by definition, a non-PASS outcome -- report it
                    # honestly instead of leaving the pass path's
                    # capture=n/a in place.
                    CAPTURE_LINES="$(gcd_classify_report "$SERIAL_FILE")"
                fi
                ;;
            *)
                if [ "$status" -eq 0 ]; then
                    ended_by="scored_pass"
                elif [ "${PROD_QEMU_STILL_ALIVE:-1}" = "1" ]; then
                    ended_by="poll_exhausted"
                else
                    ended_by="hard_timeout"
                fi
                ;;
        esac
        # PROD_DEADLINE_SERIAL's only job was SERIAL_FILE's rescore
        # above -- remove it so this boot's evidence directory keeps exactly
        # the files it did before this fix, not an extra snapshot a later
        # tool (tools/breenix-runs's importer) has no reason to expect.
        rm -f "${PROD_DEADLINE_SERIAL:-}"
        facts_line="$(gbf_emit_line 1 "$PROD_HOST_MS_START" "$PROD_HOST_MS_END" \
            "$PROD_QEMU_AT_START" "$PROD_LOAD_AT_START" \
            "$PROD_QEMU_AT_END" "$PROD_LOAD_AT_END" \
            "$PROD_QEMU_CPU_S" "$guest_uptime_ms" "$ended_by")"
        # Recorded into this boot's own evidence directory unconditionally --
        # not only on failure, so a passing boot's host-side reading is on
        # the record too. failure-trace-capture PR-5: CAPTURE_LINES rides
        # the same file, right below it -- capture=n/a on this profile's
        # normal PASS path (gcd_pass_report's own contract), the real
        # drained reading otherwise.
        {
            printf '%s\n' "$facts_line"
            printf '%s\n' "${CAPTURE_LINES:-}"
        } > "$OUTPUT_DIR/gate_boot_facts.txt" 2>/dev/null || true
        echo "$facts_line"
        printf '%s\n' "${CAPTURE_LINES:-}" | sed 's/^/  /'
    fi

    if [ "$status" -ne 0 ]; then
        timestamp=$(date -u +%Y%m%dT%H%M%SZ)
        failure_dir="$BREENIX_GATE_TMP/breenix_prod_profile_failures/$timestamp"
        while [ -e "$failure_dir" ]; do
            sleep 1
            timestamp=$(date -u +%Y%m%dT%H%M%SZ)
            failure_dir="$BREENIX_GATE_TMP/breenix_prod_profile_failures/$timestamp"
        done
        mkdir -p "$failure_dir"
        if [ -f "$SERIAL_FILE" ]; then
            cp "$SERIAL_FILE" "$failure_dir/serial.txt"
        else
            : > "$failure_dir/serial.txt"
        fi
        if [ -n "$facts_line" ]; then
            {
                printf '%s\n' "$facts_line"
                printf '%s\n' "${CAPTURE_LINES:-}"
            } > "$failure_dir/gate_boot_facts.txt"
        fi
        echo "Preserved failing serial: $failure_dir/serial.txt"
        print_observed_values "$failure_dir/serial.txt"
    fi
    local inspector_verdict=FAIL
    [ "$status" -ne 0 ] || inspector_verdict=PASS
    breenix_runs_import_nonfatal "$OUTPUT_DIR" aarch64 prod "$inspector_verdict" "$status" "${PROD_HOST_MS_START:-}" "${BREENIX_RUNS_GATE_ARGV[@]}" || :
    exit "$status"
}
if [ -z "$SCORE_ONLY_SERIAL" ]; then

# R191/PR-1: structure-suite + critical-path-census preflight, before any
# kernel build or QEMU state exists to interfere with (no OUTPUT_DIR, no
# QEMU_PID yet, so the cleanup trap below has no state to release on a
# rejection). BREENIX_GATE_SKIP_STRUCTURE=1 skips this loudly; see
# docker/qemu/lib/gate-structure-preflight.sh for both the rustc-vs-cargo
# reasoning and what each printed field means.
if ! gate_structure_preflight "$BREENIX_ROOT" "$BREENIX_GATE_TMP"; then
    echo "FAIL: structure-suite preflight failed -- see GATE_PREFLIGHT line above"
    exit 1
fi

trap 'cleanup $?' EXIT

rm -rf "$OUTPUT_DIR"
mkdir -p "$OUTPUT_DIR"
: > "$SERIAL_FILE"

REBUILD_USERSPACE=false
for arg in "$@"; do
    case "$arg" in
        --rebuild-userspace) REBUILD_USERSPACE=true ;;
        *)
            echo "FAIL: unknown argument: $arg"
            exit 1
            ;;
    esac
done

echo "Building the shipped ARM64 production kernel profile..."
# The absence of --features is the point: adding one would make this gate
# measure a different profile than the image scripts/parallels/build-efi.sh ships.
if ! (cd "$BREENIX_ROOT" && cargo build --release --target aarch64-breenix-kernel.json -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64); then
    echo "FAIL: production-profile kernel build failed"
    exit 1
fi

KERNEL="$BREENIX_ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64"
if [ ! -f "$KERNEL" ]; then
    echo "FAIL: production kernel missing at $KERNEL"
    exit 1
fi

# Durable #528 guard: the shipped kernel must remain on the soft-float target.
if ! "$BREENIX_ROOT/scripts/check-kernel-no-neon.sh" "$KERNEL"; then
    echo "FAIL: production kernel failed the no-NEON guard"
    exit 1
fi

# Failure-capture PR-7: no allocation reachable from the soft-lockup report,
# checked on THIS gate's own selected kernel rather than on whatever was built
# last. It runs before QEMU so a red guard costs no boot.
if ! "$BREENIX_ROOT/scripts/check-aarch64-lockup-no-alloc.sh" "$KERNEL"; then
    echo "FAIL: production kernel failed the soft-lockup allocation guard"
    exit 1
fi

EXT2_DISK="$BREENIX_ROOT/target/ext2-aarch64.img"
if $REBUILD_USERSPACE; then
    "$BREENIX_ROOT/userspace/programs/build.sh" --arch aarch64
    "$BREENIX_ROOT/scripts/create_ext2_disk.sh" --arch aarch64
elif [ ! -f "$EXT2_DISK" ]; then
    echo "FAIL: ext2 disk not found at $EXT2_DISK"
    echo "Re-run with --rebuild-userspace to build userspace and create it."
    exit 1
fi

if [ ! -f "$EXT2_DISK" ]; then
    echo "FAIL: ext2 disk was not created at $EXT2_DISK"
    exit 1
fi

EXT2_WRITABLE="$OUTPUT_DIR/ext2-writable.img"
cp "$(python3 "$BREENIX_ROOT/scripts/test_image.py" aarch64)" "$EXT2_WRITABLE"

echo "Booting the ARM64 production profile..."
qemu_host_lock_acquire
# #827: "start" is sampled here, right after the lock is held and right
# before QEMU is launched -- see gate-boot-facts.sh's own header for why.
# These are plain (non-local) assignments: cleanup(), which reads them, is
# a separate top-level function, not a nested scope of this block.
PROD_HOST_MS_START="$(gbf_host_ms_now)"
PROD_QEMU_AT_START="$(qemu_host_lock_count)"
PROD_LOAD_AT_START="$(gbf_load_1m)"
timeout 120 python3 "$BREENIX_ROOT/scripts/qemu-arm64.py" qemu-system-aarch64 \
    -M virt,gic-version=3 -cpu max -m 512 -smp 4 \
    -kernel "$KERNEL" \
    -display none -no-reboot \
    -device virtio-gpu-device \
    -device virtio-keyboard-device \
    -device virtio-tablet-device \
    -device virtio-blk-device,drive=ext2 \
    -drive if=none,id=ext2,format=raw,file="$EXT2_WRITABLE" \
    -device virtio-rng-device \
    -device virtio-net-device,netdev=net0 \
    -netdev user,id=net0 \
    -serial file:"$OUTPUT_DIR/serial.txt" &
QEMU_PID=$!

POLL=0
while [ "$POLL" -lt 120 ]; do
    if [ -f "$SERIAL_FILE" ]; then
        if grep -F -q "$SSHD_LITERAL" "$SERIAL_FILE" 2>/dev/null; then
            break
        fi
        if grep -qiE "$CRASH_MARKERS_PATTERN" "$SERIAL_FILE" 2>/dev/null; then
            break
        fi
    fi
    if ! kill -0 "$QEMU_PID" 2>/dev/null; then
        break
    fi
    POLL=$((POLL + 1))
    sleep 1
done

# #827: reclassifies which of the loop's own guarded breaks explains why
# polling stopped, using the SAME two content checks the loop above uses
# (sshd reached, a crash pattern present), evaluated once more against
# the file's state right as the loop exits. This is not a new stop
# condition -- the loop body above is unchanged -- it is a read taken
# immediately after the loop already stopped. "early_pass" is this gate's
# own primary target (sshd reached) but NOT the full verdict, since the
# assertion chain below still has to run; left empty when neither content
# check is true, which covers both "QEMU exited on its own" (the loop's
# own kill -0 break) and "the loop ran out its 120 iterations" -- the
# QEMU-aliveness check just below tells those two apart the same way the
# strict gate's poll_exhausted/hard_timeout split does.
PROD_ENDED_BY_LOOP=""
if [ -f "$SERIAL_FILE" ] && grep -F -q "$SSHD_LITERAL" "$SERIAL_FILE" 2>/dev/null; then
    PROD_ENDED_BY_LOOP="early_pass"
elif [ -f "$SERIAL_FILE" ] && grep -qiE "$CRASH_MARKERS_PATTERN" "$SERIAL_FILE" 2>/dev/null; then
    PROD_ENDED_BY_LOOP="crash"
fi
# failure-trace-capture PR-5's own forced-fail knob (unset by default, so an
# ordinary run is unaffected): forces the drain path below to run even on a
# boot that reached sshd, so a live boot can exercise it deterministically.
if [ -n "${BREENIX_PROD_FORCE_FAIL:-}" ]; then
    PROD_ENDED_BY_LOOP="forced_fail"
fi

# review finding
# aarch64-gates-drain-decision-uses-provisional-not-final-verdict: freeze a
# byte-for-byte copy of the serial file THE INSTANT the poll loop above
# stops, BEFORE the drain-or-pass decision right below runs -- that decision
# may trigger gcd_drain_and_report's own wait, which deliberately keeps QEMU
# alive up to BREENIX_GATE_DRAIN_SETTLE_MS + BREENIX_GATE_DRAIN_MAX_MS
# longer so it can finish writing an open capture, and that extra QEMU
# lifetime must not itself move which side of the poll loop's own deadline
# this boot lands on. gcd_drain_and_report below is called with this
# still-live $SERIAL_FILE (the snapshot is not yet in play), so the capture
# evidence it reports keeps benefiting from the extra wait; only once that
# call returns does $SERIAL_FILE get repointed at the frozen snapshot, right
# below, so the ~35 assertions further down that decide this boot's pass/fail
# verdict -- unchanged text, still reading "$SERIAL_FILE" -- read the
# snapshot rather than a file the drain step may have kept growing. Plain
# (non-local), like PROD_ENDED_BY_LOOP and CAPTURE_LINES, so cleanup() can
# also read it.
PROD_DEADLINE_SERIAL="$OUTPUT_DIR/serial.deadline.txt"
cp -f "$SERIAL_FILE" "$PROD_DEADLINE_SERIAL" 2>/dev/null || : > "$PROD_DEADLINE_SERIAL"

# failure-trace-capture PR-5: on any outcome that does not already read as a
# pass right here, drain the guest's BXCAP capture (if one is open) BEFORE
# this boot's kill line runs, further down -- deliberately placed before the
# "immediately before kill" sampling block that follows, for the same reason
# the strict gate's own drain call is placed there (see that gate's own
# comment). Plain (non-local) so cleanup(), a separate top-level function,
# can read it below.
if [ "$PROD_ENDED_BY_LOOP" = "early_pass" ]; then
    CAPTURE_LINES="$(gcd_pass_report)"
else
    CAPTURE_LINES="$(gcd_drain_and_report "$SERIAL_FILE")"
fi

# Repoint $SERIAL_FILE at the deadline snapshot now that the drain-or-pass
# decision above (the only thing that still needed the live file) has run --
# see the review-finding comment above PROD_DEADLINE_SERIAL's own creation.
SERIAL_FILE="$PROD_DEADLINE_SERIAL"

# #827: sampled together, immediately before this boot's own kill -- ps
# has no output for a PID already gone, so qemu_cpu_seconds and the
# aliveness check below must both run before the kill line, not after.
PROD_HOST_MS_END="$(gbf_host_ms_now)"
PROD_QEMU_AT_END="$(qemu_host_lock_count)"
PROD_LOAD_AT_END="$(gbf_load_1m)"
# #827: $QEMU_PID is `timeout`'s own pid (see gate-boot-facts.sh's own
# header for why); resolve to the actual qemu-system-aarch64 child
# before reading its CPU time.
PROD_QEMU_ACTUAL_PID="$(gbf_resolve_qemu_pid "$QEMU_PID")"
PROD_QEMU_CPU_S="$(gbf_qemu_cpu_seconds "$PROD_QEMU_ACTUAL_PID")"
PROD_QEMU_STILL_ALIVE=1
kill -0 "$QEMU_PID" 2>/dev/null || PROD_QEMU_STILL_ALIVE=0

kill "$QEMU_PID" 2>/dev/null || true
wait "$QEMU_PID" 2>/dev/null || true
QEMU_PID=""
qemu_host_lock_release
fi

# review finding
# aarch64-gates-drain-decision-uses-provisional-not-final-verdict: the
# live-boot branch above repoints $SERIAL_FILE at the deadline snapshot;
# that branch is the body of the top-level `if [ -z "$SCORE_ONLY_SERIAL" ]`
# guard starting near line 424, and a BREENIX_PROD_SCORE_ONLY replay takes
# the earlier, separate `if [ -n "$SCORE_ONLY_SERIAL" ]` branch instead (no
# live boot, no drain, no snapshot involved), so $SERIAL_FILE
# here is still exactly $SCORE_ONLY_SERIAL, unaffected, exactly as before
# this fix.
PROD_SEAM_ABSENT_COUNT=$(marker_count "$SERIAL_FILE" "$PROD_SEAM_ABSENT_LITERAL")
KERNEL_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$KERNEL_ORACLE_LITERAL")
SCHED_STRAND_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$SCHED_STRAND_ORACLE_LITERAL")
STRAND_INJECT_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$STRAND_INJECT_ORACLE_LITERAL")
FCNTL_PM_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$FCNTL_PM_ORACLE_LITERAL")
IRQ_HOLD_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$IRQ_HOLD_ORACLE_LITERAL")
UDP_LOCK_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$UDP_LOCK_ORACLE_LITERAL")
UDP_PORTS_LOCK_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$UDP_PORTS_LOCK_ORACLE_LITERAL")
TTY_IRQ_PM_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$TTY_IRQ_PM_ORACLE_LITERAL")
TTY_IRQ_FG_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$TTY_IRQ_FG_ORACLE_LITERAL")
RING_SPAN_COUNT=$(marker_count "$SERIAL_FILE" "$RING_SPAN_LITERAL")
TIMER_WAKE_LATENCY_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$TIMER_WAKE_LATENCY_ORACLE_LITERAL")
BXCAP_SELFTEST_COUNT=$(marker_count "$SERIAL_FILE" "$BXCAP_SELFTEST_LITERAL")
INIT_EXIT_COUNT=$(marker_count "$SERIAL_FILE" "$INIT_EXIT_LITERAL")
BLOCK_EINTR_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$BLOCK_EINTR_ORACLE_LITERAL")
BLOCK_EINTR_ORACLE_FAIL_COUNT=$(marker_count "$SERIAL_FILE" "$BLOCK_EINTR_ORACLE_FAIL_LITERAL")
POLL_TCP_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$POLL_TCP_ORACLE_LITERAL")
POLL_TCP_ORACLE_FAIL_COUNT=$(marker_count "$SERIAL_FILE" "$POLL_TCP_ORACLE_FAIL_LITERAL")
POLL_TCP_READY_LOST_COUNT=$(marker_count "$SERIAL_FILE" "$POLL_TCP_READY_LOST_LITERAL")
POLL_TCP_TIMEOUT_COUNT=$(marker_count "$SERIAL_FILE" "$POLL_TCP_TIMEOUT_LITERAL")
TTY_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$TTY_ORACLE_LITERAL")
TTY_ORACLE_FAIL_COUNT=$(marker_count "$SERIAL_FILE" "$TTY_ORACLE_FAIL_LITERAL")
SSHD_COUNT=$(marker_count "$SERIAL_FILE" "$SSHD_LITERAL")
ASID_CENSUS_COUNT=$(pattern_count "$SERIAL_FILE" "$ASID_CENSUS_PATTERN")
ASID_CENSUS_UNTAGGED_COUNT=$(pattern_count "$SERIAL_FILE" "$ASID_CENSUS_UNTAGGED_PATTERN")
ASID_CENSUS_PUBLISHED_COUNT=$(pattern_count "$SERIAL_FILE" "$ASID_CENSUS_PUBLISHED_PATTERN")
PINNED_CENSUS_COUNT=$(pattern_count "$SERIAL_FILE" "$PINNED_CENSUS_PATTERN")
PINNED_CENSUS_NONZERO_COUNT=$(pinned_nonzero_count "$SERIAL_FILE")
PINNED_FIRST_HOLD_COUNT=$(marker_count "$SERIAL_FILE" "$PINNED_FIRST_HOLD_LITERAL")
PIN_GUARD_ORACLE_COUNT=$(marker_count "$SERIAL_FILE" "$PIN_GUARD_ORACLE_LITERAL")
CRASH_COUNT=$(crash_count "$SERIAL_FILE")

if grep -qF '[BOOT_TESTS:FAIL' "$SERIAL_FILE" 2>/dev/null; then
    BOOT_TEST_FAIL_LINE=$(grep -ahoE '\[TEST:[^]]*:FAIL:[^]]*\]' \
        "$SERIAL_FILE" 2>/dev/null | head -1 || true)
    echo "FAIL: boot test failure: ${BOOT_TEST_FAIL_LINE:-[TEST:<missing>:FAIL:<missing>]}"
    exit 1
fi

python3 "$BREENIX_ROOT/scripts/score-input-inject-negative-control.py" "$SERIAL_FILE"

[ "$PROD_SEAM_ABSENT_COUNT" -eq 1 ] || {
    echo "FAIL: seam-absent timeout marker count must be exactly one"
    exit 1
}
[ "$KERNEL_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only kernel oracle marker was present"
    exit 1
}
[ "$SCHED_STRAND_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only scheduler strand oracle marker was present"
    exit 1
}
[ "$STRAND_INJECT_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only strand injection oracle marker was present"
    exit 1
}
[ "$FCNTL_PM_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only fcntl contention oracle marker was present"
    exit 1
}
[ "$IRQ_HOLD_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only IRQ-hold oracle marker was present"
    exit 1
}
[ "$UDP_LOCK_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only UDP-socket-lock oracle marker was present"
    exit 1
}
[ "$UDP_PORTS_LOCK_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only UDP-ports-lock oracle marker was present"
    exit 1
}
[ "$TTY_IRQ_PM_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only TTY input IRQ oracle marker was present"
    exit 1
}
[ "$TTY_IRQ_FG_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only TTY foreground-pgrp oracle marker was present"
    exit 1
}
[ "$RING_SPAN_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only ring-span self-check marker was present"
    exit 1
}
[ "$TIMER_WAKE_LATENCY_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: boot_tests-only timer wake latency oracle marker was present"
    exit 1
}
[ "$BXCAP_SELFTEST_COUNT" -eq 0 ] || {
    echo "FAIL: capture_selftest-only BXCAP self-test edge was present"
    exit 1
}
[ "$INIT_EXIT_COUNT" -ge 1 ] || {
    echo "FAIL: init never resumed past futex_handoff_oracle"
    exit 1
}
[ "$BLOCK_EINTR_ORACLE_COUNT" -ge 1 ] || {
    echo "FAIL: Block EINTR oracle marker missing"
    exit 1
}
[ "$BLOCK_EINTR_ORACLE_FAIL_COUNT" -eq 0 ] || {
    echo "FAIL: Block EINTR oracle reported failure"
    exit 1
}
[ "$POLL_TCP_ORACLE_COUNT" -ge 1 ] || {
    echo "FAIL: Poll TCP oracle marker missing"
    exit 1
}
[ "$POLL_TCP_ORACLE_FAIL_COUNT" -eq 0 ] || {
    echo "FAIL: Poll TCP oracle reported failure: $(grep -aF "$POLL_TCP_ORACLE_FAIL_LITERAL" "$SERIAL_FILE" | tail -1)"
    exit 1
}
[ "$POLL_TCP_TIMEOUT_COUNT" -ge 1 ] || {
    echo "FAIL: Kernel poll timeout report (#693) never emitted"
    exit 1
}
[ "$POLL_TCP_READY_LOST_COUNT" -eq 0 ] || {
    echo "FAIL: Kernel reported a lost TCP readiness publication (#693): $(grep -aF "$POLL_TCP_READY_LOST_LITERAL" "$SERIAL_FILE" | tail -1)"
    exit 1
}
[ "$TTY_ORACLE_COUNT" -ge 1 ] || {
    echo "FAIL: TTY oracle marker missing - the shipped profile drove no TTY traffic"
    exit 1
}
[ "$TTY_ORACLE_FAIL_COUNT" -eq 0 ] || {
    echo "FAIL: TTY oracle reported failure: $(grep -aF "$TTY_ORACLE_FAIL_LITERAL" "$SERIAL_FILE" | tail -1)"
    exit 1
}
[ "$SSHD_COUNT" -ge 1 ] || {
    echo "FAIL: sshd never reached its listening state"
    exit 1
}
[ "$ASID_CENSUS_COUNT" -ge 1 ] || {
    echo "FAIL: TTBR0 ASID census marker missing"
    exit 1
}
[ "$ASID_CENSUS_UNTAGGED_COUNT" -eq 0 ] || {
    echo "FAIL: TTBR0 ASID census reported an untagged process-root publish: $(grep -aoE "$ASID_CENSUS_PATTERN" "$SERIAL_FILE" | grep -E ':untagged=[1-9]' | tail -1)"
    exit 1
}
[ "$ASID_CENSUS_PUBLISHED_COUNT" -ge 1 ] || {
    echo "FAIL: TTBR0 ASID census never counted a process-root publish, so untagged=0 says nothing"
    exit 1
}
[ "$PINNED_CENSUS_COUNT" -ge 1 ] || {
    echo "FAIL: pinned-placement census marker missing"
    exit 1
}
[ "$PINNED_CENSUS_NONZERO_COUNT" -eq 0 ] || {
    echo "FAIL: pinned-placement census reported a field above zero: $(grep -aoE "$PINNED_CENSUS_PATTERN" "$SERIAL_FILE" | grep -vxF "$PINNED_CENSUS_ZERO_LITERAL" | tail -1)"
    exit 1
}
[ "$PINNED_FIRST_HOLD_COUNT" -eq 0 ] || {
    echo "FAIL: a pinned worker's wake was held for want of a dispatching home CPU: $(grep -aF -m1 "$PINNED_FIRST_HOLD_LITERAL" "$SERIAL_FILE")"
    exit 1
}
[ "$PIN_GUARD_ORACLE_COUNT" -eq 0 ] || {
    echo "FAIL: the boot-tests-only pin-guard oracle ran in the production profile: $(grep -aF -m1 "$PIN_GUARD_ORACLE_LITERAL" "$SERIAL_FILE")"
    exit 1
}
[ "$CRASH_COUNT" -eq 0 ] || {
    echo "FAIL: crash marker detected"
    exit 1
}

echo "PASS: production profile reached sshd with the futex oracle seam absent"
echo "Observed: $(grep -F -m 1 "$PROD_SEAM_ABSENT_LITERAL" "$SERIAL_FILE")"
echo "Observed: $(grep -F -m 1 "$INIT_EXIT_LITERAL" "$SERIAL_FILE")"
echo "Observed: $(grep -F -m 1 "$SSHD_LITERAL" "$SERIAL_FILE")"
echo "Observed kernel oracle marker count: $KERNEL_ORACLE_COUNT"
echo "Observed fcntl contention oracle marker count: $FCNTL_PM_ORACLE_COUNT"
echo "Observed IRQ-hold oracle marker count: $IRQ_HOLD_ORACLE_COUNT"
echo "Observed UDP-socket-lock oracle marker count: $UDP_LOCK_ORACLE_COUNT"
echo "Observed UDP-ports-lock oracle marker count: $UDP_PORTS_LOCK_ORACLE_COUNT"
echo "Observed TTY input IRQ oracle marker count: $TTY_IRQ_PM_ORACLE_COUNT"
echo "Observed TTY foreground-pgrp oracle marker count: $TTY_IRQ_FG_ORACLE_COUNT"
echo "Observed ring-span self-check marker count: $RING_SPAN_COUNT"
echo "Observed timer wake latency oracle marker count: $TIMER_WAKE_LATENCY_ORACLE_COUNT"
echo "Observed BXCAP self-test edge count: $BXCAP_SELFTEST_COUNT"
echo "Observed block EINTR oracle marker count: $BLOCK_EINTR_ORACLE_COUNT"
echo "Observed block EINTR oracle failure count: $BLOCK_EINTR_ORACLE_FAIL_COUNT"
echo "Observed poll TCP oracle marker count: $POLL_TCP_ORACLE_COUNT"
echo "Observed poll TCP oracle failure count: $POLL_TCP_ORACLE_FAIL_COUNT"
echo "Observed kernel poll timeout report count: $POLL_TCP_TIMEOUT_COUNT"
echo "Observed kernel lost-readiness report count: $POLL_TCP_READY_LOST_COUNT"
echo "Observed TTY oracle marker count: $TTY_ORACLE_COUNT"
echo "Observed TTY oracle failure count: $TTY_ORACLE_FAIL_COUNT"
echo "Observed TTBR0 ASID census marker count: $ASID_CENSUS_COUNT"
echo "Observed TTBR0 ASID census untagged-publish line count: $ASID_CENSUS_UNTAGGED_COUNT"
echo "Observed: $(grep -aoE "$ASID_CENSUS_PATTERN" "$SERIAL_FILE" | tail -1)"
echo "Observed pinned-placement census marker count: $PINNED_CENSUS_COUNT"
echo "Observed pinned-placement non-zero census line count: $PINNED_CENSUS_NONZERO_COUNT"
echo "Observed pin-guard oracle line count (must be 0 in this profile): $PIN_GUARD_ORACLE_COUNT"
echo "Observed: $(grep -aoE "$PINNED_CENSUS_PATTERN" "$SERIAL_FILE" | tail -1)"
echo "Observed crash marker count: $CRASH_COUNT"
cleanup 0
