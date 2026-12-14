//! Two-source nested CLIC experiment on ESP32-P4 v3.x, isolated from the kernel trap path.

use core::{
    arch::{asm, global_asm},
    fmt::Write,
    hint::spin_loop,
    sync::atomic::{AtomicU32, Ordering::Relaxed},
};

use super::{
    ALARM_CONF, ALARM_DELAY, CLIC, INT_CLR, INT_ENA, INT_RAW, LEVEL, RUN_UNIT0, TARGET0, TIMER,
    TIMER_CLIC_CTRL, TIMER_CONF, TIMER_IRQ, UNIT0_OP, UNMASKED_THRESHOLD, VALUE_HI, VALUE_LO,
    configure_line, cycle, init_timer_irq, load_alarm, read_reg, stop_timer_irq, write_reg,
};

// SYSTIMER TARGET0 and TARGET1 are separate Matrix sources and CLIC lines (TRM §14.4.2,
// §17.7.2). With MNLBITS=3, the upper three CTL bits encode level (TRM Table 2.9-2).
const LOW_LEVEL: u32 = LEVEL;
const HIGH_LEVEL: u32 = 0x7f;
const HIGH_IRQ: usize = 17;
const HIGH_ROUTE: usize = 0x500d_60d8;
const HIGH_CLIC_CTRL: usize = CLIC + 0x1000 + 4 * HIGH_IRQ;
const TARGET1: u32 = 1 << 1;
const TARGET1_WORK: u32 = 1 << 23;
const TARGET1_HI: usize = TIMER + 0x24;
const TARGET1_LO: usize = TIMER + 0x28;
const TARGET1_CONF: usize = TIMER + 0x38;
const COMP1_LOAD: usize = TIMER + 0x54;
const TARGETS: u32 = TARGET0 | TARGET1;
const HIGH_DELAY: u64 = 1_600; // 100 µs at 16 MHz.
const LOW_ITERATIONS: u32 = 131_072;
const HIGH_SAMPLE_LIMIT: u32 = 16_000_000; // 1 s of UNIT0 ticks; rejects a pre-deadline latch.
const WAIT_CYCLES: u32 = 16_000_000;
const QUIET_CYCLES: u32 = 32_768;
const SAMPLES: usize = 32;
const BINS: [u32; 12] = [
    4, 16, 64, 256, 1_024, 4_096, 16_384, 65_536, 131_072, 155_648, 163_840, 196_608,
];

const MIE: u32 = 1 << 3;
const INTERRUPT: u32 = 1 << 31;
const PREV_M_MODE: u32 = 3 << 28;
const MPIE: u32 = 1 << 27;
const LOW_ENTER: u32 = 1;
const HIGH_ENTER: u32 = 2;
const HIGH_LEAVE: u32 = 3;
const LOW_LEAVE: u32 = 4;
const LOW_ONLY_TRACE: u32 = 0x14;
const NESTED_TRACE: u32 = 0x1234;
const MASKED_TRACE: u32 = 0x1423;

// Only CPU0 touches these words. Trial setup and every trace/snapshot update run with
// MIE clear; the low ISR opens its nesting window only during the fixed instruction loop.
// Relaxed atomics suffice for communication on this hart without aliasing interrupted code.
static TRACE: AtomicU32 = AtomicU32::new(0);
static TRIAL_THRESHOLD: AtomicU32 = AtomicU32::new(0);
static HIGH_DEADLINE: AtomicU32 = AtomicU32::new(0);
static HIGH_LATCH: AtomicU32 = AtomicU32::new(0);
static LOW_EXIT_PENDING: AtomicU32 = AtomicU32::new(0);
static SNAPSHOTS: [[AtomicU32; 4]; 3] = [const { [const { AtomicU32::new(0) }; 4] }; 3];

// The vector saves its return CSRs, caller-saved integer state, and (for an
// F-enabled target) FP state. Dispatch never switches stacks here.
global_asm!(
    include_str!("../../rv32-f-trap.S"),
    include_str!("clic_nested.S"),
    ".purgem save_trap_fp", ".purgem restore_trap_fp",
    fp_enabled = const cfg!(target_feature = "f") as usize,
    dispatch = sym dispatch,
);

unsafe extern "C" {
    fn p4_clic_nested_entry();
}

/// Failure stages of the bare nested CLIC experiment.
#[derive(Debug)]
pub enum ClicNestedError {
    /// The silicon does not use the supported v3.x CLIC layout.
    UnsupportedRevision,
    /// The interrupt order, machine state, pending flags, or deadline check failed.
    InvalidTrial,
    /// The report could not be written.
    Output(core::fmt::Error),
}

impl From<core::fmt::Error> for ClicNestedError {
    fn from(error: core::fmt::Error) -> Self {
        Self::Output(error)
    }
}

/// Compare preempting and threshold-masked TARGET1 interrupts under the same low ISR workload.
/// Writes the observed trace, CSR snapshots and timing distribution to `log` with MIE disabled.
///
/// # Safety
/// Call only once at standalone ESP32-P4 HP CPU0 M-mode startup with MIE disabled, CPU1
/// parked, a valid ABI stack, and exclusive ownership of the CLIC, trap vector, Interrupt
/// Matrix, SYSTIMER and `mcycle`. The probe replaces the vector and resets/reconfigures
/// the peripherals without restoring the boot configuration. It leaves MIE disabled.
pub unsafe fn probe_clic_nested(log: &mut impl Write) -> Result<(), ClicNestedError> {
    // SAFETY: Standalone CPU0 startup ownership excludes IRQ delivery and concurrent devices.
    if !unsafe { init_timer_irq(p4_clic_nested_entry) } {
        return Err(ClicNestedError::UnsupportedRevision);
    }
    // SAFETY: The probe has exclusive access to mcycle, used only for bounded waits.
    unsafe { asm!("csrci mcountinhibit, 1", options(nostack)) };
    write_reg(ALARM_CONF, 0);
    write_reg(TARGET1_CONF, 0); // Both comparators are one-shot on UNIT0.
    write_reg(HIGH_ROUTE, HIGH_IRQ as u32);
    configure_line(HIGH_IRQ, HIGH_LEVEL, true);
    write_reg(INT_ENA, TARGETS);

    let result = measure(log, UNMASKED_THRESHOLD).and_then(|()| measure(log, HIGH_LEVEL));

    configure_line(HIGH_IRQ, HIGH_LEVEL, false);
    write_reg(HIGH_ROUTE, 0);
    write_reg(INT_CLR, TARGET1);
    // SAFETY: Trials finish with MIE clear, and the probe still owns its installed routes.
    unsafe { stop_timer_irq() };
    result
}

/// Run the two-source experiment before ArceOS takes ownership of IRQ delivery.
///
/// # Safety
/// CPU0 must be in M-mode with MIE clear, CPU1 parked, and a valid ABI stack. The
/// caller must own the vector, counters, CLIC, matrix and timer, and reinstall the
/// runtime vector and threshold before enabling runtime IRQs after a successful trial.
#[cfg(feature = "cumulative-nested-probe")]
pub(crate) unsafe fn run_boot_probe() {
    struct Uart;
    impl Write for Uart {
        fn write_str(&mut self, message: &str) -> core::fmt::Result {
            crate::write_bytes(message.as_bytes());
            Ok(())
        }
    }
    #[cfg(not(feature = "quiet-demo"))]
    crate::write_bytes(b"P4_CLIC_NESTED_START\r\n");
    // The trial uses mcycle for watchdog bounds; don't pass this configuration into ArceOS.
    let inhibit: u32;
    // SAFETY: As the only hart using these counters, the boot probe can borrow mcycle.
    unsafe { asm!("csrr {inhibit}, mcountinhibit", inhibit = out(reg) inhibit, options(nostack)) };
    // SAFETY: This runs before the runtime owns the timer or trap vector, with CPU1 parked.
    let result = unsafe { probe_clic_nested(&mut Uart) };
    // SAFETY: No runtime counter owner is active yet.
    unsafe { asm!("csrw mcountinhibit, {inhibit}", inhibit = in(reg) inhibit, options(nostack)) };
    if let Err(error) = result {
        let _ = writeln!(Uart, "P4_CLIC_NESTED_FAILED: {error:?}\r");
        loop {
            spin_loop();
        }
    }
    crate::write_bytes(b"P4_CLIC_NESTED_OK\r\n");
}

fn measure(log: &mut impl Write, threshold: u32) -> Result<(), ClicNestedError> {
    let mode = if threshold == HIGH_LEVEL {
        "masked"
    } else {
        "nested"
    };
    let (mut min, mut max, mut bins) = (u32::MAX, 0, [0; BINS.len() + 1]);
    for index in 0..SAMPLES {
        let (valid, elapsed, before_unmask, foreground) = trial(threshold);
        if !valid || (index == 0 && !cfg!(feature = "quiet-demo")) {
            writeln!(
                log,
                "P4_CLIC_NESTED_TRACE mode={mode} sample={index} low_exit_pending={} \
                 before_unmask={before_unmask:x} trace={:x} csr_low_enter={:08x?} \
                 csr_high_enter={:08x?} csr_low_leave={:08x?} csr_foreground={foreground:08x?}\r",
                LOW_EXIT_PENDING.load(Relaxed),
                TRACE.load(Relaxed),
                snapshot(0),
                snapshot(1),
                snapshot(2),
            )?;
        }
        if !valid {
            return Err(ClicNestedError::InvalidTrial);
        }
        min = min.min(elapsed);
        max = max.max(elapsed);
        bins[BINS.partition_point(|&end| elapsed > end)] += 1;
    }
    if !cfg!(feature = "quiet-demo") {
        writeln!(
            log,
            "P4_CLIC_NESTED_TIMING mode={mode} samples={SAMPLES} hz=16000000 min_ticks={min} \
             max_ticks={max} bins_le_ticks={BINS:?} counts={bins:?}\r"
        )?;
    }
    Ok(())
}

fn trial(threshold: u32) -> (bool, u32, u32, [u32; 4]) {
    let masked = threshold == HIGH_LEVEL;
    TRACE.store(0, Relaxed);
    TRIAL_THRESHOLD.store(threshold, Relaxed);
    for sample in &SNAPSHOTS {
        for field in sample {
            field.store(0, Relaxed);
        }
    }
    set_threshold(UNMASKED_THRESHOLD);
    write_reg(TIMER_CONF, RUN_UNIT0);
    load_alarm(latch_counter() + ALARM_DELAY);
    // SAFETY: Only the two installed routes are enabled. Neither the foreground nor
    // the low ISR latches UNIT0 with MIE enabled.
    unsafe { asm!("fence iorw, iorw", "csrsi mstatus, 8", options(nostack)) };
    let expected = if masked { MASKED_TRACE } else { NESTED_TRACE };
    let first = if masked { LOW_ONLY_TRACE } else { expected };
    let mut valid = wait_for_trace(first);
    let before_unmask = TRACE.load(Relaxed);
    let foreground = read_csrs();
    // After the low mret, MIL is zero and MIE is restored. In the negative control,
    // TARGET1 must still be pending both in the device and the CLIC at this point.
    valid &= before_unmask == first
        && foreground[1] >> 24 == 0
        && foreground[2] & 0xff == threshold
        && foreground[3] & MIE != 0;
    if masked {
        valid &= LOW_EXIT_PENDING.load(Relaxed) != 0 && high_pending();
        set_threshold(UNMASKED_THRESHOLD);
        valid &= wait_for_trace(expected);
    }
    let start = cycle();
    while cycle().wrapping_sub(start) < QUIET_CYCLES {
        spin_loop();
    }
    // Check the foreground state after the last mret in both modes, before masking delivery.
    let returned = read_csrs();
    valid &= returned[1] >> 24 == 0
        && returned[2] & 0xff == UNMASKED_THRESHOLD
        && returned[3] & MIE != 0;
    // SAFETY: End the observation window, leaving the trap vector valid until cleanup.
    unsafe { asm!("csrci mstatus, 8", options(nostack)) };

    let elapsed = HIGH_LATCH
        .load(Relaxed)
        .wrapping_sub(HIGH_DEADLINE.load(Relaxed));
    let previous = if masked { 0 } else { LOW_LEVEL };
    let low = snapshot(0);
    let high = snapshot(1);
    let resume = snapshot(2);
    valid &= TRACE.load(Relaxed) == expected
        && matches_entry(low, TIMER_IRQ, LOW_LEVEL, 0)
        && matches_entry(high, HIGH_IRQ, HIGH_LEVEL, previous)
        && resume[1] >> 24 == LOW_LEVEL
        && resume[2] & 0xff == threshold
        && resume[3] & MIE != 0
        && read_reg(INT_RAW) & TARGETS == 0
        && (read_reg(TIMER_CLIC_CTRL) | read_reg(HIGH_CLIC_CTRL)) & 1 == 0
        && LOW_EXIT_PENDING.load(Relaxed) == u32::from(masked)
        && elapsed < HIGH_SAMPLE_LIMIT;
    (valid, elapsed, before_unmask, foreground)
}

fn matches_entry(sample: [u32; 4], irq: usize, level: u32, previous: u32) -> bool {
    // Check the defined mcause fields only; MINHV must be zero for non-vectored delivery.
    const CAUSE_MASK: u32 = 0xf8ff_003f;
    sample[0] & CAUSE_MASK == INTERRUPT | PREV_M_MODE | MPIE | (previous << 16) | irq as u32
        && sample[1] >> 24 == level
        && sample[2] & 0xff == UNMASKED_THRESHOLD
        && sample[3] & MIE == 0
}

fn wait_for_trace(expected: u32) -> bool {
    let start = cycle();
    while cycle().wrapping_sub(start) < WAIT_CYCLES {
        if TRACE.load(Relaxed) == expected {
            return true;
        }
        spin_loop();
    }
    false
}

fn high_pending() -> bool {
    read_reg(INT_RAW) & TARGET1 != 0 && read_reg(HIGH_CLIC_CTRL) & 1 != 0
}

extern "C" fn dispatch(cause: u32) {
    let irq = (cause & 0x3f) as usize;
    match (cause & INTERRUPT != 0, irq, TRACE.load(Relaxed)) {
        (true, TIMER_IRQ, 0) => low_handler(),
        (true, HIGH_IRQ, LOW_ENTER | LOW_ONLY_TRACE) => high_handler(),
        _ => abort_probe(b"unexpected trap"),
    }
}

fn low_handler() {
    mark(LOW_ENTER);
    save_snapshot(0, read_csrs());
    acknowledge(TARGET0);
    set_threshold(TRIAL_THRESHOLD.load(Relaxed));

    let deadline = latch_counter() + HIGH_DELAY;
    HIGH_DEADLINE.store(deadline as u32, Relaxed);
    write_reg(TARGET1_HI, (deadline >> 32) as u32 & 0xf_ffff);
    write_reg(TARGET1_LO, deadline as u32);
    write_reg(COMP1_LOAD, 1);
    write_reg(TIMER_CONF, RUN_UNIT0 | TARGET1_WORK);
    if latch_counter() >= deadline {
        abort_probe(b"TARGET1 deadline passed during arming");
    }

    let (previous_status, fp_ok): (u32, u32);
    // SAFETY: Only the high route can nest. On RV32F, keep a caller-saved FP
    // sentinel live across the window, then put the compiler's FP state back.
    unsafe {
        asm!(
            ".if {fp_enabled}",
            "fmv.x.w {saved_fp}, ft0",
            "li {fp_ok}, 0x3f800000",
            "fmv.w.x ft0, {fp_ok}",
            "li {fp_ok}, 0x21",
            "fscsr {saved_fcsr}, {fp_ok}",
            ".endif",
            "fence iorw, iorw",
            "csrsi mstatus, 8",
            "2: addi {remaining}, {remaining}, -1",
            "bnez {remaining}, 2b",
            "csrrci {previous_status}, mstatus, 8",
            "li {fp_ok}, 1",
            ".if {fp_enabled}",
            "frcsr {observed}",
            "xori {observed}, {observed}, 0x21",
            "bnez {observed}, 3f",
            "fmv.x.w {observed}, ft0",
            "li {fp_ok}, 0x3f800000",
            "xor {observed}, {observed}, {fp_ok}",
            "3: seqz {fp_ok}, {observed}",
            "fmv.w.x ft0, {saved_fp}",
            "fscsr {saved_fcsr}",
            ".endif",
            fp_enabled = const cfg!(target_feature = "f") as usize,
            remaining = inout(reg) LOW_ITERATIONS => _,
            previous_status = lateout(reg) previous_status,
            fp_ok = out(reg) fp_ok,
            saved_fp = out(reg) _,
            saved_fcsr = out(reg) _,
            observed = out(reg) _,
            options(nostack),
        );
    }
    if fp_ok == 0 {
        abort_probe(b"nested IRQ corrupted FP state");
    }
    let mut resumed = read_csrs();
    resumed[3] = previous_status;
    save_snapshot(2, resumed);
    LOW_EXIT_PENDING.store(u32::from(high_pending()), Relaxed);
    mark(LOW_LEAVE);
}

fn high_handler() {
    // The low ISR and foreground cannot latch UNIT0 while this handler is deliverable.
    HIGH_LATCH.store(latch_counter() as u32, Relaxed);
    mark(HIGH_ENTER);
    save_snapshot(1, read_csrs());
    acknowledge(TARGET1);
    #[cfg(target_feature = "f")]
    {
        let old: u32;
        // SAFETY: The vector owns the interrupted FP state. ft0 is scratch,
        // and the return path restores fcsr including the low ISR's flags.
        unsafe {
            asm!("fmv.w.x ft0, zero", "fscsr {old}, {dirty}",
                old = out(reg) old, dirty = in(reg) 0x43_u32, out("ft0") _, options(nostack));
        }
        if old != 0 {
            abort_probe(b"IRQ inherited the interrupted fcsr");
        }
    }
    mark(HIGH_LEAVE);
}

// We cannot rely on the runtime panic handler or watchdog during this boot phase.
fn abort_probe(reason: &[u8]) -> ! {
    crate::write_bytes(b"P4_CLIC_NESTED_FAILED: ");
    crate::write_bytes(reason);
    crate::write_bytes(b"\r\n");
    loop {
        spin_loop();
    }
}

fn latch_counter() -> u64 {
    // All callers hold MIE clear; next trial/handler cannot overwrite this latch.
    write_reg(UNIT0_OP, 1 << 30);
    let start = cycle();
    while read_reg(UNIT0_OP) & (1 << 29) == 0 {
        if cycle().wrapping_sub(start) >= WAIT_CYCLES {
            abort_probe(b"UNIT0 latch timed out");
        }
        spin_loop();
    }
    u64::from(read_reg(VALUE_HI)) << 32 | u64::from(read_reg(VALUE_LO))
}

fn acknowledge(source: u32) {
    write_reg(TIMER_CONF, RUN_UNIT0);
    write_reg(INT_CLR, source);
    // SAFETY: Order disabling the comparator and acknowledging its level before delivery resumes.
    unsafe { asm!("fence iorw, iorw", options(nostack)) };
}

fn set_threshold(level: u32) {
    // SAFETY: CPU0 exclusively owns this CSR while the probe is active. v3.x uses
    // the Espressif IDF standard-CSR encoding (threshold in the low byte).
    unsafe { asm!("csrw 0x347, {level}", level = in(reg) level, options(nostack)) };
}

fn read_csrs() -> [u32; 4] {
    let (cause, active, threshold, status);
    // SAFETY: Read-only snapshots of M-mode trap state on the supported v3.x core.
    unsafe {
        asm!(
            "csrr {cause}, mcause",
            "csrr {active}, 0xfb1",
            "csrr {threshold}, 0x347",
            "csrr {status}, mstatus",
            cause = out(reg) cause, active = out(reg) active,
            threshold = out(reg) threshold, status = out(reg) status,
            options(nostack),
        );
    }
    [cause, active, threshold, status]
}

fn mark(event: u32) {
    TRACE.store((TRACE.load(Relaxed) << 4) | event, Relaxed);
}

fn save_snapshot(slot: usize, values: [u32; 4]) {
    for (field, value) in SNAPSHOTS[slot].iter().zip(values) {
        field.store(value, Relaxed);
    }
}

fn snapshot(slot: usize) -> [u32; 4] {
    SNAPSHOTS[slot].each_ref().map(|field| field.load(Relaxed))
}
