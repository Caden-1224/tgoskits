#!/usr/bin/env bash
# Build and run the QEMU RV32 M-mode trap/1 kHz tick smoke test.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

target="scripts/targets/bare/riscv32imac-unknown-none-elf.json"
cargo build --release -p axplat-qemu-riscv32 --example qemu-rv32-tick \
    --target "$target" -Zjson-target-spec -Zbuild-std=core,alloc

binary="target/riscv32imac-unknown-none-elf/release/examples/qemu-rv32-tick"
log="$(mktemp)"
trap 'rm -f "$log"' EXIT

timeout "${QEMU_TIMEOUT:-10}" qemu-system-riscv32 \
    -machine virt -cpu rv32 -m 512M -bios none -nographic -serial mon:stdio \
    -kernel "$binary" | tee "$log"

grep -q 'QEMU_RV32_TICK_OK' "$log"
grep -q 'TICK 100' "$log"
grep -q 'TRAP_BREAKPOINT.*len=2' "$log"
grep -q 'TRAP_ILLEGAL.*mtval=0xffffffff.*len=4' "$log"
grep -q 'QEMU_RV32_TRAP_OK' "$log"

elapsed="$(grep -o 'TICK_ELAPSED ticks=[0-9]*' "$log" | sed 's/.*=//')"
if [ -z "$elapsed" ] || [ "$elapsed" -lt 900000 ] || [ "$elapsed" -gt 1200000 ]; then
    echo "unexpected 100-tick elapsed: $elapsed CLINT ticks" >&2
    exit 1
fi
