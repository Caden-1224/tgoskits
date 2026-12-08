//! ESP32-P4 v3 HP CPU1 release and local MSIP routing.

use core::{
    arch::{asm, global_asm},
    hint::spin_loop,
    marker::PhantomData,
    sync::atomic::{AtomicU32, Ordering},
};

use crate::{clic, read_reg, write_reg};

const HP_CLKRST: usize = 0x500e_6000;
const CPU_SW_STALL: usize = 0x5011_5200;
const CORE_STALLED: usize = 0x500e_5064;
const SELF_MSIP: usize = 0x2000_0000;
const OTHER_MSIP: usize = 0x2001_0000;
pub(crate) const MSIP_IRQ: usize = 3;

pub(crate) static UART_TX: IrqLock = IrqLock::new();
pub(crate) static UART_RX: IrqLock = IrqLock::new();
static MSIP_ACKS: [AtomicU32; 2] = [const { AtomicU32::new(0) }; 2];

/// Number of physical MSIP interrupts cleared on a logical CPU.
pub fn msip_ack_count(cpu: usize) -> u32 {
    MSIP_ACKS[cpu].load(Ordering::Relaxed)
}

// This entry is copied through the uncached alias along with .data before CPU1 starts.
global_asm!(
    ".section .p4.secondary, \"ax\"",
    ".balign 4",
    ".option push",
    ".option norelax",
    ".global __p4_smp",
    ".set __p4_smp, 1",
    ".global __p4_secondary_entry",
    "__p4_secondary_entry:",
    "csrci mstatus, 8",
    "csrr t0, mhartid",
    "li t1, 1",
    "bne t0, t1, 1f",
    "lla sp, __cpu1_stack_top",
    "fence.i",
    ".if {fp_enabled}",
    "li t0, 0x6000",
    "csrs mstatus, t0",
    "csrwi fcsr, 0",
    ".endif",
    "tail {secondary}",
    "1: wfi",
    "j 1b",
    ".option pop",
    ".previous",
    secondary = sym secondary_entry,
    fp_enabled = const cfg!(target_feature = "f") as usize,
);

pub(crate) fn boot_secondary(cpu_id: usize) {
    assert_eq!(cpu_id, 1);
    unsafe extern "C" {
        fn __p4_secondary_entry();
    }
    // ESP-IDF hw_ver3 cpu_utility_ll.h: unstall, enable clock, deassert reset.
    write_reg(CPU_SW_STALL, read_reg(CPU_SW_STALL) | (0xff << 16));
    let start = crate::runtime::current_ticks();
    while read_reg(CORE_STALLED) & 2 != 0 {
        assert!(
            crate::runtime::current_ticks() - start < 16_000_000,
            "CPU1 stayed stalled"
        );
        spin_loop();
    }
    write_reg(HP_CLKRST + 0x14, read_reg(HP_CLKRST + 0x14) | (1 << 4));
    write_reg(HP_CLKRST + 0xc0, read_reg(HP_CLKRST + 0xc0) & !(1 << 8));
    // ESP-IDF ets_set_appcpu_boot_addr (v3 ROM): publish the entry only after RAM
    // and the release controls are visible. The CPU1 ROM waits for this address.
    // SAFETY: ESP-IDF's v3 ROM linker table maps ets_set_appcpu_boot_addr here;
    // its C argument is the XLEN-wide entry address. CPU1 is waiting in ROM.
    let set_boot_addr: extern "C" fn(usize) = unsafe { core::mem::transmute(0x4fc0_00a8usize) };
    io_fence();
    set_boot_addr(__p4_secondary_entry as *const () as usize);
    io_fence();
}

extern "C" fn secondary_entry() -> ! {
    // SAFETY: The CPU1 trampoline established its own stack and masked MIE.
    unsafe {
        crate::runtime::init_trap();
        crate::kernel_boot::bind_boot_cpu(1);
    }
    ax_plat::call_secondary_main(1)
}

pub(crate) fn init_local_msip() {
    clear_msip();
    clic::set_local_line(MSIP_IRQ, false);
}

pub(crate) fn acknowledge_msip() {
    clear_msip();
    MSIP_ACKS[ax_plat::percpu::this_cpu_id()].fetch_add(1, Ordering::Relaxed);
}

fn clear_msip() {
    write_reg(SELF_MSIP, 0);
    io_fence();
}

pub(crate) fn send_msip(to_self: bool) {
    io_fence();
    write_reg(if to_self { SELF_MSIP } else { OTHER_MSIP }, 1);
    io_fence();
}

fn io_fence() {
    // SAFETY: Orders coherent RAM and device accesses, including MSIP assertion and clear.
    unsafe { asm!("fence iorw, iorw", options(nostack)) };
}

/// Serialize short accesses to a shared device. Disable local interrupts before
/// taking the lock so an ISR on the same hart cannot spin on its interrupted owner.
pub(crate) struct IrqLock(AtomicU32);

impl IrqLock {
    pub(crate) const fn new() -> Self {
        Self(AtomicU32::new(0))
    }

    pub(crate) fn lock(&self) -> IrqGuard<'_> {
        let status: usize;
        // SAFETY: Save and clear only this hart's MIE, with a compiler memory barrier.
        unsafe { asm!("csrrci {}, mstatus, 8", out(reg) status, options(nostack)) };
        while self.0.swap(1, Ordering::Acquire) != 0 {
            while self.0.load(Ordering::Relaxed) != 0 {
                spin_loop();
            }
        }
        io_fence();
        IrqGuard {
            lock: self,
            status,
            _local: PhantomData,
        }
    }
}

pub(crate) struct IrqGuard<'a> {
    lock: &'a IrqLock,
    status: usize,
    _local: PhantomData<*mut ()>,
}

impl Drop for IrqGuard<'_> {
    fn drop(&mut self) {
        io_fence();
        self.lock.0.store(0, Ordering::Release);
        if self.status & 8 != 0 {
            // SAFETY: Restore MIE on the same hart, only if it was enabled when acquired.
            unsafe { asm!("csrsi mstatus, 8", options(nostack)) };
        }
    }
}
