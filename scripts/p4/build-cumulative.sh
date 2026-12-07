#!/usr/bin/env bash
# Build only; writing flash is a separate, explicit step.
set -euo pipefail
cd "$(dirname "$0")/../.."
[[ $# == 0 ]] || { echo 'Usage: build-cumulative.sh' >&2; exit 2; }
output="$PWD/target/p4/cumulative"
mkdir -p "$output"
AX_TASK_RT_PRIORITY_LEVELS=32 FEATURES=p4-cumulative CARGO_TARGET_DIR="$output" \
    CARGO_TARGET_RISCV32IMAC_UNKNOWN_NONE_ELF_RUSTFLAGS="-Clink-arg=-Map=$output/p4-cumulative.map" \
    cargo xtask arceos build --preset qemu-riscv32 --package p4-model-demo \
    --config os/arceos/configs/esp32p4.toml
elf="$output/riscv32imac-unknown-none-elf/release/p4-model-demo"
image="$output/p4-cumulative.bin"
riscv64-linux-gnu-objcopy -O binary "$elf" "$image"
[[ $(od -An -tx1 -N8 "$image" | tr -d ' \n') == 1d04dbae1d04dbae ]] || {
    echo 'Missing P4 ROM direct boot magic' >&2; exit 1;
}
sha256sum -- "$image"
