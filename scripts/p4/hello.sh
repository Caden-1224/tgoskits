#!/usr/bin/env bash
# Build a standalone HP CPU0 probe; only `flash` writes to the board.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/../.."

platform=platforms/axplat-esp32p4
espflash=${ESPFLASH:-espflash}
triplet=riscv32imafc-unknown-none-elf
triplet_base=riscv32imac-unknown-none-elf
mode=${1:-}
port=${2:-}
probe=${P4_PROBE:-hello}

fail() { echo "$*" >&2; exit 1; }

case $probe in
    hello) expected=P4_HELLO_OK; start='' ;;
    clic) expected='P4_CLIC_OK masked=1 returned=2 repeats=0'; start=P4_CLIC_START ;;
    tick) expected=P4_TICK_OK; start=P4_TICK_START ;;
    sched) expected=P4_SCHED_OK; start='platform = esp32p4' ;;
    irq-latency) expected=P4_IRQ_LATENCY_OK; start=P4_IRQ_LATENCY_START ;;
    rtos-perf) expected='RTOS_PERF_OK env=p4'; start='RTOS_PERF_START env=p4' ;;
    *) fail 'P4_PROBE must be hello, clic, tick, sched, irq-latency or rtos-perf' ;;
esac
example="p4-$probe"

build() {
    local profile=$1
    [[ $probe == hello || $profile == v3 ]] || fail 'This probe requires ESP32-P4 revision v3.x'
    local target_dir="$PWD/target/p4/$profile"
    mkdir -p "$target_dir"
    map="$target_dir/$example.map"
    P4_HELLO_PROFILE="$profile" P4_HELLO_MAP="$map" cargo xtask bare-example \
        --package axplat-esp32p4 --example "$example" --target "$triplet" --target-dir "$target_dir"
    elf="$target_dir/$triplet/release/examples/$example"
    printf 'ELF: %s (%s bytes)\nMap: %s\n' "$elf" "$(wc -c < "$elf")" "$map"
}

# Windows espflash cannot open a WSL path as written.
flash_path() {
    if [[ $espflash == *.exe ]]; then wslpath -w "$1"; else printf '%s\n' "$1"; fi
}

build_direct() {
    if [[ $probe == sched || $probe == rtos-perf ]]; then
        local target_dir="$PWD/target/p4/arceos" package=qemu-rv32-sched
        if [[ $probe == rtos-perf ]]; then package=rtos-perf; fi
        mkdir -p "$target_dir"
        # Reuse the board recipe and give each linked image a separate map.
        local map_flag="-Clink-arg=-Map=target/p4/arceos/$example.map"
        CARGO_TARGET_RISCV32IMAC_UNKNOWN_NONE_ELF_RUSTFLAGS="${CARGO_TARGET_RISCV32IMAC_UNKNOWN_NONE_ELF_RUSTFLAGS:+$CARGO_TARGET_RISCV32IMAC_UNKNOWN_NONE_ELF_RUSTFLAGS }$map_flag" \
            CARGO_TARGET_DIR="$target_dir" cargo xtask arceos build --preset qemu-riscv32 \
            --package "$package" --config os/arceos/configs/esp32p4.toml
        elf="$target_dir/$triplet_base/release/$package"
        image="$target_dir/$example.bin"
        # The XIP linker script assigns flash LMAs, including the .data copy.
        riscv64-linux-gnu-objcopy -O binary "$elf" "$image"
        [[ $(od -An -tx1 -N8 "$image" | tr -d ' \n') == 1d04dbae1d04dbae ]] ||
            fail 'Missing ROM direct boot magic in ArceOS image'
        echo "Map: $target_dir/$example.map"
        return
    fi
    build v3
    local tmp entry payload_bytes image_bytes
    tmp=$(mktemp -d)
    trap "rm -rf -- $(printf '%q' "$tmp")" EXIT
    riscv64-linux-gnu-objcopy -O binary -j .text -j .rodata -j .data "$elf" "$tmp/payload.bin"
    payload_bytes=$(wc -c < "$tmp/payload.bin")
    entry=$(riscv64-linux-gnu-nm "$elf" | awk '$3 == "_start" { print "0x" $1 }')
    [[ -n $entry && $payload_bytes -gt 0 && $((payload_bytes % 4)) -eq 0 ]] || fail 'Invalid direct boot payload'
    riscv64-linux-gnu-as -march=rv32imac_zifencei --defsym "entry=$entry" \
        --defsym "payload_bytes=$payload_bytes" "$platform/src/direct.S" -o "$tmp/direct.o"
    riscv64-linux-gnu-ld -m elf32lriscv -Ttext=0x40000000 --no-relax \
        -e _direct_boot "$tmp/direct.o" -o "$tmp/direct.elf"
    riscv64-linux-gnu-objcopy -O binary -j .text "$tmp/direct.elf" "$tmp/direct.bin"
    image="${map%.map}-direct.bin"
    # The stub ends at its word-aligned payload label.
    dd if="$tmp/payload.bin" of="$tmp/direct.bin" oflag=append conv=notrunc status=none
    # P4 ROM tries the normal bootloader at 0x2000 first. Cover its header
    # sector even when the direct payload ends earlier, so IDF -> direct works.
    image_bytes=$(wc -c < "$tmp/direct.bin")
    if (( image_bytes < 0x3000 )); then
        head -c "$((0x3000 - image_bytes))" /dev/zero | tr '\0' '\377' >> "$tmp/direct.bin"
    fi
    mv "$tmp/direct.bin" "$image"
    rm -rf "$tmp"
    trap - EXIT
}

build_idf() {
    [[ $probe != sched && $probe != rtos-perf ]] || fail 'The ArceOS image supports only v3.x ROM direct boot'
    build "$1"
    image="${map%.map}-idf.bin"
    "$espflash" save-image --chip esp32p4 --flash-size "$2" --min-chip-rev "$3" \
        --merge --skip-padding --skip-update-check "$(flash_path "$elf")" "$(flash_path "$image")"
}

print_image() { printf 'Image: %s (%s bytes)\n' "$image" "$(wc -c < "$image")"; }

case $mode in
    build)
        case ${2:-direct} in
            direct) build_direct ;;
            idf-v3) build_idf v3 16mb 3.0 ;;
            idf-legacy) build_idf legacy 16mb 0.0 ;;
            *) fail 'Build type must be direct, idf-v3, or idf-legacy' ;;
        esac
        print_image
        ;;
    flash)
        [[ -n $port && ( -z ${3:-} || $3 == --idf ) ]] || fail 'Usage: hello.sh flash PORT [--idf]'
        printf 'Port: %s (115200 8N1)\n' "$port"
        info=$("$espflash" board-info --port "$port" --skip-update-check | tr -d '\r')
        printf '%s\n' "$info"
        [[ $info =~ esp32p4\ \(revision\ v([0-9]+)\.[0-9]+\) ]] || fail 'Expected an ESP32-P4 revision'
        major=${BASH_REMATCH[1]}
        [[ $info =~ Flash\ size:[[:blank:]]+([0-9]+)MB ]] || fail 'Missing flash size'
        flash_size=${BASH_REMATCH[1]}mb
        grep -Eq '^Secure Boot:[[:blank:]]+Disabled$' <<< "$info" &&
            grep -Eq '^Flash Encryption:[[:blank:]]+Disabled$' <<< "$info" || fail 'Secure boot and flash encryption must be disabled'
        case $major in
            0|1|2) build_idf legacy "$flash_size" 0.0 ;;
            3) if [[ ${3:-} == --idf ]]; then build_idf v3 "$flash_size" 3.0; else build_direct; fi ;;
            *) fail "Unsupported ESP32-P4 revision major: $major" ;;
        esac
        print_image
        flash_baud=115200
        if [[ $probe == sched || $probe == rtos-perf ]]; then flash_baud=460800; fi
        "$espflash" write-bin --chip esp32p4 --port "$port" --baud "$flash_baud" \
            --non-interactive --skip-update-check 0x0 "$(flash_path "$image")"
        ;;
    monitor)
        [[ -n $port ]] || fail 'Usage: hello.sh monitor PORT'
        printf 'Port: %s (115200 8N1); expected: %s\n' "$port" "$expected"
        exec "$espflash" monitor --chip esp32p4 --port "$port" --monitor-baud 115200 \
            --non-interactive --no-addresses --skip-update-check
        ;;
    check)
        [[ -n $port && ( -z ${3:-} || $3 == --idf ) ]] || fail 'Usage: hello.sh check PORT [--idf]'
        [[ ${3:-} != --idf || ( $probe != sched && $probe != rtos-perf ) ]] || fail 'This probe requires ROM direct boot'
        log=$(mktemp)
        trap 'rm -f -- "$log"' EXIT
        status=0
        seconds=15
        if [[ $probe == rtos-perf ]]; then seconds=75; fi
        timeout --kill-after=5s -s INT "$seconds" "$espflash" monitor --chip esp32p4 --port "$port" \
            --monitor-baud 115200 --non-interactive --no-addresses --skip-update-check \
            >"$log" || status=$?
        tr -d '\r' <"$log"
        [[ $status == 124 ]] || fail "Monitor exited before the observation window (status $status)"
        output=$(tr -d '\r' <"$log")
        if [[ -n ${start:-} ]]; then
            [[ $(grep -Fxc "$start" <<< "$output") == 1 ]] || fail 'Missing or repeated probe start marker'
        fi
        [[ $(grep -Fxc "$expected" <<< "$output") == 1 ]] &&
            [[ $(grep -c '^rst:' <<< "$output") == 1 ]] &&
            ! grep -Eqi '^P4_.*FAILED|ARCEOS_PANIC_EMERGENCY|panicked at' <<< "$output" ||
            fail 'Probe failed, rebooted, or timed out'
        if [[ ${3:-} == --idf ]]; then
            grep -Fq '2nd stage bootloader' <<< "$output" || fail 'Expected ESP-IDF second-stage bootloader'
        elif [[ $probe == irq-latency || $probe == tick ]]; then
            ! grep -Fq '2nd stage bootloader' <<< "$output" || fail 'Expected ROM direct boot (use check PORT --idf for IDF)'
        fi
        if [[ $probe == rtos-perf ]]; then
            grep -Fxq 'platform = esp32p4' <<< "$output" &&
                ! grep -Fq '2nd stage bootloader' <<< "$output" || fail 'Invalid P4 benchmark boot'
        fi
        if [[ $probe == sched ]]; then
            grep -Fxq 'WAIT_ORDER=low,mid,high' <<< "$output" &&
                grep -Fxq 'WAKE_ORDER=high,mid,low' <<< "$output" &&
                grep -Fxq 'READY_ORDER=low,mid,high' <<< "$output" &&
                grep -Fxq 'TASK_ORDER=high,mid,low' <<< "$output" &&
                grep -Eq '^PREEMPTIONS low_by_high=[1-9][0-9]* low_by_mid=[1-9][0-9]* low_by_monitor=([2-9]|[1-9][0-9]+)$' <<< "$output" &&
                grep -Eq '^SCHED_SWITCHES total=[1-9][0-9]* preempted=[1-9][0-9]* ' <<< "$output" &&
                ! grep -Fq '2nd stage bootloader' <<< "$output" || fail 'Invalid P4 scheduler run'
            grep -Eq '^SUMMARY task=low runs=1 run_wall_ns=[0-9]+ wake_latency_ns=N/A$' <<< "$output" ||
                fail 'Missing scheduler metrics for low'
            for task in high mid monitor; do
                grep -Eq "^SUMMARY task=$task runs=[1-9][0-9]* run_wall_ns=[0-9]+ wake_latency_ns=[0-9]+$" <<< "$output" ||
                    fail "Missing scheduler metrics for $task"
            done
        fi
        ;;
    *) fail 'Usage: hello.sh {build [direct|idf-v3|idf-legacy]|flash PORT [--idf]|monitor PORT|check PORT [--idf]}' ;;
esac
