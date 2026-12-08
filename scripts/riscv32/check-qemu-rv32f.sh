#!/usr/bin/env bash
# Build and run the hard-float ArceOS context probe. Optional argument: log path.
set -euo pipefail
[[ $# -le 1 ]] || { echo 'Usage: check-qemu-rv32f.sh [SERIAL_LOG]' >&2; exit 2; }
if [[ $# == 1 ]]; then
    log=$(realpath -m "$1")
else
    log=$(mktemp)
    trap 'rm -f "$log"' EXIT
fi
cd "$(dirname "$0")/../.."
export CARGO_TARGET_DIR=${CARGO_TARGET_DIR:-"$PWD/target/rv32f"}
recipe=apps/arceos/qemu-rv32-sched
elf="$CARGO_TARGET_DIR/riscv32imafc-unknown-none-elf/release/qemu-rv32-sched"
timeout "${QEMU_TIMEOUT:-120}" cargo xtask arceos qemu --package qemu-rv32-sched \
    --config "$recipe/rv32f-probe.toml" --qemu-config "$recipe/qemu-rv32f.toml" | tee "$log"
readelf -h "$elf" | grep 'single-float ABI'
bash scripts/riscv32/check-rv32f-log.sh 1 "$log"
grep -qE '^QEMU_RV32_SCHED_OK[[:space:]]*$' "$log"
