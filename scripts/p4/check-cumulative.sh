#!/usr/bin/env bash
# Check all cumulative stages in order from one ROM boot (no board writes).
set -euo pipefail
rv32f=0
case "$#:${1:-}" in
    1:*) cpus=2 ;;
    2:--smp) cpus=2; shift ;;
    2:--single-core) cpus=1; shift ;;
    2:--hard-float) cpus=2; rv32f=1; shift ;;
    *) echo 'Usage: check-cumulative.sh [--smp | --single-core | --hard-float] SERIAL_LOG' >&2; exit 2 ;;
esac
log=$(realpath "$1")
cd "$(dirname "$0")/../.."
awk -v cpus="$cpus" -v rv32f="$rv32f" '
BEGIN {
    sequence = "P4_CLIC_NESTED_START P4_CLIC_NESTED_OK P4_CUMULATIVE_START P4_SCHED_OK P4_TIMER_OK P4_RTOS_PRIMITIVES_OK FIXED_SCHED_OK RTOS_PERF_OK P4_WAKE_PROFILE_OK P4_MODEL_OK "
    if (!rv32f) sequence = sequence "P4_FREERTOS_OK "
    sequence = sequence "P4_UART_OK"
    n = split(sequence, stages)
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
        if ($1 == "P4_TIMER_OK") {
            if (NF != 6 || $2 !~ /^main_task=[0-9]+$/ || $3 != "main_cpu=0" || $4 != "main_fifo=32" || $5 != "same_core=1" || $6 != (cpus == 2 ? "cross_core=1" : "cross_core=0")) bad = 1
            if (cpus == 2 && (timer_oneshot != 1 || timer_periodic != 1 || timer_reset != 1 || timer_drop != 1 || timer_stop != 1 || timer_cross != 1 || timer_skipped != 0)) bad = 1
            if (cpus == 1 && (timer_oneshot != 1 || timer_periodic != 1 || timer_reset != 1 || timer_drop != 1 || timer_stop != 1 || timer_cross != 0 || timer_skipped != 1)) bad = 1
        }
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
    if ($1 == "P4_TIMER_ONESHOT") {
        if (step != stage["P4_SCHED_OK"] || ++timer_oneshot != 1 || NF != 8 || $2 !~ /^main_task=[0-9]+$/ || $3 !~ /^cb_task=[0-9]+$/ || $4 != "cb_cpu=0" || $5 != "cb_fifo=1" || $6 != "in_irq=0" || $7 != "calls=1" || $8 != "late=0" || substr($2, 11) == substr($3, 9)) bad = 1
    }
    if ($1 == "P4_TIMER_PERIODIC") {
        if (step != stage["P4_SCHED_OK"] || ++timer_periodic != 1 || NF != 10 || $2 !~ /^main_task=[0-9]+$/ || $3 !~ /^cb_task=[0-9]+$/ || $4 != "cb_cpu=0" || $5 != "cb_fifo=1" || $6 != "in_irq=0" || $7 !~ /^calls=[1-9][0-9]*$/ || $8 !~ /^min_us=[0-9]+$/ || $9 !~ /^max_us=[0-9]+$/ || $10 != "late=0") bad = 1
        if (substr($8, 8) + 0 <= 0 || substr($9, 8) + 0 > 200000) bad = 1
    }
    if ($1 == "P4_TIMER_RESET") {
        if (step != stage["P4_SCHED_OK"] || ++timer_reset != 1 || NF != 7 || $2 !~ /^old_ns=[0-9]+$/ || $3 !~ /^new_ns=[0-9]+$/ || $4 !~ /^fired_at_ns=[0-9]+$/ || $5 != "fired=1" || $6 != "running=1" || $7 != "running_calls=2") bad = 1
        if (substr($2, 8) + 0 >= substr($3, 8) + 0 || substr($4, 13) + 0 < substr($3, 8) + 0) bad = 1
    }
    if ($1 == "P4_TIMER_DROP") {
        if (step != stage["P4_SCHED_OK"] || ++timer_drop != 1 || NF != 3 || $2 != "fired_after_drop=1" || $3 != "calls=1") bad = 1
    }
    if ($1 == "P4_TIMER_STOP_RUNNING") {
        if (step != stage["P4_SCHED_OK"] || ++timer_stop != 1 || NF != 5 || $2 != "calls=1" || $3 != "stop=1" || $4 !~ /^cb_elapsed_ns=[1-9][0-9]*$/ || $5 != "late=0") bad = 1
    }
    if ($1 == "P4_TIMER_CROSS") {
        if (cpus != 2 || step != stage["P4_SCHED_OK"] || ++timer_cross != 1 || NF != 8 || $2 !~ /^worker_task=[0-9]+$/ || $3 != "worker_cpu=1" || $4 != "worker_fifo=24" || $5 !~ /^cb_task=[0-9]+$/ || $6 != "cb_cpu=1" || $7 != "cb_fifo=1" || $8 != "in_irq=0" || substr($2, 13) == substr($5, 9)) bad = 1
    }
    if ($1 == "P4_TIMER_CROSS_SKIPPED") {
        if (cpus != 1 || step != stage["P4_SCHED_OK"] || ++timer_skipped != 1 || NF != 2 || $2 != "cpus=1") bad = 1
    }
    if ($1 == "P4_FREERTOS_START") {
        if (rv32f || step != stage["P4_MODEL_OK"] || ++freertos_start != 1) bad = 1
    }
    if ($1 == "FREERTOS_HEAP") {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"] || ++freertos_heap != 1 || NF != 3 || $2 !~ /^available_bytes=[0-9]+$/ || $3 !~ /^used_bytes=[0-9]+$/) bad = 1
    }
    if ($1 == "FREERTOS_BOUNDARY_OK") {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"] || ++freertos_boundary != 1) bad = 1
    }
    if ($0 == "FREERTOS_MUTEX_OK count=100") {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"] || ++freertos_mutex != 1) bad = 1
    }
    if ($1 == "FREERTOS_CONTEXT_OK") {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"] || ++freertos_context != 1) bad = 1
    }
    if ($1 == "FREERTOS_TASK") {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"] || NF != 5 || $2 !~ /^name=Ctx[AB]$/ || ++freertos_seen[$2] != 1 || $3 !~ /^core=[01]$/ || (cpus == 1 && $3 != "core=0") || $4 != "stack_budget=8192" || $5 !~ /^stack_used_lower_bound=[0-9]+$/ || substr($5, 24) + 0 >= 8192) bad = 1
        freertos_tasks++
    }
    if ($0 ~ /^[01]: Tx: Transfer[12]$/) {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"]) bad = 1
        freertos_tx++
    }
    if ($0 ~ /^[01]: Rx: Blink[12]$/) {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"]) bad = 1
        freertos_rx++
    }
    if ($1 == "FREERTOS_TASKS") {
        if (rv32f || !freertos_start || step != stage["P4_MODEL_OK"] || NF != 4 || $2 !~ /^created=[0-9]+$/ || $3 != "spawn_failed=0" || $4 != "last_error=0" || ++freertos_task_line != 1 || substr($2, 9) + 0 < 7) bad = 1
    }
    if ($1 == "P4_FREERTOS_OK") {
        if (rv32f || freertos_boundary != 1 || freertos_mutex != 1 || freertos_context != 1 || freertos_tasks != 2 || freertos_task_line != 1 || freertos_heap != 1 || freertos_tx < 2 || freertos_rx < 2) bad = 1
    }
    if ($0 ~ /FREERTOS_[A-Z_]*FAIL/) bad = 1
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
    if (!rv32f && (freertos_start != 1 || freertos_boundary != 1 || freertos_mutex != 1 || freertos_context != 1 || freertos_tasks != 2 || freertos_task_line != 1 || freertos_heap != 1 || freertos_tx < 2 || freertos_rx < 2)) bad = 1
    if (bad || boots != 1 || cpu_lines != 1 || step != n || clic_records != 4 || nohz != 1 || trace != 256 || control != 256 || profile != 256 || uart["mode=idle"] != 1 || uart["mode=requests"] != 1) {
        printf "Cumulative firmware incomplete: boots=%d stages=%d/%d cpus_expected=%d smp_records=%d pool_records=%d timer=%d/%d/%d/%d/%d/%d/%d clic_records=%d/4 nohz=%d samples=%d/%d/%d\n", boots, step, n, cpus, smp_records, pool_records, timer_oneshot, timer_periodic, timer_reset, timer_drop, timer_stop, timer_cross, timer_skipped, clic_records, nohz, trace, control, profile > "/dev/stderr"
        exit 1
    }
}' "$log"
if ((rv32f)); then
    bash scripts/riscv32/check-rv32f-log.sh "$cpus" "$log"
fi
P4_PROBE=sched RV32_NOHZ_PROBE=1 bash scripts/p4/hello.sh check-log "$log"
P4_PROBE=model RV32_NOHZ_PROBE=0 bash scripts/p4/hello.sh check-log "$log"
echo 'P4 cumulative boot and UART log passed'
