#!/usr/bin/env bash
# Check compact RT queue behavior at the minimum and a practical RV32 setting.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

for levels in 1 16; do
    AX_TASK_RT_PRIORITY_LEVELS="$levels" timeout "${QEMU_TIMEOUT:-60}" \
        cargo xtask arceos qemu --package rtos-perf --preset qemu-riscv32 \
        --config apps/arceos/rtos-perf/fixed-sched-probe.toml | tee "$log"
    grep -q "^FIXED_SCHED_OK levels=$levels " "$log"
    if [[ $levels == 16 ]]; then
        grep -q '^RTOS_PERF_OK' "$log"
    fi
done
