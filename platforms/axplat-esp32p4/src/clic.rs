//! Single-source CLIC probe for ESP32-P4 v3.x (TRM §2.9.2, §14.4.2 and §17).

#[path = "clic_nested.rs"]
pub(crate) mod nested;

use core::{
    arch::{asm, global_asm},
    hint::spin_loop,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use crate::{read_reg, write_reg};

const CLIC: usize = 0x2080_0000;
pub(crate) const TIMER_IRQ: usize = 16;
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
const TARGET0_PERIOD_MODE: u32 = 1 << 30;
const RUN_UNIT0: u32 = (1 << 31) | (1 << 30); // Clock and UNIT0 enabled, no stall on CPU halt.
const SYSTIMER_HZ: u32 = 16_000_000;
const TICK_PERIOD_TICKS: u32 = SYSTIMER_HZ / 1_000;
const TICK_INTERVALS: usize = 1_000;
const SAMPLE_COUNT: usize = TICK_INTERVALS + 1;
const LATENCY_SAMPLES: usize = 256;
const ALARM_DELAY: u64 = 32_000; // 2 ms at the XTAL-derived 16 MHz counter rate.
const OBSERVE_TICKS: u32 = 160_000; // 10 ms, with the CLIC line left enabled.

// Relaxed is sufficient: only CPU0 accesses this count, which publishes no other memory.
// The ISR separately orders device acknowledgement with an I/O fence.
static ENTRIES: AtomicU32 = AtomicU32::new(0);
// The ISR is the sole writer, and the foreground reads samples only after disabling delivery.
static SAMPLES: [AtomicU32; SAMPLE_COUNT] = [const { AtomicU32::new(0) }; SAMPLE_COUNT];

global_asm!(
    include_str!("clic.S"),
    timer_irq = const TIMER_IRQ,
    int_clr = const INT_CLR,
    unit0_op = const UNIT0_OP,
    value_lo = const VALUE_LO,
    target0 = const TARGET0,
    entries = sym ENTRIES,
    samples = sym SAMPLES,
    sample_count = const SAMPLE_COUNT,
);

unsafe extern "C" {
    fn p4_clic_entry();
    fn p4_latency_entry();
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

/// Failure stages of the one-shot IRQ latency probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqLatencyError {
    /// This silicon revision does not use the supported CLIC layout.
    UnsupportedRevision,
    /// A latency sample was missing, repeated, or inconsistent with the alarm deadline.
    LatencySample {
        /// Zero-based index of the failed alarm.
        index: usize,
    },
}

/// Failure stages of the periodic tick probe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TickProbeError {
    /// This silicon revision does not use the supported CLIC layout.
    UnsupportedRevision,
    /// The periodic probe did not collect exactly the requested number of samples.
    TickCount { observed: u32 },
    /// The cycle counter did not advance during calibration.
    CycleClock,
}

/// Measured arrival intervals from the CPU cycle counter, calibrated against SYSTIMER UNIT0.
#[derive(Debug)]
pub struct TickReport {
    /// Number of consecutive measured intervals.
    pub intervals: usize,
    /// Calibrated CPU cycle frequency in Hz.
    pub cpu_hz: u64,
    /// SYSTIMER counter ticks from enabling the alarm to the last sample being observed.
    pub elapsed_timer_ticks: u32,
    /// Shortest arrival interval, in nanoseconds.
    pub min_ns: u64,
    /// Mean arrival interval, in nanoseconds.
    pub mean_ns: u64,
    /// Longest arrival interval, in nanoseconds.
    pub max_ns: u64,
    /// Counts for absolute deviations from 1 ms: <=250, <=500, <=1000, <=5000, and >5000 ns.
    pub jitter_bins: [u16; 5],
}

impl TickReport {
    /// Accept 1,000 consecutive 1 ms intervals: ±5% individually, ±1% on the mean,
    /// and an independent SYSTIMER observation window within two ticks of the expected end.
    pub fn is_stable(&self) -> bool {
        self.intervals == TICK_INTERVALS
            && self.min_ns >= 950_000
            && self.max_ns <= 1_050_000
            && (990_000..=1_010_000).contains(&self.mean_ns)
            && ((TICK_INTERVALS as u32 - 1) * TICK_PERIOD_TICKS
                ..=(TICK_INTERVALS as u32 + 3) * TICK_PERIOD_TICKS)
                .contains(&self.elapsed_timer_ticks)
    }
}

/// Verify on HP CPU0 that a pending alarm is masked at its own level, then
/// delivered exactly once per arm when unmasked. Leaves interrupts disabled.
///
/// # Safety
/// Call only once, in standalone ESP32-P4 M-mode startup with CPU1 parked and
/// interrupts disabled. This replaces `mtvec`, resets the Interrupt Matrix,
/// and takes exclusive ownership of the SYSTIMER and CPU0 CLIC.
pub unsafe fn probe_clic_timer() -> Result<(), ClicProbeError> {
    // SAFETY: The caller guarantees exclusive CPU0 startup ownership.
    if !unsafe { init_timer_irq(p4_clic_entry) } {
        return Err(ClicProbeError::UnsupportedRevision);
    }
    write_reg(ALARM_CONF, 0); // UNIT0, one-shot.
    arm_alarm();
    write_reg(INT_ENA, TARGET0);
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
    // SAFETY: This probe owns the interrupt route and timer.
    unsafe { stop_timer_irq() };
    result
}

/// Measure 1,000 consecutive periodic 1 kHz SYSTIMER interrupts on HP CPU0.
///
/// # Safety
/// Same exclusive standalone startup requirements as [`probe_clic_timer`].
/// Call only once, instead of the one-shot probe, with exclusive use of the CPU cycle
/// counter. Clears `mcountinhibit.CY` without restoring it. Leaves interrupts disabled.
pub unsafe fn probe_periodic_tick() -> Result<TickReport, TickProbeError> {
    // SAFETY: The caller guarantees exclusive CPU0 startup ownership.
    if !unsafe { init_timer_irq(p4_clic_entry) } {
        return Err(TickProbeError::UnsupportedRevision);
    }
    // SAFETY: This standalone probe owns the CPU performance counter; enable mcycle.
    unsafe { asm!("csrci mcountinhibit, 1", options(nostack)) };
    let calibration_start = counter() as u32;
    let cycle_start = cycle();
    let calibration_elapsed = loop {
        let elapsed = (counter() as u32).wrapping_sub(calibration_start);
        if elapsed >= SYSTIMER_HZ / 10 {
            break elapsed;
        }
    };
    let calibration_cycles = cycle().wrapping_sub(cycle_start);
    let cpu_hz =
        u64::from(calibration_cycles) * u64::from(SYSTIMER_HZ) / u64::from(calibration_elapsed);
    if cpu_hz == 0 {
        // SAFETY: This probe owns the interrupt route and timer.
        unsafe { stop_timer_irq() };
        return Err(TickProbeError::CycleClock);
    }

    // TRM §17.7.3: select UNIT0, load the period with PERIOD_MODE clear, then set it.
    // The hardware reloads the comparator without any rearm work in the ISR.
    write_reg(ALARM_CONF, TICK_PERIOD_TICKS);
    write_reg(ALARM_LOAD, 1);
    write_reg(ALARM_CONF, TARGET0_PERIOD_MODE | TICK_PERIOD_TICKS);
    let start = counter() as u32;
    write_reg(TIMER_CONF, RUN_UNIT0 | TARGET0_WORK);
    write_reg(INT_ENA, TARGET0);
    // SAFETY: Only the installed level-triggered timer route is enabled.
    unsafe {
        asm!(
            "csrw 0x347, {level}", "fence iorw, iorw", "csrsi mstatus, 8",
            level = in(reg) UNMASKED_THRESHOLD, options(nostack),
        )
    };
    let elapsed_timer_ticks = loop {
        let elapsed = (counter() as u32).wrapping_sub(start);
        if ENTRIES.load(Relaxed) as usize >= SAMPLE_COUNT || elapsed >= 2 * SYSTIMER_HZ {
            break elapsed;
        }
    };
    // SAFETY: Stop delivery before examining samples written by the ISR.
    unsafe { stop_timer_irq() };
    let observed = ENTRIES.load(Relaxed);
    if observed as usize != SAMPLE_COUNT {
        return Err(TickProbeError::TickCount { observed });
    }

    let mut previous = SAMPLES[0].load(Relaxed);
    let mut min = u32::MAX;
    let mut max = 0;
    let mut sum = 0_u64;
    let mut jitter_bins = [0; 5];
    let to_ns = |cycles: u64| cycles * 1_000_000_000 / cpu_hz;
    for sample in &SAMPLES[1..] {
        let current = sample.load(Relaxed);
        let delta = current.wrapping_sub(previous);
        previous = current;
        min = min.min(delta);
        max = max.max(delta);
        sum += u64::from(delta);
        let deviation = to_ns(u64::from(delta)).abs_diff(1_000_000);
        let bin = [250, 500, 1_000, 5_000].partition_point(|&limit| deviation > limit);
        jitter_bins[bin] += 1;
    }
    Ok(TickReport {
        intervals: TICK_INTERVALS,
        cpu_hz,
        elapsed_timer_ticks,
        min_ns: to_ns(u64::from(min)),
        mean_ns: (u128::from(sum) * 1_000_000_000 / (u128::from(cpu_hz) * TICK_INTERVALS as u128))
            as u64,
        max_ns: to_ns(u64::from(max)),
        jitter_bins,
    })
}

/// Measures one-shot alarm deadline to the ISR's early UNIT0 latch, in 16 MHz ticks.
///
/// # Safety
/// Same exclusive startup and cycle-counter requirements as [`probe_periodic_tick`].
/// Leaves interrupts disabled.
pub unsafe fn probe_timer_latency() -> Result<[u32; LATENCY_SAMPLES], IrqLatencyError> {
    // SAFETY: The caller owns CPU0 and both counters. The alternate vector timestamps UNIT0.
    if !unsafe { init_timer_irq(p4_latency_entry) } {
        return Err(IrqLatencyError::UnsupportedRevision);
    }
    write_reg(ALARM_CONF, 0);
    write_reg(INT_ENA, TARGET0);
    // SAFETY: This probe owns mcycle and the installed timer route; MIE is still disabled.
    unsafe {
        asm!("csrci mcountinhibit, 1", "csrw 0x347, {level}",
             level = in(reg) UNMASKED_THRESHOLD, options(nostack));
    }
    let result = (|| {
        let mut samples = [0; LATENCY_SAMPLES];
        for (index, sample) in samples.iter_mut().enumerate() {
            write_reg(TIMER_CONF, RUN_UNIT0);
            let deadline = counter() + ALARM_DELAY;
            load_alarm(deadline);
            let start = cycle();
            // SAFETY: Only TARGET0 can fire. Foreground must not latch UNIT0 with MIE set.
            unsafe { asm!("fence iorw, iorw", "csrsi mstatus, 8", options(nostack)) };
            while ENTRIES.load(Relaxed) == index as u32 && cycle().wrapping_sub(start) < 50_000_000
            {
                spin_loop();
            }
            // SAFETY: The alarm is one-shot. Mask before the next foreground latch.
            unsafe { asm!("csrci mstatus, 8", options(nostack)) };
            *sample = SAMPLES[index].load(Relaxed).wrapping_sub(deadline as u32);
            if !delivered_once(index as u32 + 1) || u64::from(*sample) >= ALARM_DELAY {
                return Err(IrqLatencyError::LatencySample { index });
            }
        }
        Ok(samples)
    })();
    // SAFETY: This probe still exclusively owns the route.
    unsafe { stop_timer_irq() };
    result
}

fn cycle() -> u32 {
    let cycles;
    // SAFETY: Reading mcycle in M-mode has no side effects.
    unsafe { asm!("csrr {cycles}, mcycle", cycles = out(reg) cycles, options(nostack)) };
    cycles
}

/// Configure the single timer route with MIE off and its level masked.
///
/// # Safety
/// Call on HP CPU0 in ESP32-P4 M-mode startup with MIE off, CPU1 parked, and exclusive
/// ownership of the CLIC, Interrupt Matrix and SYSTIMER.
unsafe fn init_timer_irq(entry: unsafe extern "C" fn()) -> bool {
    if !crate::supported_revision() {
        return false;
    }
    // SAFETY: Exclusive CPU0 trap setup. The entry is 64-byte aligned and preserves interrupted
    // state on the only returning path. v3.x exposes the standard mintthresh CSR.
    unsafe {
        asm!(
            "csrw mtvec, {entry}",
            "csrw 0x347, {level}",
            entry = in(reg) entry as usize | 3,
            level = in(reg) LEVEL,
            options(nostack),
        );
    }

    setup_timer_route();
    configure_line(TIMER_IRQ, LEVEL, true);
    true
}

// CPU0 boot only: no IRQ delivery until the caller publishes its trap route.
pub(crate) fn setup_timer_route() {
    reset_local_lines();

    // ESP-IDF hw_ver3 hp_sys_clkrst_reg.h: change only INTRMTX/SYSTIMER clock gates
    // and SYSTIMER clock select; preserve unrelated clocks and reserved fields.
    let apb_clk = HP_CLKRST + 0x1c;
    write_reg(apb_clk, read_reg(apb_clk) | (1 << 23) | (1 << 4));
    let timer_clk = HP_CLKRST + 0x98;
    write_reg(timer_clk, (read_reg(timer_clk) & !(1 << 29)) | (1 << 30)); // XTAL.
    pulse_reset(HP_CLKRST + 0xc8, 1); // Drop any matrix routes left by the boot chain.
    pulse_reset(HP_CLKRST + 0xc4, 1 << 5);

    write_reg(TIMER_CONF, RUN_UNIT0);
    crate::boot_probe::mark_start(counter());
    write_reg(INT_ENA, 0);
    write_reg(INT_CLR, TARGET0);
    write_reg(TIMER_ROUTE, TIMER_IRQ as u32);
    #[cfg(feature = "smp")]
    write_reg(0x500d_68d8, TIMER_IRQ as u32); // CORE1_SYSTIMER_TARGET1_INT_MAP_REG
}

pub(crate) fn reset_local_lines() {
    write_reg(CLIC, 3); // v3 MNLBITS=3; leave the other mode fields at zero.
    // Aligned word updates cover IP/IE/ATTR/CTL. Level pending follows the source.
    for irq in [3, 7].into_iter().chain(16..48) {
        configure_line(irq, UNMASKED_THRESHOLD, false);
    }
}

#[cfg(feature = "arceos")]
pub(crate) fn set_local_line(irq: usize, enabled: bool) {
    configure_line(irq, LEVEL, enabled);
}

// At 16 MHz a one-tick lead expires before the comparator writes and IRQ
// return finish. Repeated overdue ticks can then starve both runnable tasks.
// Reserve 100 us for forward progress, leaving later deadlines unchanged.
#[cfg(feature = "arceos")]
fn runtime_alarm_deadline(deadline: u64) -> u64 {
    const MIN_LEAD_TICKS: u64 = SYSTIMER_HZ as u64 / 10_000;
    deadline.max(counter() + MIN_LEAD_TICKS)
}

#[cfg(all(feature = "arceos", not(feature = "smp")))]
pub(crate) fn program_oneshot(deadline: u64) {
    write_reg(TIMER_CONF, RUN_UNIT0);
    write_reg(INT_CLR, TARGET0);
    write_reg(ALARM_CONF, 0);
    load_alarm(runtime_alarm_deadline(deadline));
    write_reg(INT_ENA, TARGET0);
}

#[cfg(all(feature = "arceos", not(feature = "smp")))]
pub(crate) fn cancel_oneshot() {
    write_reg(TIMER_CONF, RUN_UNIT0);
    write_reg(INT_ENA, 0);
    write_reg(INT_CLR, TARGET0);
}

/// Shared SYSTIMER registers and the UNIT0 snapshot are serialized by the caller.
/// Each hart uses one comparator and both comparators read the same UNIT0 timebase.
#[cfg(feature = "smp")]
pub(crate) fn update_oneshot(cpu: usize, deadline: Option<u64>) {
    debug_assert!(cpu < 2);
    let bit = 1 << cpu;
    let work = TARGET0_WORK >> cpu;
    let config = read_reg(TIMER_CONF) & !work;
    let enable = read_reg(INT_ENA) & !bit;
    write_reg(TIMER_CONF, config);
    write_reg(INT_ENA, enable);
    write_reg(INT_CLR, bit);
    if let Some(deadline) = deadline {
        let deadline = runtime_alarm_deadline(deadline);
        write_reg(ALARM_CONF + 4 * cpu, 0); // UNIT0, one-shot.
        write_reg(ALARM_HI + 8 * cpu, (deadline >> 32) as u32 & 0xf_ffff);
        write_reg(ALARM_LO + 8 * cpu, deadline as u32);
        write_reg(ALARM_LOAD + 4 * cpu, 1);
        write_reg(TIMER_CONF, config | work);
        write_reg(INT_ENA, enable | bit);
    }
}

/// Disable delivery and release the selected timer route.
///
/// # Safety
/// Call on HP CPU0 in M-mode, outside the ISR, while still owning the route installed by
/// `init_timer_irq`. Clears MIE before touching the controller or timer.
unsafe fn stop_timer_irq() {
    // SAFETY: Stop delivery before removing the only route.
    unsafe { asm!("csrci mstatus, 8", options(nostack)) };
    configure_line(TIMER_IRQ, LEVEL, false);
    write_reg(INT_ENA, 0);
    write_reg(TIMER_CONF, RUN_UNIT0);
    write_reg(INT_CLR, TARGET0);
    write_reg(TIMER_ROUTE, 0);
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

pub(crate) fn counter() -> u64 {
    write_reg(UNIT0_OP, 1 << 30);
    while read_reg(UNIT0_OP) & (1 << 29) == 0 {
        spin_loop();
    }
    (u64::from(read_reg(VALUE_HI)) << 32) | u64::from(read_reg(VALUE_LO))
}

fn arm_alarm() {
    write_reg(TIMER_CONF, RUN_UNIT0);
    load_alarm(counter() + ALARM_DELAY);
}

fn load_alarm(deadline: u64) {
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
