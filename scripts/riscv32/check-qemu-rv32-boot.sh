#!/usr/bin/env bash
# Build and run the QEMU RV32 boot smoke test, failing on missing markers.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

target="scripts/targets/bare/riscv32imac-unknown-none-elf.json"
cargo build --release -p axplat-qemu-riscv32 --example qemu-rv32-boot \
    --target "$target" -Zjson-target-spec -Zbuild-std=core,alloc

binary="target/riscv32imac-unknown-none-elf/release/examples/qemu-rv32-boot"
log="$(mktemp)"
trap 'rm -f "$log"' EXIT

timeout "${QEMU_TIMEOUT:-10}" qemu-system-riscv32 \
    -machine virt -cpu rv32 -m 512M -bios none -nographic -serial mon:stdio \
    -kernel "$binary" | tee "$log"

grep -q 'QEMU_RV32_BOOT_OK' "$log"
grep -q 'QEMU_RV32_ATOMIC_OK' "$log"
