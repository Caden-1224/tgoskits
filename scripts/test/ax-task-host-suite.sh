#!/usr/bin/env bash
# One-click host-test regression for the scheduler primitives used by the
# real-time direction.
#
# Raw cargo test is deliberate: AGENTS.md §2.1 requires cargo xtask when the
# task tool has an entry, but cargo xtask test has no per-package selector and
# ax-task is not in scripts/test/std_crates.csv. Ticket 28 explicitly defines
# this package's host-test entry as cargo test -p ax-task --features host-test;
# the explicit targets below are therefore the project-approved special case.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
cd "$ROOT"

echo "== ax-task host lib tests (unit tests + inline loom models) =="
cargo test -p ax-task --features host-test --lib

echo "== ax-task explicit host targets =="
cargo test -p ax-task --features host-test \
  --test fair_hrtick \
  --test fair_nohz_state \
  --test lifecycle_state \
  --test pi_mutex_entry \
  --test priority_wait_order \
  --test queue_isr_loom \
  --test rt_priority_order \
  --test host_sync_blocking
