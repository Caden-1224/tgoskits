#!/usr/bin/env bash
# Build only; writing flash is a separate, explicit step.
set -euo pipefail
cd "$(dirname "$0")/../.."
name=p4-cumulative
triple=riscv32imac-unknown-none-elf
features=p4-cumulative
preset=(--preset qemu-riscv32)
case "$#:${1:-}" in
    0:|1:--smp) name+=-smp; target=(--smp 2); features+=,p4-freertos,p4-static-ticker ;;
    1:--single-core) target=(); features+=,p4-freertos ;;
    1:--demo) name+=-smp-demo; target=(--smp 2); features+=,p4-quiet-demo,p4-static-ticker ;;
    1:--fast-demo) name+=-smp-fast-demo; target=(--smp 2); features+=,p4-quiet-demo,p4-fast-demo ;;
    1:--uart-bench-irq)
        name+=-smp-uart-bench-irq
        target=(--smp 2)
        features+=,p4-quiet-demo,p4-uart-bench
        ;;
    1:--uart-bench-poll)
        name+=-smp-uart-bench-poll
        target=(--smp 2)
        features+=,p4-quiet-demo,p4-uart-bench-poll
        ;;
    1:--hard-float)
        name+=-smp-rv32f
        triple=riscv32imafc-unknown-none-elf
        features+=,rv32f-probe
        preset=()
        target=(--smp 2 --target "$triple")
        ;;
    *) echo 'Usage: build-cumulative.sh [--smp | --single-core | --hard-float | --demo | --fast-demo | --uart-bench-irq | --uart-bench-poll]' >&2; exit 2 ;;
esac
output="$PWD/target/p4/${name#p4-}"
mkdir -p "$output"
flags_key=${triple^^}
env AX_TASK_RT_PRIORITY_LEVELS=32 FEATURES="$features" CARGO_TARGET_DIR="$output" \
    "CARGO_TARGET_${flags_key//-/_}_RUSTFLAGS=-Clink-arg=-Map=$output/$name.map" \
    cargo xtask arceos build "${preset[@]}" --package p4-io-demo \
    --config os/arceos/configs/esp32p4.toml "${target[@]}"
elf="$output/$triple/release/p4-io-demo"
if [[ $triple == riscv32imafc-unknown-none-elf ]]; then
    LC_ALL=C readelf -h "$elf" | grep 'single-float ABI'
fi
image="$output/$name.bin"
riscv64-linux-gnu-objcopy -O binary "$elf" "$image"
[[ $(od -An -tx1 -N8 "$image" | tr -d ' \n') == 1d04dbae1d04dbae ]] || {
    echo 'Missing P4 ROM direct boot magic' >&2; exit 1;
}
sha256sum -- "$image"
