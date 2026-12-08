//! 64-bit atomic fallbacks for coherent RV32 M-mode.
//!
//! RV32IMAC has no native 64-bit atomics. The workspace target description
//! advertises max-atomic-width=64 so that shared kernel code can keep using
//! AtomicU64; LLVM lowers the wide operations to the libcalls implemented
//! here. See project/adr/0003-riscv32-atomic64.md.
//!
//! Local MIE exclusion prevents an interrupt from observing a partial operation.
//! On SMP a global native 32-bit lock additionally serializes wide operations
//! across harts. All the libcall orderings are strengthened in that build.

use core::{
    ops::{BitAnd, BitOr, BitXor},
    sync::atomic::{Ordering, fence},
};

// Never use an emulated atomic to implement its own lock.
#[cfg(feature = "smp")]
static WIDE_LOCK: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

#[inline]
fn irq_save() -> usize {
    let state: usize;
    // SAFETY: CSRR/clear saves MIE before taking the lock or touching memory.
    unsafe {
        core::arch::asm!("csrrci {}, mstatus, 8", out(reg) state, options(nostack));
    }
    #[cfg(feature = "smp")]
    while WIDE_LOCK.swap(1, Ordering::SeqCst) != 0 {
        while WIDE_LOCK.load(Ordering::Relaxed) != 0 {
            core::hint::spin_loop();
        }
    }
    state & 0x8
}

#[inline]
fn irq_restore(state: usize) {
    #[cfg(feature = "smp")]
    WIDE_LOCK.store(0, Ordering::SeqCst);
    if state != 0 {
        // SAFETY: restores exactly the MIE bit that irq_save observed.
        unsafe {
            core::arch::asm!("csrsi mstatus, 8", options(nostack));
        }
    }
}

/// Loads 8 bytes as two 32-bit words.
///
/// # Safety
/// ptr must point to a valid, initialized u64, be aligned to at least four
/// bytes, and remain live for the call. The caller must hold the wide lock on
/// SMP and have disabled local interrupts.
#[inline]
unsafe fn load_u64(ptr: *const u64) -> u64 {
    // SAFETY: forwarded from the caller contract.
    let low = unsafe { (ptr as *const u32).read_volatile() } as u64;
    // SAFETY: the second word is the upper half of the same object.
    let high = unsafe { (ptr as *const u32).add(1).read_volatile() } as u64;
    (high << 32) | low
}

/// Stores 8 bytes as two 32-bit words.
///
/// # Safety
/// ptr must point to a valid, writable u64, be aligned to at least four
/// bytes, and remain live for the call. The caller must hold the wide lock on
/// SMP and have disabled local interrupts.
#[inline]
unsafe fn store_u64(ptr: *mut u64, value: u64) {
    // SAFETY: forwarded from the caller contract.
    unsafe {
        (ptr as *mut u32).write_volatile(value as u32);
        (ptr as *mut u32)
            .add(1)
            .write_volatile((value >> 32) as u32);
    }
}

/// Atomic 64-bit load, lowered from AtomicU64::load on RV32.
///
/// # Safety
/// ptr must point to a valid u64 that remains live for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __atomic_load_8(ptr: *const u64, _order: i32) -> u64 {
    let state = irq_save();
    // SAFETY: forwarded from the caller contract.
    let value = unsafe { load_u64(ptr) };
    irq_restore(state);
    value
}

/// Atomic 64-bit store, lowered from AtomicU64::store on RV32.
///
/// # Safety
/// ptr must point to a valid writable u64 that remains live for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __atomic_store_8(ptr: *mut u64, value: u64, _order: i32) {
    let state = irq_save();
    // SAFETY: forwarded from the caller contract.
    unsafe { store_u64(ptr, value) };
    fence(Ordering::SeqCst);
    irq_restore(state);
}

/// Atomic 64-bit exchange, lowered from AtomicU64::swap on RV32.
///
/// # Safety
/// ptr must point to a valid writable u64 that remains live for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __atomic_exchange_8(ptr: *mut u64, value: u64, _order: i32) -> u64 {
    let state = irq_save();
    // SAFETY: forwarded from the caller contract.
    let old = unsafe { load_u64(ptr) };
    // SAFETY: forwarded from the caller contract.
    unsafe { store_u64(ptr, value) };
    fence(Ordering::SeqCst);
    irq_restore(state);
    old
}

/// Atomic 64-bit compare-exchange, lowered from AtomicU64::compare_exchange on
/// RV32. Weak compare-exchange may fail spuriously; this implementation never
/// does, which is a valid strengthening.
///
/// # Safety
/// ptr and expected must point to valid u64 objects live for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __atomic_compare_exchange_8(
    ptr: *mut u64,
    expected: *mut u64,
    desired: u64,
    _success_order: i32,
    _failure_order: i32,
) -> bool {
    let state = irq_save();
    // SAFETY: forwarded from the caller contract.
    let current = unsafe { load_u64(ptr) };
    // SAFETY: forwarded from the caller contract.
    let observed = unsafe { load_u64(expected) };
    let success = current == observed;
    if success {
        // SAFETY: forwarded from the caller contract.
        unsafe { store_u64(ptr, desired) };
    } else {
        // SAFETY: forwarded from the caller contract.
        unsafe { store_u64(expected, current) };
    }
    fence(Ordering::SeqCst);
    irq_restore(state);
    success
}

macro_rules! fetch_op {
    ($name:ident, $method:ident) => {
        /// Atomic 64-bit read-modify-write, lowered from AtomicU64 on RV32.
        ///
        /// # Safety
        /// ptr must point to a valid writable u64 that remains live for the call.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn $name(ptr: *mut u64, value: u64, _order: i32) -> u64 {
            let state = irq_save();
            // SAFETY: forwarded from the caller contract.
            let old = unsafe { load_u64(ptr) };
            let new = old.$method(value);
            // SAFETY: forwarded from the caller contract.
            unsafe { store_u64(ptr, new) };
            fence(Ordering::SeqCst);
            irq_restore(state);
            old
        }
    };
}

fetch_op!(__atomic_fetch_add_8, wrapping_add);
fetch_op!(__atomic_fetch_sub_8, wrapping_sub);
fetch_op!(__atomic_fetch_and_8, bitand);
fetch_op!(__atomic_fetch_or_8, bitor);
fetch_op!(__atomic_fetch_xor_8, bitxor);
