//! Single-source CLIC probe for ESP32-P4 v3.x (TRM §2.9.2, §14.4.2 and §17).

use core::{
    arch::{asm, global_asm},
    hint::spin_loop,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use crate::{read_reg, write_reg};

const CLIC: usize = 0x2080_0000;
const TIMER_IRQ: usize = 16;
const TIMER_CLIC_CTRL: usize = CLIC + 0x1000 + 4 * TIMER_IRQ;
const TIMER_ROUTE: usize = 0x500d_60d4; // CORE0_SYSTIMER_TARGET0_INT_MAP_REG
const LEVEL: u32 = 0x3f;
const UNMASKED_THRESHOLD: u32 = 0x1f;
const TIMER_ATTR: u32 = 0xc0; // M-mode, active-high level, SHV=0 (non-vectored).
const CLIC_ENABLE: u32 = 1 << 8;

const HP_CLKRST: usize = 0x500e_6000;
const TIMER: usize = 0x500e_2000;
const TIMER_CONF: usize = TIMER;
const UNIT0_OP: usize = TIMER + 0x04;
const ALARM_HI: usize = TIMER + 0x1c;
const ALARM_LO: usize = TIMER + 0x20;
const ALARM_CONF: usize = TIMER + 0x34;
const VALUE_HI: usize = TIMER + 0x40;
const VALUE_LO: usize = TIMER + 0x44;
const ALARM_LOAD: usize = TIMER + 0x50;
const INT_ENA: usize = TIMER + 0x64;
const INT_RAW: usize = TIMER + 0x68;
const INT_CLR: usize = TIMER + 0x6c;
const TARGET0: u32 = 1;
const TARGET0_WORK: u32 = 1 << 24;
const RUN_UNIT0: u32 = (1 << 31) | (1 << 30); // Clock and UNIT0 enabled, no stall on CPU halt.
const ALARM_DELAY: u64 = 32_000; // 2 ms at the XTAL-derived 16 MHz counter rate.
const OBSERVE_TICKS: u32 = 160_000; // 10 ms, with the CLIC line left enabled.

// Relaxed is sufficient: only CPU0 accesses this count, which publishes no other memory.
// The ISR separately orders device acknowledgement with an I/O fence.
static ENTRIES: AtomicU32 = AtomicU32::new(0);

global_asm!(
    include_str!("clic.S"),
    timer_irq = const TIMER_IRQ,
    int_clr = const INT_CLR,
    target0 = const TARGET0,
    entries = sym ENTRIES,
);

unsafe extern "C" {
    fn p4_clic_entry();
}

/// Failure stages of the single-source probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ClicProbeError {
    /// This silicon revision does not use the supported CLIC layout.
    UnsupportedRevision,
    /// The alarm failed to stay pending without delivery at the mask threshold.
    MaskedAlarm,
    /// The first alarm failed to return exactly once with both pending bits cleared.
    FirstDelivery,
    /// The rearmed alarm failed to return exactly once with both pending bits cleared.
    SecondDelivery,
}

/// Verify on HP CPU0 that a pending alarm is masked at its own level, then
/// delivered exactly once per arm when unmasked. Leaves interrupts disabled.
///
/// # Safety
/// Call only once, in standalone ESP32-P4 M-mode startup with CPU1 parked and
/// interrupts disabled. This replaces `mtvec`, resets the Interrupt Matrix,
/// and takes exclusive ownership of the SYSTIMER and CPU0 CLIC.
pub unsafe fn probe_clic_timer() -> Result<(), ClicProbeError> {
    // ESP-IDF efuse_ll_get_chip_wafer_version_major: RD_MAC_SYS_2 is read-only
    // and has the same layout in hw_ver1 and hw_ver3. Never program eFuses.
    let revision = read_reg(0x5012_d04c);
    let major = ((revision >> 21) & 4) | ((revision >> 4) & 3);
    if major != 3 {
        return Err(ClicProbeError::UnsupportedRevision);
    }
    // SAFETY: Exclusive CPU0 trap setup. The entry is 64-byte aligned and preserves interrupted
    // state on the only returning path. v3.x exposes the standard mintthresh CSR.
    unsafe {
        asm!(
            "csrw mtvec, {entry}",
            "csrw 0x347, {level}",
            entry = in(reg) p4_clic_entry as *const () as usize | 3,
            level = in(reg) LEVEL,
            options(nostack),
        );
    }

    write_reg(CLIC, 3); // v3 MNLBITS=3; leave the other mode fields at zero.
    // TRM §2.9.2.6: aligned word accesses atomically cover IP/IE/ATTR/CTL.
    // IE=0 disables delivery; IP=0 clears edge pending (level pending follows the source).
    for irq in [3, 7].into_iter().chain(16..48) {
        configure_line(irq, UNMASKED_THRESHOLD, false);
    }

    // ESP-IDF hw_ver3 hp_sys_clkrst_reg.h: change only INTRMTX/SYSTIMER clock gates
    // and SYSTIMER clock select; preserve unrelated clocks and reserved fields.
    let apb_clk = HP_CLKRST + 0x1c;
    write_reg(apb_clk, read_reg(apb_clk) | (1 << 23) | (1 << 4));
    let timer_clk = HP_CLKRST + 0x98;
    write_reg(timer_clk, (read_reg(timer_clk) & !(1 << 29)) | (1 << 30)); // XTAL.
    pulse_reset(HP_CLKRST + 0xc8, 1); // Drop any matrix routes left by the boot chain.
    pulse_reset(HP_CLKRST + 0xc4, 1 << 5);

    write_reg(TIMER_CONF, RUN_UNIT0);
    write_reg(ALARM_CONF, 0); // UNIT0, one-shot.
    write_reg(INT_CLR, TARGET0);
    write_reg(INT_ENA, TARGET0);
    write_reg(TIMER_ROUTE, TIMER_IRQ as u32);
    configure_line(TIMER_IRQ, LEVEL, true);

    arm_alarm();
    // SAFETY: Only the installed alarm line is enabled. It must remain masked by mintthresh.
    unsafe { asm!("fence iorw, iorw", "csrsi mstatus, 8", options(nostack)) };
    observe();
    let result = if !alarm_pending() || ENTRIES.load(Relaxed) != 0 {
        Err(ClicProbeError::MaskedAlarm)
    } else {
        // SAFETY: The installed entry can now service the pending alarm. MIE stays on during the
        // observation windows so a stale level would retrigger, rather than being hidden by a mask.
        unsafe {
            asm!("csrw 0x347, {level}", level = in(reg) UNMASKED_THRESHOLD, options(nostack))
        };
        observe();
        if !delivered_once(1) {
            Err(ClicProbeError::FirstDelivery)
        } else {
            arm_alarm();
            observe();
            if delivered_once(2) {
                Ok(())
            } else {
                Err(ClicProbeError::SecondDelivery)
            }
        }
    };

    // SAFETY: Stop delivery before removing the only route.
    unsafe { asm!("csrci mstatus, 8", options(nostack)) };
    configure_line(TIMER_IRQ, LEVEL, false);
    write_reg(INT_ENA, 0);
    write_reg(TIMER_CONF, RUN_UNIT0);
    write_reg(INT_CLR, TARGET0);
    write_reg(TIMER_ROUTE, 0);
    result
}

fn configure_line(irq: usize, level: u32, enabled: bool) {
    write_reg(
        CLIC + 0x1000 + 4 * irq,
        (level << 24) | (TIMER_ATTR << 16) | if enabled { CLIC_ENABLE } else { 0 },
    );
}

fn pulse_reset(addr: usize, bit: u32) {
    // These are R/W reset control bits, not W1C registers; preserve other reset controls.
    let prev = read_reg(addr) & !bit;
    write_reg(addr, prev | bit);
    write_reg(addr, prev);
}

fn counter() -> u64 {
    write_reg(UNIT0_OP, 1 << 30);
    while read_reg(UNIT0_OP) & (1 << 29) == 0 {
        spin_loop();
    }
    (u64::from(read_reg(VALUE_HI)) << 32) | u64::from(read_reg(VALUE_LO))
}

fn arm_alarm() {
    write_reg(TIMER_CONF, RUN_UNIT0);
    let deadline = counter() + ALARM_DELAY;
    write_reg(ALARM_HI, (deadline >> 32) as u32 & 0xf_ffff);
    write_reg(ALARM_LO, deadline as u32);
    write_reg(ALARM_LOAD, 1);
    write_reg(TIMER_CONF, RUN_UNIT0 | TARGET0_WORK);
}

fn observe() {
    let start = counter() as u32;
    while (counter() as u32).wrapping_sub(start) < OBSERVE_TICKS {
        spin_loop();
    }
}

fn alarm_pending() -> bool {
    read_reg(INT_RAW) & TARGET0 != 0 && read_reg(TIMER_CLIC_CTRL) & 1 != 0
}

fn delivered_once(expected: u32) -> bool {
    ENTRIES.load(Relaxed) == expected
        && read_reg(INT_RAW) & TARGET0 == 0
        && read_reg(TIMER_CLIC_CTRL) & 1 == 0
}
