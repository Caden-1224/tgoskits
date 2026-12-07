#!/usr/bin/env bash
# Validate the wake latency probe's public sample stream, not QEMU timings.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

log=$(mktemp)
trap 'rm -f "$log"' EXIT
timeout "${QEMU_TIMEOUT:-120}" cargo xtask arceos qemu --package rtos-perf \
    --preset qemu-riscv32 --config apps/arceos/rtos-perf/wake-latency-probe.toml | tee "$log"
awk '
    { sub(/\r$/, "") }
    function unsigned_fields(first, last, i) {
        for (i = first; i <= last; ++i) {
            if ($i !~ /^[0-9]+$/) return 0
        }
        return 1
    }
    $1 == "WAKE_SAMPLE" {
        # Actual enqueue, scheduler safe-point entry, incoming switch tail, sleep return.
        if (NF != 9 || !unsigned_fields(3, 9) || $3 != ++count || !($5 > 0 && $4 <= $6 && $5 <= $6 && $6 <= $7 && $7 <= $8 && $8 <= $9)) bad = 1
        if ($2 != "trace") bad = 1
    }
    $1 == "WAKE_CONTROL" {
        if (NF != 3 || !unsigned_fields(2, 3) || $2 != ++control) bad = 1
    }
    $1 == "WAKE_LOCK" {
        if (NF != 14 || !unsigned_fields(2, 14) || $2 != ++profile || !($4 > 0 && $3 <= $5 && $4 <= $5 && $5 <= $6 && $6 <= $7 && $7 <= $8)) bad = 1
        if ($9 <= 0 || $10 > $9 || $11 <= 0 || $12 <= 0 || $13 <= 0 || $14 <= 0) bad = 1
    }
    END {
        if (bad || count != 256 || control != 256 || profile != 256) {
            printf "expected 256 samples per mode, got control=%d trace=%d profile=%d (bad=%d)\n", control, count, profile, bad > "/dev/stderr"
            exit 1
        }
    }
' "$log"
grep -q '^RTOS_PERF_OK env=qemu-rv32' "$log"
