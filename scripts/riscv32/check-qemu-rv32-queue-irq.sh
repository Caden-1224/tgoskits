#!/usr/bin/env bash
# Run both UART IRQ probes in one boot, then check scheduling.
# check-qemu-rv32-plic.sh remains available to isolate controller failures.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
export FEATURES=plic-probe,queue-irq-probe
exec cargo xtask arceos qemu --package qemu-rv32-sched --preset qemu-riscv32 \
    --qemu-config apps/arceos/qemu-rv32-sched/qemu-riscv32-queue-irq.toml
