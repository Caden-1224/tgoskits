#!/usr/bin/env bash
# Inject real UART RX with the ostool prompt/response runner, then check scheduling.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
export QEMU_RV32_FIFO_SPAWN_PROBE=1
export FEATURES=fifo-spawn-probe,plic-probe
exec cargo xtask arceos qemu --package qemu-rv32-sched --preset qemu-riscv32 \
    --qemu-config apps/arceos/qemu-rv32-sched/qemu-riscv32-plic.toml
