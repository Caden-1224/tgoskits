//! CLINT timer access for QEMU virt.
//!
//! OpenSBI is not used on the RV32 bare-metal path, so the CLINT mtime and
//! mtimecmp registers are programmed directly. RV32 requires the low/high/low
//! write sequence for a 64-bit comparator; writing the high word last would
//! expose a transient comparator value.

use core::sync::atomic::{Ordering, fence};

use crate::config::{CLINT_BASE, TIMER_FREQUENCY};

const MTIMECMP: usize = 0x4000;
const MTIME: usize = 0xbff8;

#[inline]
fn read_u32(addr: usize) -> u32 {
    // SAFETY: the platform owns the CLINT MMIO aperture.
    unsafe { core::ptr::read_volatile(addr as *const u32) }
}

#[inline]
fn write_u32(addr: usize, value: u32) {
    // SAFETY: the platform owns the CLINT MMIO aperture.
    unsafe { core::ptr::write_volatile(addr as *mut u32, value) }
}

/// Reads the 64-bit machine timer safely on a 32-bit hart.
pub fn current_ticks() -> u64 {
    loop {
        let high = read_u32(CLINT_BASE + MTIME + 4);
        let low = read_u32(CLINT_BASE + MTIME);
        let high_again = read_u32(CLINT_BASE + MTIME + 4);
        if high == high_again {
            return ((high as u64) << 32) | low as u64;
        }
    }
}

/// Converts CLINT ticks to nanoseconds without overflowing the intermediate
/// multiplication for realistic uptimes.
pub fn ticks_to_nanos(ticks: u64) -> u64 {
    let seconds = ticks / TIMER_FREQUENCY;
    let remainder = ticks % TIMER_FREQUENCY;
    seconds
        .saturating_mul(1_000_000_000)
        .saturating_add(remainder.saturating_mul(1_000_000_000) / TIMER_FREQUENCY)
}

/// Converts nanoseconds to CLINT ticks without overflowing the intermediate
/// multiplication.
pub fn nanos_to_ticks(nanos: u64) -> u64 {
    let seconds = nanos / 1_000_000_000;
    let remainder = nanos % 1_000_000_000;
    seconds
        .saturating_mul(TIMER_FREQUENCY)
        .saturating_add(remainder.saturating_mul(TIMER_FREQUENCY) / 1_000_000_000)
}

/// Writes one 64-bit comparator value using the RV32 low/high/low sequence.
///
/// The first low write must be all ones: an intermediate comparator that is
/// only temporarily smaller than the final value would fire a spurious timer
/// interrupt if the two low writes happened to differ across a high-word
/// boundary. Writing all ones first makes the intermediate value later than
/// both the previous and the new deadline.
fn write_mtimecmp(ticks: u64) {
    let cmp = CLINT_BASE + MTIMECMP;
    let low = ticks as u32;
    let high = (ticks >> 32) as u32;

    write_u32(cmp, u32::MAX);
    fence(Ordering::SeqCst);
    write_u32(cmp + 4, high);
    fence(Ordering::SeqCst);
    write_u32(cmp, low);
}

/// Programs the next timer interrupt.
///
/// An already elapsed or sub-resolution deadline is clamped to one tick after
/// the current counter value; the trait contract forbids leaving a stale event
/// armed.
pub fn set_oneshot(deadline_ns: u64) {
    set_oneshot_ticks(nanos_to_ticks(deadline_ns));
}

/// Programs an absolute CLINT tick deadline.
///
/// An already elapsed or sub-resolution deadline is clamped to one tick after
/// the current counter value.
pub fn set_oneshot_ticks(ticks: u64) {
    let ticks = ticks.max(current_ticks().saturating_add(1));
    write_mtimecmp(ticks);
}

/// Disarms the comparator.
pub fn cancel_oneshot() {
    write_mtimecmp(u64::MAX);
}

/// The bare QEMU boot path has no firmware wall-clock source.
pub fn try_init_epoch_offset(_epoch_time_nanos: u64) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_conversion_does_not_overflow_after_thirty_minutes() {
        let ticks = 20_000_000_000; // 2000 seconds at 10 MHz
        assert_eq!(ticks_to_nanos(ticks), 2_000_000_000_000);
        assert_eq!(nanos_to_ticks(2_000_000_000_000), ticks);
    }

    #[test]
    fn conversion_rounds_down_fractional_ticks() {
        assert_eq!(nanos_to_ticks(99), 0);
        assert_eq!(nanos_to_ticks(100), 1);
        assert_eq!(ticks_to_nanos(1), 100);
    }
}
