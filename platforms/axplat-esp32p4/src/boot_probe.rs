//! Boot-phase marks on the SYSTIMER UNIT0 timebase.
//!
//! UNIT0 is reset and started in `setup_timer_route`. The first mark is taken
//! immediately afterwards, so every value is comparable across cold starts on
//! one board. ROM/loader work before that clock is owned cannot be measured on
//! this timebase; the host-side reset-to-first-byte interval covers it instead.

use core::sync::atomic::{AtomicU64, Ordering};

const UNSET: u64 = u64::MAX;
const TICKS_PER_NS_DEN: u64 = 2; // 16 MHz => 62.5 ns per tick.
const TICKS_PER_NS_NUM: u64 = 125;

static START_TICKS: AtomicU64 = AtomicU64::new(UNSET);
static INIT_EARLY_TICKS: AtomicU64 = AtomicU64::new(UNSET);
static INIT_LATER_TICKS: AtomicU64 = AtomicU64::new(UNSET);

pub(crate) fn mark_start(ticks: u64) {
    START_TICKS.store(ticks, Ordering::Release);
}

#[cfg(feature = "arceos")]
pub(crate) fn mark_init_early_end() {
    let ticks = crate::clic::counter();
    INIT_EARLY_TICKS.store(ticks, Ordering::Release);
}

#[cfg(feature = "arceos")]
pub(crate) fn mark_init_later_end() {
    let ticks = crate::clic::counter();
    INIT_LATER_TICKS.store(ticks, Ordering::Release);
}

fn ticks_to_ns(ticks: u64) -> u64 {
    ticks.saturating_mul(TICKS_PER_NS_NUM) / TICKS_PER_NS_DEN
}

fn elapsed_ticks(mark: u64) -> Option<u64> {
    let start = START_TICKS.load(Ordering::Acquire);
    (start != UNSET && mark != UNSET).then(|| mark.saturating_sub(start))
}

/// Nanoseconds since UNIT0 was started for this boot.
pub fn boot_elapsed_ns() -> u64 {
    #[cfg(feature = "arceos")]
    {
        let start = START_TICKS.load(Ordering::Acquire);
        if start == UNSET {
            return 0;
        }
        ticks_to_ns(crate::runtime::current_ticks().saturating_sub(start))
    }
    #[cfg(not(feature = "arceos"))]
    {
        0
    }
}

/// End of `init_early` relative to the boot start.
pub fn boot_init_early_ns() -> Option<u64> {
    elapsed_ticks(INIT_EARLY_TICKS.load(Ordering::Acquire)).map(ticks_to_ns)
}

/// End of `init_later` relative to the boot start.
pub fn boot_init_later_ns() -> Option<u64> {
    elapsed_ticks(INIT_LATER_TICKS.load(Ordering::Acquire)).map(ticks_to_ns)
}
