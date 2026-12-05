#!/usr/bin/env bash
# Build and run the ArceOS QEMU RV32 three-task priority scheduling demo.
#
# FIFO spawn gate: with no timer IRQ, a higher-priority child must run before
# the creator's first observation after spawn; an equal-priority child must not.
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

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

QEMU_RV32_FIFO_SPAWN_PROBE=1 timeout "${QEMU_TIMEOUT:-60}" cargo xtask arceos qemu --package qemu-rv32-sched \
    --preset qemu-riscv32 --config apps/arceos/qemu-rv32-sched/fifo-spawn-probe.toml | tee "$log"

grep -q 'arch = riscv32' "$log"
grep -q 'platform = qemu-riscv32' "$log"
grep -q 'QEMU_RV32_SCHED_OK' "$log"
grep -qE '^FIFO_SPAWN_OK[[:space:]]*$' "$log"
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
