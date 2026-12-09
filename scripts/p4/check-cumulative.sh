#!/usr/bin/env bash
# Check all cumulative stages in order from one ROM boot (no board writes).
set -euo pipefail
cd "$(dirname "$0")/../.."
rv32f=0
case "$#:${1:-}" in
    1:*) cpus=2 ;;
    2:--smp) cpus=2; shift ;;
    2:--single-core) cpus=1; shift ;;
    2:--hard-float) cpus=2; rv32f=1; shift ;;
    *) echo 'Usage: check-cumulative.sh [--smp | --single-core | --hard-float] SERIAL_LOG' >&2; exit 2 ;;
esac
log=$(realpath "$1")
awk -v cpus="$cpus" -v rv32f="$rv32f" '
BEGIN {
    n = split("P4_CLIC_NESTED_START P4_CLIC_NESTED_OK P4_CUMULATIVE_START P4_SCHED_OK P4_RTOS_PRIMITIVES_OK FIXED_SCHED_OK RTOS_PERF_OK P4_WAKE_PROFILE_OK P4_MODEL_OK P4_UART_OK", stages)
    for (i = 1; i <= n; i++) stage[stages[i]] = i
}
function numbers(first, last, i) {
    for (i = first; i <= last; i++) if ($i !~ /^[0-9]+$/) return 0
    return 1
}
function clic_bucket(value, bucket, n, bounds) {
    return (bucket == 1 || value > bounds[bucket-1]) && (bucket > n || value <= bounds[bucket])
}
function clic_histogram(line, min, max, sections, bounds, counts, n, i, sum, first, last) {
    if (line !~ / bins_le_ticks=\[[0-9]+(, [0-9]+)*\] counts=\[[0-9]+(, [0-9]+)*\]$/) return 0
    sub(/^.* bins_le_ticks=\[/, "", line)
    sub(/\]$/, "", line)
    split(line, sections, /\] counts=\[/)
    n = split(sections[1], bounds, /, /)
    if (split(sections[2], counts, /, /) != n + 1 || max < min) return 0
    for (i = 1; i <= n; i++) if (i > 1 && bounds[i] + 0 <= bounds[i-1] + 0) return 0
    for (i = 1; i <= n + 1; i++) {
        sum += counts[i]
        if (counts[i] > 0) {
            if (!first) first = i
            last = i
        }
    }
    return sum == 32 && clic_bucket(min, first, n, bounds) && clic_bucket(max, last, n, bounds)
}
{
    sub(/\r$/, "")
    if (/^rst:/) {
        if (step) bad = 1
        boots++
    }
    if ($1 in stage) {
        if (stage[$1] != ++step) bad = 1
        if ($1 == "P4_SCHED_OK" && cpus == 2 && (smp_records != 7 || pool_records != 1)) bad = 1
        if ($1 == "FIXED_SCHED_OK" && $2 != "levels=32") bad = 1
        if ($1 == "RTOS_PERF_OK" && $2 != "env=p4") bad = 1
    }
    if (/^smp = /) {
        if ($0 != "smp = " cpus || ++cpu_lines != 1) bad = 1
    }
    if ($1 ~ /^P4_SMP_/ && $1 !~ /^P4_SMP_PROBE_/) {
        if (cpus != 2 || step != stage["P4_CUMULATIVE_START"]) bad = 1
        direction = ($2 == "from=0" && $3 == "to=1") ? "01" : (($2 == "from=1" && $3 == "to=0") ? "10" : "")
        if ($1 == "P4_SMP_START" && smp_records == 0 && $2 == "online=0,1") smp_records++
        # The hardware count includes earlier scheduler IPIs. The firmware
        # separately requires a fresh acknowledgement in every one of its 32 rounds.
        else if ($1 == "P4_SMP_IPI" && (smp_records == 1 || smp_records == 2) && direction != "" && !ipi[direction]++ && $4 == "rounds=32" && $5 ~ /^last_ack=[0-9]+$/ && substr($5,10)+0 >= 32 && $6 ~ /^irq_sp=0x[0-9a-f]+$/ && !stack[$6]++) smp_records++
        else if ($1 == "P4_SMP_ATOMIC" && smp_records == 3 && $2 == "ops=20000" && $3 == "initial=4294962295" && $4 == "final=4294982295") smp_records++
        else if ($1 == "P4_SMP_FIFO" && (smp_records == 4 || smp_records == 5) && direction != "" && !fifo[direction]++ && $4 ~ /^msip_acks=[1-9][0-9]*$/ && $5 == "order=low_busy,high,low_resume" && $6 == "timer_irq=masked") smp_records++
        else if ($1 == "P4_SMP_OK" && smp_records == 6) smp_records++
        else bad = 1
    }
    if ($1 == "P4_STATIC_POOL_OK") {
        if (cpus != 2 || step != stage["P4_CUMULATIVE_START"] || smp_records != 7 || ++pool_records != 1 || NF != 13 || $2 != "slots=1" || $3 != "bytes=8192" || $4 != "stack=5120" || $5 != "align=16" || $6 != "from=0" || $7 != "to=1" || $8 != "reuse=1" || $9 != "pending_wake=1" || $10 != "held_refs=1" || $11 != "heap_alloc=0" || $12 != "heap_free=0" || $13 !~ /^heap_remaining=[1-9][0-9]*$/) bad = 1
    }
    if ($1 == "P4_CLIC_NESTED_TRACE") {
        if (step != stage["P4_CLIC_NESTED_START"] || $3 != "sample=0" || !($2 == "mode=nested" && $4 == "low_exit_pending=0" && $5 == "before_unmask=1234" && $6 == "trace=1234" || $2 == "mode=masked" && $4 == "low_exit_pending=1" && $5 == "before_unmask=14" && $6 == "trace=1423")) bad = 1
        if (++clic_records != ($2 == "mode=nested" ? 1 : 3)) bad = 1
    }
    if ($1 == "P4_CLIC_NESTED_TIMING") {
        if (step != stage["P4_CLIC_NESTED_START"] || ($2 != "mode=nested" && $2 != "mode=masked") || $3 != "samples=32" || $4 != "hz=16000000" || $5 !~ /^min_ticks=[0-9]+$/ || $6 !~ /^max_ticks=[0-9]+$/ || !clic_histogram($0, substr($5,11)+0, substr($6,11)+0)) bad = 1
        if (++clic_records != ($2 == "mode=nested" ? 2 : 4)) bad = 1
    }
    if ($1 ~ /^RV32F_/ && (!rv32f || step != stage["P4_CUMULATIVE_START"])) bad = 1
    if ($1 == "RV32_NOHZ_LATENCY_OK") nohz++
    if ($1 == "UART_SCHED") {
        if (($2 != "mode=idle" && $2 != "mode=requests") || $3 != "period_ms=10" || $4 != "threshold_us=15000" || $5 != "samples=100" || $6 !~ /^max_us=[0-9]+$/ || substr($6, 8) + 0 > 15000 || $7 != "overruns=0" || $8 !~ /^inference_wakes=[0-9]+$/ || NF != 8) bad = 1
        uart[$2]++
    }
    if ($1 == "PERF" && step == stage["FIXED_SCHED_OK"]) {
        if ($2 == "metric=queue_spsc") {
            if (NF != 8 || $3 != "n=4096" || $6 !~ /^elapsed_ns=[1-9][0-9]*$/ || $7 !~ /^msg_per_s=[1-9][0-9]*$/ || $8 !~ /^mean_ns=[1-9][0-9]*$/) bad = 1
        } else if (NF != 8 || $4 != ($2 == "metric=fifo_yield_handoff" ? "n=10000" : "n=256") || $5 !~ /^min=[0-9]+$/ || $6 !~ /^mean=[0-9]+$/ || $7 !~ /^p99=[0-9]+$/ || $8 !~ /^max=[1-9][0-9]*$/) bad = 1
        metrics[$2]++
    }
    if ($1 == "WAKE_SAMPLE" && ($2 != "trace" || $3 != ++trace || NF != 9 || !numbers(3, 9) || !($5 > 0 && $4 <= $6 && $5 <= $6 && $6 <= $7 && $7 <= $8 && $8 <= $9) || step != stage["RTOS_PERF_OK"])) bad = 1
    if ($1 == "WAKE_CONTROL" && ($2 != ++control || NF != 3 || !numbers(2, 3) || step != stage["RTOS_PERF_OK"])) bad = 1
    if ($1 == "WAKE_LOCK" && ($2 != ++profile || NF != 14 || !numbers(2, 14) || !($4 > 0 && $3 <= $5 && $4 <= $5 && $5 <= $6 && $6 <= $7 && $7 <= $8 && $9 > 0 && $10 <= $9 && $11 > 0 && $12 > 0 && $13 > 0 && $14 > 0) || step != stage["RTOS_PERF_OK"])) bad = 1
    if (/2nd stage bootloader|^P4_.*FAILED|ARCEOS_PANIC_EMERGENCY|panicked at/) bad = 1
}
END {
    split("fifo_yield_handoff deadline_to_resume queue_spsc frame_diff_160x120", expected)
    for (i in expected) if (metrics["metric=" expected[i]] != 1) bad = 1
    if (bad || boots != 1 || cpu_lines != 1 || step != n || clic_records != 4 || nohz != 1 || trace != 256 || control != 256 || profile != 256 || uart["mode=idle"] != 1 || uart["mode=requests"] != 1) {
        printf "Cumulative firmware incomplete: boots=%d stages=%d/%d cpus_expected=%d smp_records=%d pool_records=%d clic_records=%d/4 nohz=%d samples=%d/%d/%d\n", boots, step, n, cpus, smp_records, pool_records, clic_records, nohz, trace, control, profile > "/dev/stderr"
        exit 1
    }
}' "$log"
if ((rv32f)); then
    bash scripts/riscv32/check-rv32f-log.sh "$cpus" "$log"
fi
P4_PROBE=sched RV32_NOHZ_PROBE=1 bash scripts/p4/hello.sh check-log "$log"
P4_PROBE=model RV32_NOHZ_PROBE=0 bash scripts/p4/hello.sh check-log "$log"
echo 'P4 cumulative boot and UART log passed'
