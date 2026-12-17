#!/usr/bin/env bash
# Build and run the ArceOS QEMU RV32 three-task priority scheduling demo.
#
# FIFO spawn gate: with no timer IRQ, a higher-priority child must run before
# the creator's first observation after spawn; an equal-priority child must not.
# Set RV32_NOHZ_PROBE=1 to also check absolute idle wakes and their latency.
#
# Ticket-15 gate: three FIFO workers (priority 10/5/1) must run high -> mid ->
# low, high and mid must preempt the busy low worker, and every task must
# report its run count, wall time and wake latency before QEMU_RV32_SCHED_OK.
#
# Round-robin gate: two equal-priority RR peers must each own at least two
# non-adjacent slices, which is what a tick-driven quantum rotation looks like.
# FIFO peers at the same priority own one slice each and fail this check.
#
# Usage: ./scripts/riscv32/check-qemu-rv32-sched-app.sh
# Requires: the repository Rust nightly toolchain with the riscv32 target and
# qemu-system-riscv32 on PATH.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT
log="$tmp_dir/output.log"

nohz_probe=${RV32_NOHZ_PROBE:-0}
features=${FEATURES:-}
case $nohz_probe in
    0) ;;
    1) features="${features:+$features,}nohz-probe" ;;
    *) echo 'RV32_NOHZ_PROBE must be 0 or 1' >&2; exit 1 ;;
esac

# xtask builds both the host tool and the image before launching QEMU. Time only QEMU.
cat > "$tmp_dir/qemu-system-riscv32" <<'EOF'
#!/usr/bin/env bash
PATH="$RV32_ORIGINAL_PATH" timeout "${QEMU_TIMEOUT:-60}" qemu-system-riscv32 "$@"
status=$?
# xtask turns all nonzero emulator exits into a generic failure.
if (( status == 124 )); then
    touch "${0%/*}/timed-out"
fi
exit "$status"
EOF
chmod +x "$tmp_dir/qemu-system-riscv32"
# PATH lookup skips non-executable entries on a noexec mount.
if [[ ! -x "$tmp_dir/qemu-system-riscv32" ]]; then
    echo 'Cannot run the QEMU timeout wrapper. Set TMPDIR to an executable filesystem.' >&2
    exit 1
fi

RV32_ORIGINAL_PATH="$PATH" PATH="$tmp_dir:$PATH" \
QEMU_RV32_FIFO_SPAWN_PROBE=1 RV32_NOHZ_PROBE="$nohz_probe" FEATURES="$features" \
    cargo xtask arceos qemu --package qemu-rv32-sched \
    --preset qemu-riscv32 --config apps/arceos/qemu-rv32-sched/fifo-spawn-probe.toml | tee "$log" || {
        status=$?
        [[ ! -e "$tmp_dir/timed-out" ]] || exit 124
        exit "$status"
    }

grep -q 'arch = riscv32' "$log"
grep -q 'platform = qemu-riscv32' "$log"
grep -q 'QEMU_RV32_SCHED_OK' "$log"
grep -qE '^FIFO_SPAWN_OK[[:space:]]*$' "$log"
if [[ $nohz_probe == 1 ]]; then
    grep -qE '^RV32_NOHZ_OK[[:space:]]*$' "$log" || { echo 'NOHZ behavior check failed' >&2; exit 1; }
    grep -qE '^RV32_NOHZ_LATENCY_OK[[:space:]]*$' "$log" || { echo 'NOHZ latency check failed' >&2; exit 1; }
fi
grep -q 'RUN task=high priority=10' "$log"
grep -q 'RUN task=mid priority=5' "$log"
grep -q 'RUN task=low priority=1' "$log"
grep -q 'WAIT_ORDER=low,mid,high' "$log"
grep -q 'WAKE_ORDER=high,mid,low' "$log"
grep -q 'READY_ORDER=low,mid,high' "$log"
grep -q 'TASK_ORDER=high,mid,low' "$log"
grep -qE 'PREEMPTIONS low_by_high=[1-9][0-9]*[[:space:]]+low_by_mid=[1-9][0-9]*[[:space:]]+low_by_monitor=([2-9]|[1-9][0-9]+)' "$log"
grep -qE 'SUMMARY task=high runs=1 run_wall_ns=[0-9]+ wake_latency_ns=[0-9]+' "$log"
grep -qE 'SUMMARY task=mid runs=1 run_wall_ns=[0-9]+ wake_latency_ns=[0-9]+' "$log"
grep -qE 'SUMMARY task=low runs=1 run_wall_ns=[0-9]+ wake_latency_ns=N/A' "$log"
grep -qE 'SUMMARY task=monitor runs=[1-9][0-9]* run_wall_ns=[0-9]+ wake_latency_ns=[0-9]+' "$log"
grep -qE 'TASK_RUNS total=[1-9][0-9]*' "$log"
grep -qE 'ROUND_ROBIN_SLICES peer_a=([2-9]|[1-9][0-9]+) peer_b=([2-9]|[1-9][0-9]+) samples=[1-9][0-9]*' "$log"
grep -qE 'SCHED_SWITCHES total=[1-9][0-9]* preempted=[1-9][0-9]* yield=[0-9]+ blocked=[0-9]+ exited=[0-9]+' "$log"
