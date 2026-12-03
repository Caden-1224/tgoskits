//! M-mode trap entry and 1 kHz CLINT timer slice.
//!
//! The trap vector saves the complete integer register file plus
//! mstatus/mepc/mcause/mtval in a 144-byte frame, calls the Rust handler and
//! restores the same image before mret. This is the platform-owned trap
//! boundary for the QEMU RV32 bootstrap slice.

use core::{
    mem::{align_of, offset_of, size_of},
    sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
};

use crate::{
    config::{TIMER_FREQUENCY, TIMER_IRQ_BIT, TIMER_IRQ_NUMBER},
    console, power, time,
};

/// Machine timer interrupt cause.
pub const TIMER_CAUSE: usize = TIMER_IRQ_NUMBER as usize;
/// Breakpoint exception cause.
pub const BREAKPOINT_CAUSE: usize = 3;
/// Illegal-instruction exception cause.
pub const ILLEGAL_CAUSE: usize = 2;

/// One millisecond at the 10 MHz CLINT frequency.
pub const TICK_PERIOD_TICKS: u64 = TIMER_FREQUENCY / 1000;

const MSTATUS_MIE: usize = 1 << 3;
const MIE_MTIE: usize = TIMER_IRQ_BIT;
const CAUSE_INTERRUPT: usize = 1 << (usize::BITS - 1);
const CAUSE_CODE_MASK: usize = 0xff;

static TICKS: AtomicU32 = AtomicU32::new(0);
static NEXT_TICK: AtomicU64 = AtomicU64::new(0);
static TIMER_IRQ_WAS_ENABLED: AtomicBool = AtomicBool::new(false);

/// Register image built and consumed by the trap vector.
#[repr(C)]
pub struct KernelTrapFrame {
    /// Architectural x0..x31 slots. Slot 0 is written as zero; slot 2 saves
    /// the interrupted stack pointer. The live stack pointer is restored by
    /// the vector's addi.
    pub regs: [usize; 32],
    /// Saved machine status.
    pub mstatus: usize,
    /// Saved exception program counter.
    pub mepc: usize,
    /// Saved trap cause.
    pub mcause: usize,
    /// Saved trap value.
    pub mtval: usize,
}

impl KernelTrapFrame {
    /// Returns the saved instruction pointer.
    pub const fn ip(&self) -> usize {
        self.mepc
    }

    /// Moves the saved instruction pointer.
    pub fn set_ip(&mut self, ip: usize) {
        self.mepc = ip;
    }

    /// Returns the saved trap cause.
    pub const fn cause(&self) -> usize {
        self.mcause
    }

    /// Returns whether the trap is an interrupt.
    pub const fn is_interrupt(&self) -> bool {
        self.mcause & CAUSE_INTERRUPT != 0
    }
}

const _: () = {
    assert!(size_of::<KernelTrapFrame>() == 144);
    assert!(align_of::<KernelTrapFrame>() == 4);
    assert!(offset_of!(KernelTrapFrame, mstatus) == 128);
    assert!(offset_of!(KernelTrapFrame, mepc) == 132);
    assert!(offset_of!(KernelTrapFrame, mcause) == 136);
    assert!(offset_of!(KernelTrapFrame, mtval) == 140);
};

core::arch::global_asm!(include_str!("trap.S"), trap_handler = sym trap_handler);

unsafe extern "C" {
    fn __axplat_trap_vector();
}

/// Installs the direct M-mode trap vector.
pub fn init() {
    let vector = __axplat_trap_vector as *const () as usize;
    // SAFETY: the vector is four-byte aligned and mapped in the identity image.
    unsafe {
        core::arch::asm!("csrw mtvec, {}", in(reg) vector, options(nomem, nostack));
    }
}

/// Enables the machine timer interrupt source and global M-mode interrupts.
pub fn start_timer() {
    TICKS.store(0, Ordering::Release);
    let next = time::current_ticks() + TICK_PERIOD_TICKS;
    NEXT_TICK.store(next, Ordering::Release);
    time::set_oneshot_ticks(next);
    let was_enabled = mstatus_mie();
    TIMER_IRQ_WAS_ENABLED.store(was_enabled, Ordering::Release);
    // SAFETY: the trap vector is installed and the timer comparator is armed.
    unsafe {
        core::arch::asm!("csrs mie, {}", in(reg) MIE_MTIE, options(nomem, nostack));
        core::arch::asm!("csrs mstatus, {}", in(reg) MSTATUS_MIE, options(nomem, nostack));
    }
}

fn mstatus_mie() -> bool {
    let mstatus: usize;
    // SAFETY: reading mstatus is side-effect free in M-mode.
    unsafe {
        core::arch::asm!("csrr {}, mstatus", out(reg) mstatus, options(nomem, nostack));
    }
    mstatus & MSTATUS_MIE != 0
}

/// Stops timer delivery and disarms the comparator.
pub fn stop_timer() {
    // SAFETY: only the platform-owned timer source is disabled.
    unsafe {
        core::arch::asm!("csrc mie, {}", in(reg) MIE_MTIE, options(nomem, nostack));
        if !TIMER_IRQ_WAS_ENABLED.load(Ordering::Acquire) {
            core::arch::asm!("csrc mstatus, {}", in(reg) MSTATUS_MIE, options(nomem, nostack));
        }
    }
    time::cancel_oneshot();
}

/// Returns the number of timer interrupts observed.
pub fn timer_interrupts() -> u32 {
    TICKS.load(Ordering::Acquire)
}

/// Waits until at least this many timer interrupts have been observed.
pub fn wait_for_timer_interrupts(target: u32) {
    while timer_interrupts() < target {
        // SAFETY: MIE is enabled by start_timer, so the hart can sleep here.
        unsafe {
            core::arch::asm!("wfi", options(nomem, nostack));
        }
    }
}

/// Executes an ebreak and returns after the handler advances mepc.
pub fn trigger_breakpoint() {
    // SAFETY: the installed vector handles the resulting breakpoint exception.
    unsafe {
        core::arch::asm!("ebreak", options(nomem, nostack));
    }
}

/// Executes a fixed-width illegal instruction and returns after the handler
/// advances mepc.
pub fn trigger_illegal() {
    // SAFETY: the installed vector handles the resulting illegal-instruction
    // exception; the 32-bit encoding has the low bits set to 11.
    unsafe {
        core::arch::asm!(".word 0xffffffff", options(nomem, nostack));
    }
}

fn instruction_length(frame: &KernelTrapFrame) -> usize {
    // SAFETY: the trap frame points at the instruction that caused a
    // synchronous exception in the identity-mapped kernel image.
    let halfword = unsafe { (frame.ip() as *const u16).read_volatile() };
    if halfword & 0b11 == 0b11 { 4 } else { 2 }
}

extern "C" fn trap_handler(frame: *mut KernelTrapFrame) {
    // SAFETY: the trap vector constructs exactly this frame on the current
    // stack and retains it until this function returns.
    let frame = unsafe { &mut *frame };

    if frame.is_interrupt() {
        match frame.cause() & CAUSE_CODE_MASK {
            TIMER_CAUSE => {
                #[cfg(feature = "axplat")]
                {
                    // Route through ax-cpu's runtime hook so axhal's IRQ entry
                    // accounting (hardirq_enter/exit and IRQ-return scheduling)
                    // wraps the registered timer action.
                    let context = ax_cpu::trap::InterruptedContext {
                        pc: frame.ip(),
                        sp: frame.regs[2],
                        fp: frame.regs[8],
                        privilege: ax_cpu::trap::InterruptedPrivilege::Kernel,
                    };
                    ax_cpu::trap::dispatch_irq(
                        TIMER_CAUSE,
                        ax_cpu::trap::TrapOrigin::Kernel,
                        Some(context),
                    );
                }
                #[cfg(not(feature = "axplat"))]
                {
                    let tick = TICKS.fetch_add(1, Ordering::AcqRel) + 1;
                    let next = NEXT_TICK
                        .load(Ordering::Acquire)
                        .saturating_add(TICK_PERIOD_TICKS);
                    NEXT_TICK.store(next, Ordering::Release);
                    time::set_oneshot_ticks(next);
                    console::print(format_args!("TICK {tick}\r\n"));
                }
            }
            other => {
                console::print(format_args!(
                    "TRAP_UNEXPECTED_INTERRUPT cause={other} mepc={:#x}\r\n",
                    frame.ip()
                ));
                power::system_off();
            }
        }
        return;
    }

    match frame.cause() {
        BREAKPOINT_CAUSE => {
            let length = instruction_length(frame);
            console::print(format_args!(
                "TRAP_BREAKPOINT mepc={:#x} len={length}\r\n",
                frame.ip()
            ));
            frame.set_ip(frame.ip() + length);
        }
        ILLEGAL_CAUSE => {
            let length = instruction_length(frame);
            console::print(format_args!(
                "TRAP_ILLEGAL mepc={:#x} mtval={:#x} len={length}\r\n",
                frame.ip(),
                frame.mtval
            ));
            frame.set_ip(frame.ip() + length);
        }
        other => {
            console::print(format_args!(
                "TRAP_UNEXPECTED_EXCEPTION cause={other} mepc={:#x} mtval={:#x}\r\n",
                frame.ip(),
                frame.mtval
            ));
            power::system_off();
        }
    }
}
