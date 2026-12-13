#!/usr/bin/env bash
# Build and run the FreeRTOS C ABI demo on QEMU RV32.
#
# The app compiles the upstream FreeRTOS main_blinky demo unchanged against
# components/freertos-shim, then runs mutex and invalid-input/timeout probes.
#
# Usage: ./scripts/riscv32/check-qemu-rv32-freertos.sh
# Requires: the repository Rust nightly toolchain, qemu-system-riscv32, and a
# RISC-V C compiler (riscv64-linux-gnu-gcc, riscv32-unknown-elf-gcc or
# riscv64-unknown-elf-gcc; override with FREERTOS_CC).
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

FEATURES=freertos-demo timeout "${QEMU_TIMEOUT:-60}" \
    cargo xtask arceos qemu --package qemu-rv32-freertos \
        --preset qemu-riscv32 \
        --qemu-config apps/arceos/qemu-rv32-freertos/qemu-riscv32.toml | tee "$log"
# QEMU's serial console emits CRLF; normalize before anchored checks.
tr -d '\r' < "$log" > "$log.norm"
mv "$log.norm" "$log"

grep -q 'FREERTOS_BOUNDARY_OK' "$log"
grep -q 'FREERTOS_MUTEX_OK count=100' "$log"
grep -q 'FREERTOS_CONTEXT_OK' "$log"
[[ $(grep -Ec '^FREERTOS_TASK name=Ctx[AB] core=[01] stack_budget=[0-9]+ stack_used_lower_bound=[0-9]+$' "$log") == 2 ]]
grep -q 'Hello FreeRTOS!' "$log"
grep -qE '0: Tx: Transfer[12]' "$log"
grep -qE '0: Rx: Blink[12]' "$log"
grep -q 'QEMU_RV32_FREERTOS_OK' "$log"
