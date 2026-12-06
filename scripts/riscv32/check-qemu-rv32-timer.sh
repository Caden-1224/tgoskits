#!/usr/bin/env bash
# Build and run the ArceOS QEMU RV32 software-timer acceptance demo.
#
# The demo proves one-shot/periodic expiry, stop suppression, reset discarding
# the old deadline, drop leaving an armed timer alive, and callbacks running in
# the ktimers service task rather than in the caller or hard IRQ context.
#
# Usage: ./scripts/riscv32/check-qemu-rv32-timer.sh
# Requires: the repository Rust nightly toolchain with the riscv32 target and
# qemu-system-riscv32 on PATH.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

timeout "${QEMU_TIMEOUT:-60}" cargo xtask arceos qemu --package qemu-rv32-timer \
    --preset qemu-riscv32 \
    --qemu-config apps/arceos/qemu-rv32-timer/qemu-riscv32.toml | tee "$log"

grep -q 'QEMU_RV32_TIMER_OK' "$log"
grep -qE 'TIMER_ONESHOT_OK main_task=[0-9]+ callback_task=[0-9]+ callback_fifo=1 calls=1' "$log"
main_task="$(sed -n 's/.*TIMER_ONESHOT_OK main_task=\([0-9]*\) callback_task=.*/\1/p' "$log")"
callback_task="$(sed -n 's/.*TIMER_ONESHOT_OK main_task=[0-9]* callback_task=\([0-9]*\).*/\1/p' "$log")"
grep -qE 'TIMER_PERIODIC_OK main_task=[0-9]+ calls=[2-9][0-9]* stopped_calls=[2-9][0-9]* stop_suppressed=true' "$log"
grep -qE 'TIMER_STOP_RUNNING_OK calls=1 stopped_running_callback=true' "$log"
grep -qE 'TIMER_RESET_OK discarded_old_deadline=true' "$log"
grep -qE 'TIMER_DROP_OK fired_after_handle_drop=true' "$log"
grep -qE 'TIMER_PERIODIC_DROP_OK fired_after_handle_drop=true' "$log"
if [[ -z "$main_task" || -z "$callback_task" || "$main_task" == "$callback_task" ]]; then
    echo "timer callback did not run in a distinct task" >&2
    exit 1
fi
