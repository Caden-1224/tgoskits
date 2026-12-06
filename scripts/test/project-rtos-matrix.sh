#!/usr/bin/env bash
# One-click regression for the RTOS project's verification layers.
#
#   host  ax-task / freertos-shim / ax-runtime host suites, text model and UART parser tests
#   build compile the ESP32-P4 model demo for riscv32imac (no hardware)
#   loom  ax-task inline loom models + queue ISR loom model
#   qemu  every QEMU RV32 bare-metal and ArceOS check
#   p4    build, flash and observe the requested ESP32-P4 probes (hardware)
#
# Usage:
#   scripts/test/project-rtos-matrix.sh                 # host + loom + qemu
#   scripts/test/project-rtos-matrix.sh host build loom # selected layers
#   P4_PORT=COM5 scripts/test/project-rtos-matrix.sh p4 # real board
#   P4_PORT=COM5 P4_PROBES="sched" scripts/test/project-rtos-matrix.sh all
#
# The p4 layer only runs when P4_PORT is set. Hosted CI runs host and qemu:
# the host suite already executes every inline loom model plus queue_isr_loom,
# so running the focused `loom` layer again in CI would only duplicate the same
# models. The `loom` layer stays available for local focused diagnosis.
#
# ax-task is not in scripts/test/std_crates.csv and ticket 28 defines
# `scripts/test/ax-task-host-suite.sh` as its approved entry. ax-runtime is in
# the whitelist, but `cargo xtask test --since` cannot select a fixed package
# for this always-on matrix; ticket 22 records the raw host-test command as the
# project-approved matrix entry (see project/docs/design/verification.md).
set -euo pipefail

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$root"

usage() {
    cat >&2 <<'EOF'
Usage: scripts/test/project-rtos-matrix.sh [host|build|loom|qemu|p4|all]...

  host  host-test semantics (ax-task, freertos-shim, ax-runtime, text model, P4 UART parser)
  build compile the ESP32-P4 model demo for riscv32imac (no hardware)
  loom  loom protocol models (ax-task lib filter + queue_isr_loom)
  qemu  QEMU RV32 boot, trap, context-switch and ArceOS checks
  p4    P4 board probes; requires P4_PORT (for example P4_PORT=COM5)
  all   host + loom + qemu, plus p4 when P4_PORT is set

Environment:
  P4_PORT    Serial port for the p4 layer (COM5, /dev/ttyUSB0, ...)
  P4_PROBES  Space-separated probes; default "hello clic tick sched"
  ESPFLASH   espflash binary, useful for espflash.exe under WSL
EOF
}

run_host() {
    echo "==> host layer: ax-task host suite"
    "$root/scripts/test/ax-task-host-suite.sh"
    echo "==> host layer: freertos-shim host suite"
    cargo test -p freertos-shim --features host-test --lib
    echo "==> host layer: ax-runtime host suite"
    cargo test -p ax-runtime --features host-test
    echo "==> host layer: text intent model golden tests"
    python3 -m unittest discover -s tools/text-intent-model/tests -t tools/text-intent-model
    (
        echo "==> host layer: P4 UART line protocol tests"
        local tmp
        tmp=$(mktemp -d)
        trap 'rm -rf -- "$tmp"' EXIT
        # The bare-metal app has no host Cargo test harness; compile only its pure parser.
        rustc --edition=2024 --test apps/arceos/p4-model-demo/src/line.rs -o "$tmp/line-test"
        "$tmp/line-test"
    )
}

run_build() {
    echo "==> build layer: ESP32-P4 model demo"
    cargo xtask arceos build --preset qemu-riscv32 --package p4-model-demo \
        --config os/arceos/configs/esp32p4.toml
}

run_loom() {
    echo "==> loom layer: ax-task inline models"
    cargo test -p ax-task --features host-test --lib loom
    echo "==> loom layer: queue ISR models"
    cargo test -p ax-task --features host-test --test queue_isr_loom
}

run_qemu() {
    echo "==> qemu layer: QEMU RV32 batch"
    "$root/scripts/riscv32/check-all.sh"
    "$root/scripts/riscv32/check-qemu-rv32-queue-irq.sh"
}

run_p4() {
    if [[ -z ${P4_PORT:-} ]]; then
        echo "p4 layer requires P4_PORT (for example P4_PORT=COM5)" >&2
        exit 2
    fi
    for probe in ${P4_PROBES:-hello clic tick sched}; do
        echo "==> p4 layer: probe $probe"
        P4_PROBE="$probe" "$root/scripts/p4/hello.sh" flash "$P4_PORT"
        P4_PROBE="$probe" "$root/scripts/p4/hello.sh" check "$P4_PORT"
    done
}

run_all() {
    run_host
    run_build
    run_loom
    run_qemu
    if [[ -n ${P4_PORT:-} ]]; then
        run_p4
    else
        echo "p4 layer skipped: set P4_PORT to flash a real board" >&2
    fi
}

[[ $# -gt 0 ]] || set -- all
for layer in "$@"; do
    case "$layer" in
        host) run_host ;;
        build) run_build ;;
        loom) run_loom ;;
        qemu) run_qemu ;;
        p4) run_p4 ;;
        all) run_all ;;
        -h|--help|help) usage; exit 0 ;;
        *) usage; exit 2 ;;
    esac
done

echo "project RTOS matrix: $* passed"
