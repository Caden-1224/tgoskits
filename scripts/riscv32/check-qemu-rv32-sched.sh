#!/usr/bin/env bash
# Build and run the QEMU RV32 two-task context-switch smoke test.
#
# This is a separate QEMU launch because the demo is a standalone bare-metal
# example (its own entry image and `QEMU_RV32_SCHED_*` markers), not an ArceOS
# application that could join a `cargo xtask` batch. `check-all.sh` runs it
# together with the boot and tick checks in one ordered batch.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

target="scripts/targets/bare/riscv32imac-unknown-none-elf.json"
cargo build --release -p axplat-qemu-riscv32 --example qemu-rv32-sched \
    --target "$target" -Zjson-target-spec -Zbuild-std=core,alloc

binary="target/riscv32imac-unknown-none-elf/release/examples/qemu-rv32-sched"
log="$(mktemp)"
trap 'rm -f "$log"' EXIT

timeout "${QEMU_TIMEOUT:-10}" qemu-system-riscv32 \
    -machine virt -cpu rv32 -m 512M -bios none -nographic -serial mon:stdio \
    -kernel "$binary" | tee "$log"

grep -q 'QEMU_RV32_SCHED_START' "$log"
grep -q 'QEMU_RV32_CPU_AREA_OK' "$log"
grep -q 'QEMU_RV32_SCHED_RESUME_OK' "$log"
grep -q 'QEMU_RV32_SCHED_OK' "$log"
if grep -qE 'QEMU_RV32_SCHED_(FAIL|PANIC)' "$log"; then
    echo "context-switch verification failed" >&2
    exit 1
fi

sequence="$(sed 's/\r$//' "$log" | grep -oE 'TASK_[AB] [0-9]+' | tr '\n' ' ')"
expected=""
for round in 1 2 3 4 5; do
    expected+="TASK_A $round TASK_B $round "
done
if [ "$sequence" != "$expected" ]; then
    echo "unexpected task order: $sequence" >&2
    echo "expected:             $expected" >&2
    exit 1
fi
