#!/usr/bin/env bash
# Validate FP isolation records for every requested hart, in one probe run.
set -euo pipefail
if [[ $# != 2 || ! $1 =~ ^[12]$ ]]; then
    echo 'Usage: check-rv32f-log.sh CPUS SERIAL_LOG' >&2
    exit 2
fi
awk -v cpus="$1" '
{
    sub(/\r$/, "")
    if (/panicked at|ARCEOS_PANIC_EMERGENCY|^TRAP_(UNEXPECTED|ILLEGAL)|^P4_.*FAILED/) bad = 1
    if ($1 == "RV32F_PEER") {
        if (done || NF != 7 || $2 !~ /^cpu=[01]$/ || substr($2,5)+0 >= cpus ||
            ($3 != "mode=yield" && $3 != "mode=timer") ||
            ($4 != "peer=0" && $4 != "peer=1") || $5 != "rounds=8" ||
            $6 !~ /^waited=[1-8]$/ || $7 != ($4 == "peer=0" ? "fcsr=0x21" : "fcsr=0x43") ||
            seen[$2,$3,$4]++ || phase[$2,$3]) bad = 1
    }
    if ($1 == "RV32F_PHASE") {
        if (done || NF != 4 || $4 !~ /^elapsed_ns=[1-9][0-9]*$/ ||
            !seen[$2,$3,"peer=0"] || !seen[$2,$3,"peer=1"] || phase[$2,$3]++) bad = 1
    }
    if ($1 == "RV32F_CONTEXT_OK") {
        if ($0 != "RV32F_CONTEXT_OK task_extra_bytes=52 trap_extra_bytes=144" || done++) bad = 1
    }
}
END {
    for (cpu = 0; cpu < cpus; ++cpu)
        if (!phase["cpu=" cpu,"mode=yield"] || !phase["cpu=" cpu,"mode=timer"]) bad = 1
    if (bad || done != 1) {
        print "RV32F context validation failed" > "/dev/stderr"
        exit 1
    }
}' "$2"
