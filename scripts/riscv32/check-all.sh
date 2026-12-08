#!/usr/bin/env bash
# Run every QEMU RV32 bare-metal check in one ordered batch.
#
# Each member boots a separate bare-metal ELF and powers off through the SiFive
# test finisher, so the members cannot share one QEMU invocation: they have
# distinct entry images and distinct expected marker sets. This batch keeps a
# single default entry point, runs the members in order and aborts on the first
# failure, matching the "same startup order, fail fast" batch contract.
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$repo_root"

for check in \
    check-qemu-rv32-boot.sh \
    check-qemu-rv32-tick.sh \
    check-qemu-rv32-sched.sh \
    check-qemu-rv32-sched-app.sh \
    check-qemu-rv32-hello.sh \
    check-qemu-rv32-timer.sh \
    check-qemu-rv32-freertos.sh \
    check-qemu-rv32-fixed-sched.sh \
    check-qemu-rv32-wake-latency.sh \
    check-qemu-rv32f.sh; do
    echo "==> $check"
    "./scripts/riscv32/$check"
done

echo "all QEMU RV32 checks passed"
