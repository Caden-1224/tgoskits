#!/usr/bin/env bash
# Build and run the ArceOS QEMU RV32 hello application through the project
# task runner.
#
# This is the ticket-14 gate: a freestanding 32-bit M-mode ArceOS image must
# boot through axruntime, bring up the NS16550 console and reach the application
# main function, which prints QEMU_RV32_HELLO_OK.
#
# Usage: ./scripts/riscv32/check-qemu-rv32-hello.sh
# Requires: the repository Rust nightly toolchain with the riscv32 target and
# qemu-system-riscv32 on PATH.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

log="$(mktemp)"
trap 'rm -f "$log"' EXIT

timeout "${QEMU_TIMEOUT:-60}" cargo xtask arceos qemu --preset qemu-riscv32 \
    | tee "$log"

grep -q 'QEMU_RV32_HELLO_OK' "$log"
grep -q 'arch = riscv32' "$log"
grep -q 'platform = qemu-riscv32' "$log"
grep -q 'Primary CPU 0 started' "$log"
grep -q 'Initialize platform devices' "$log"
grep -q 'Initialize interrupt handlers' "$log"
grep -q 'Found physcial memory regions:' "$log"
grep -q 'kernel aspace:' "$log"
grep -q 'Primary CPU 0 init OK.' "$log"
