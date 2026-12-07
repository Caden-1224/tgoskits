#!/usr/bin/env bash
# Validate the wake latency probe's public sample stream, not QEMU timings.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

log=$(mktemp)
trap 'rm -f "$log"' EXIT
timeout "${QEMU_TIMEOUT:-120}" cargo xtask arceos qemu --package rtos-perf \
    --preset qemu-riscv32 --config apps/arceos/rtos-perf/wake-latency-probe.toml | tee "$log"
awk '
    $1 == "WAKE_SAMPLE" {
        # Sequence, measured IRQ entry, matching ready enqueue, and actual return to sleep caller.
        if (NF != 7 || $3 != ++count || !($5 > 0 && $4 <= $6 && $5 <= $6 && $6 <= $7)) bad = 1
        if ($2 != "trace") bad = 1
    }
    $1 == "WAKE_CONTROL" {
        sub(/\r$/, "", $3)
        if (NF != 3 || $2 != ++control || $3 !~ /^[0-9]+$/) bad = 1
    }
    $1 == "WAKE_LOCK" {
        if (NF != 12 || $2 != ++profile || !($4 > 0 && $3 <= $5 && $4 <= $5 && $5 <= $6)) bad = 1
        if ($7 <= 0 || $8 > $7 || $9 <= 0 || $10 <= 0 || $11 <= 0 || $12 <= 0) bad = 1
    }
    END {
        if (bad || count != 256 || control != 256 || profile != 256) {
            printf "expected 256 samples per mode, got control=%d trace=%d profile=%d (bad=%d)\n", control, count, profile, bad > "/dev/stderr"
            exit 1
        }
    }
' "$log"
grep -q '^RTOS_PERF_OK env=qemu-rv32' "$log"
