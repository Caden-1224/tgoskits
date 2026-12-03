#!/usr/bin/env bash
# Build the minimal ArceOS RV32 application and verify the freestanding link.
#
# This is the ticket-13 gate: the image must be a 32-bit RISC-V ELF with the
# platform entry symbol, linked without the dynamic platform (axplat-dyn /
# someboot / somehal) on riscv32.
#
# Usage: ./scripts/riscv32/check-arceos-riscv32-build.sh
# Requires: the repository Rust nightly toolchain with the riscv32 target,
# cargo xtask, readelf, and a working libclang for ax-posix-api bindgen.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

cargo xtask arceos build --preset qemu-riscv32

elf="target/riscv32imac-unknown-none-elf/release/qemu-rv32-hello"
test -f "$elf"

tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

readelf -h "$elf" > "$tmp_dir/header.txt"
grep -q "ELF32" "$tmp_dir/header.txt"
grep -q "RISC-V" "$tmp_dir/header.txt"
readelf -s "$elf" > "$tmp_dir/symbols.txt"
grep -q " _head$" "$tmp_dir/symbols.txt"
grep -q " __axplat_main$" "$tmp_dir/symbols.txt"

cargo tree -p qemu-rv32-hello --target riscv32imac-unknown-none-elf -e normal > "$tmp_dir/tree.txt"
if grep -Eq "axplat-dyn|someboot|somehal" "$tmp_dir/tree.txt"; then
    echo "riscv32 build unexpectedly depends on the dynamic platform stack" >&2
    exit 1
fi

echo "ARCEOS_RISCV32_BUILD_OK"