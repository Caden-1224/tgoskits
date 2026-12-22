//! ESP32-P4 rev3 AHB GDMA pair 1, HP L2 SRAM only.
//!
//! Register layout: ESP-IDF `hw_ver3/soc/ahb_dma_reg.h`, TRM §6 and §9.3.
//! RX successful EOF (not TX EOF) is the completion signal. A CPU fence
//! orders accesses; ROM cache operations synchronize the owned lines.

use core::{
    arch::asm,
    mem::MaybeUninit,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

use ax_plat::irq::{IrqError, IrqId};

pub use crate::gdma_plan::{CAPACITY, DESCRIPTOR_LIMIT, RangeError};
use crate::{gdma_plan::plan, peripheral_irq, read_reg, write_reg};

const DMA: usize = 0x5008_5000;
const CLOCK: usize = 0x500e_6018;
const RX_RAW: usize = DMA + 0x10;
const RX_STATUS: usize = DMA + 0x14;
const RX_ENABLE: usize = DMA + 0x18;
const RX_CLEAR: usize = DMA + 0x1c;
const TX_RAW: usize = DMA + 0x40;
const TX_ENABLE: usize = DMA + 0x48;
const TX_CLEAR: usize = DMA + 0x4c;
const RX_CONF0: usize = DMA + 0x130;
const RX_CONF1: usize = DMA + 0x134;
const RX_FIFO: usize = DMA + 0x138;
const RX_LINK: usize = DMA + 0x140;
const RX_EOF_ADDR: usize = DMA + 0x148;
const RX_PERIPHERAL: usize = DMA + 0x160;
const TX_CONF0: usize = DMA + 0x190;
const TX_CONF1: usize = DMA + 0x194;
const TX_FIFO: usize = DMA + 0x198;
const TX_LINK: usize = DMA + 0x1a0;
const TX_PERIPHERAL: usize = DMA + 0x1c0;
const RX_HEAD: usize = DMA + 0x3b0;
const TX_HEAD: usize = DMA + 0x3bc;
const RX_EOF: u32 = 1 << 1;
const RX_ERRORS: u32 = (1 << 2) | (1 << 3) | (0b111 << 5);
const TX_ERRORS: u32 = (1 << 2) | (0b111 << 4);
const TX_TOTAL_EOF: u32 = 1 << 3;
const OWNER: u32 = 1 << 31;
const EOF: u32 = 1 << 30;
// ESP-IDF esp32p4.rom.{ld,eco5.ld} and rom/cache.h. Internal SRAM
// lives behind L1 D-cache (shared by both harts); not the external L2 cache.
const CACHE_WB_INV: usize = 0x4fc0_03fc;
const CACHE_INV: usize = 0x4fc0_03e4;
const L1_DCACHE: u32 = 1 << 4;
// ESP-IDF rev3 cache_reg.h. For these partitions TRM Fig. 9.3-2
// puts 0x4ff7_d000 in RAM. Never access it in a 512 KiB or unknown mode.
const L2_CACHE_SIZE: usize = 0x3ff1_0278;
const L2_CACHE_128K: u32 = 1 << 9;
const L2_CACHE_256K: u32 = 1 << 10;
/// Number of protected bytes before and after either data window.
pub const GUARD: usize = 32;
/// Extent of each CPU-accessible window, including both guard regions.
pub const WINDOW: usize = CAPACITY + 2 * GUARD;

static CLAIMED: AtomicBool = AtomicBool::new(false);

#[repr(C)]
#[derive(Clone, Copy)]
struct Descriptor {
    flags: u32,
    buffer: u32,
    next: u32,
}

// Whole cache lines, including tail padding. No other allocation may share
// any line of this object while the DMA can access it.
#[repr(C, align(128))]
struct Storage {
    src: [u8; WINDOW],
    dst: [u8; WINDOW],
    tx: [Descriptor; 2],
    rx: [Descriptor; 2],
}

// Not in .bss or a load segment: startup never touches these banks.
#[unsafe(link_section = ".dma.p4_gdma")]
static mut STORAGE: MaybeUninit<Storage> = MaybeUninit::uninit();

fn storage() -> *mut Storage {
    ptr::addr_of_mut!(STORAGE).cast()
}

fn bus<T>(cpu_ptr: *mut T) -> u32 {
    cpu_ptr.addr() as u32
}

fn cache(entry: usize) -> bool {
    fence();
    // SAFETY: fixed rev3 ROM entry and C ABI; the argument is a checked,
    // exclusively owned SRAM range aligned to full cache lines.
    let operation: unsafe extern "C" fn(u32, u32, u32) -> i32 =
        unsafe { core::mem::transmute(entry) };
    let result = unsafe { operation(L1_DCACHE, bus(storage()), size_of::<Storage>() as u32) };
    fence();
    result == 0
}

fn fence() {
    // SAFETY: orders direct SRAM accesses and device MMIO on this hart.
    unsafe { asm!("fence iorw, iorw", options(nostack)) }
}

fn reset_pair() {
    // Reset only the owned pair, not the globally shared controller.
    write_reg(TX_CONF0, 1);
    write_reg(RX_CONF0, 1);
    fence();
    write_reg(TX_CONF0, (1 << 2) | (1 << 3)); // owner writeback; EOF on FIFO pop
    write_reg(RX_CONF0, 1 << 4); // M2M, no data/descriptor bursts
    write_reg(TX_CONF1, 1 << 12);
    write_reg(RX_CONF1, 1 << 12);
    write_reg(TX_PERIPHERAL, 1); // valid Dummy trigger in both directions
    write_reg(RX_PERIPHERAL, 1);
    write_reg(RX_CLEAR, 0xff);
    write_reg(TX_CLEAR, 0x7f);
    fence();
}

/// Unique owner of pair 1 and its request's SRAM windows.
pub struct Channel {
    segments: [usize; 2],
    live: bool,
}

/// Device-level RX handler; serialise it with start, masking and retirement.
pub struct CompletionIrq(());

/// Snapshot of the RX IRQ latched by the peripheral.
#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub status: u32,
    pub tail: u32,
}

impl Event {
    /// True when any receive error was signalled.
    pub fn has_error(self) -> bool {
        self.status & RX_ERRORS != 0
    }

    /// True only for a successful RX EOF from this exact descriptor chain.
    pub fn completes(self, tail: u32) -> bool {
        self.status & (RX_EOF | RX_ERRORS) == RX_EOF && self.tail == tail
    }
}

impl CompletionIrq {
    /// Acknowledge exactly the enabled device bits observed by the IRQ action.
    pub fn acknowledge(&mut self) -> Option<Event> {
        let status = read_reg(RX_STATUS);
        if status == 0 {
            return None;
        }
        let tail = read_reg(RX_EOF_ADDR);
        write_reg(RX_CLEAR, status);
        fence();
        Some(Event { status, tail })
    }
}

impl Channel {
    /// Take the pair once at driver startup, with its device source masked.
    pub fn claim(cpu: usize) -> Result<(Self, CompletionIrq, IrqId, usize), IrqError> {
        if !matches!(read_reg(L2_CACHE_SIZE), L2_CACHE_128K | L2_CACHE_256K) {
            return Err(IrqError::Unsupported);
        }
        if CLAIMED.swap(true, Ordering::AcqRel) {
            return Err(IrqError::Busy);
        }
        write_reg(CLOCK, read_reg(CLOCK) | (1 << 3));
        fence();
        write_reg(RX_ENABLE, 0);
        write_reg(TX_ENABLE, 0);
        reset_pair();
        let owner = peripheral_irq::claim_gdma_irq(cpu)?;
        // SAFETY: the checked SRAM object is exclusively owned and no DMA
        // access is possible until start. Zero is valid for every member.
        unsafe { storage().write_bytes(0, 1) };
        Ok((
            Self {
                segments: [0; 2],
                live: false,
            },
            CompletionIrq(()),
            peripheral_irq::GDMA_RX_IRQ,
            owner,
        ))
    }

    /// Access both windows while the device does not own them.
    pub fn buffers<R>(
        &mut self,
        f: impl FnOnce(&mut [u8; WINDOW], &mut [u8; WINDOW]) -> R,
    ) -> Option<R> {
        if self.live {
            return None;
        }
        let storage = storage();
        // SAFETY: these disjoint, initialized fields are exclusively borrowed
        // for this call, and pair 1 has either not started or safely retired.
        Some(unsafe {
            f(
                &mut *ptr::addr_of_mut!((*storage).src),
                &mut *ptr::addr_of_mut!((*storage).dst),
            )
        })
    }

    /// Prepare the exact-length descriptor chains; return the expected RX EOF address.
    pub fn prepare(&mut self, len: usize) -> Result<u32, RangeError> {
        assert!(!self.live);
        self.segments = [0; 2];
        let storage = storage();
        // SAFETY: no references to the descriptor or data windows are live and
        // the hardware cannot access them until the start commands.
        let (src, dst, tx, rx) = unsafe {
            (
                ptr::addr_of_mut!((*storage).src).cast::<u8>().add(GUARD),
                ptr::addr_of_mut!((*storage).dst).cast::<u8>().add(GUARD),
                ptr::addr_of_mut!((*storage).tx).cast::<Descriptor>(),
                ptr::addr_of_mut!((*storage).rx).cast::<Descriptor>(),
            )
        };
        self.segments = plan(bus(src) as usize, bus(dst) as usize, len)?;
        let mut offset = 0;
        for (i, size) in self
            .segments
            .into_iter()
            .take_while(|n| *n != 0)
            .enumerate()
        {
            let last = offset + size == len;
            let size_word = size as u32;
            // SAFETY: segment and next pointer offsets are in the fixed arrays.
            unsafe {
                tx.add(i).write_volatile(Descriptor {
                    flags: OWNER | (if last { EOF } else { 0 }) | (size_word << 12) | size_word,
                    buffer: bus(src.add(offset)),
                    next: if last { 0 } else { bus(tx.add(i + 1)) },
                });
                rx.add(i).write_volatile(Descriptor {
                    flags: OWNER | size_word,
                    buffer: bus(dst.add(offset)),
                    next: if last { 0 } else { bus(rx.add(i + 1)) },
                });
                if last {
                    write_reg(RX_HEAD, bus(rx));
                    write_reg(TX_HEAD, bus(tx));
                    return Ok(bus(rx.add(i)));
                }
            }
            offset += size;
        }
        unreachable!()
    }

    /// Start a prepared chain, optionally withholding device IRQ delivery for a test.
    pub fn start(&mut self, deliver_irq: bool) -> bool {
        assert!(!self.live && self.segments[0] != 0);
        if !cache(CACHE_WB_INV) {
            return false;
        }
        self.live = true;
        Self::set_delivery(deliver_irq);
        // Publish all SRAM writes before either link starts. IDF's M2M backend
        // arms RX before TX, unlike the prose sequence in TRM §6.7.3.
        fence();
        write_reg(RX_LINK, 1 << 2);
        write_reg(TX_LINK, 1 << 1);
        fence();
        true
    }

    /// Control the peripheral interrupt enable, not the CLIC route.
    pub fn set_delivery(enabled: bool) {
        write_reg(RX_ENABLE, if enabled { RX_EOF | RX_ERRORS } else { 0 });
        fence();
    }

    /// Prove the old chain has drained before permitting CPU access or reuse.
    /// `seen_eof` is an IRQ that has already acknowledged the expected RX EOF.
    /// Without EOF and writeback, PARK/STOP alone are not a bus-drain proof.
    pub fn retire(&mut self, tail: u32, seen_eof: bool, seen_error: bool) -> bool {
        assert!(self.live);
        Self::set_delivery(false);
        for _ in 0..1024 {
            let tx = read_reg(TX_RAW);
            let rx = read_reg(RX_RAW);
            let raw_eof = (Event {
                status: rx,
                tail: read_reg(RX_EOF_ADDR),
            })
            .completes(tail);
            if seen_error || tx & TX_ERRORS != 0 || rx & RX_ERRORS != 0 {
                break;
            }
            if (seen_eof || raw_eof)
                && tx & TX_TOTAL_EOF != 0
                && read_reg(RX_LINK) & (1 << 4) != 0
                && read_reg(TX_LINK) & (1 << 3) != 0
                && read_reg(RX_FIFO) & 2 != 0
                && read_reg(TX_FIFO) & 2 != 0
            {
                if !cache(CACHE_INV) {
                    break;
                }
                if self.writeback_matches() {
                    reset_pair();
                    if read_reg(RX_RAW) == 0 && read_reg(TX_RAW) == 0 {
                        self.live = false;
                        self.segments = [0; 2];
                        return true;
                    }
                    break;
                }
            }
            core::hint::spin_loop();
        }
        // Best-effort stop, NOT proof of quiescence. Keep storage quarantined
        // for the rest of this boot; do not reset or hand either buffer back.
        write_reg(TX_LINK, 1);
        write_reg(RX_LINK, 1 << 1);
        fence();
        false
    }

    fn writeback_matches(&self) -> bool {
        // SAFETY: read device writeback with volatile accesses only, after
        // the terminal signals and cache invalidation.
        let storage = storage();
        let (tx, rx) = unsafe {
            (
                ptr::addr_of!((*storage).tx).cast::<Descriptor>(),
                ptr::addr_of!((*storage).rx).cast::<Descriptor>(),
            )
        };
        for (i, len) in self
            .segments
            .into_iter()
            .take_while(|n| *n != 0)
            .enumerate()
        {
            // SAFETY: i is at most one, pointing at the submitted RX chain.
            let (tx_flags, flags) = unsafe {
                (
                    ptr::addr_of!((*tx.add(i)).flags).read_volatile(),
                    ptr::addr_of!((*rx.add(i)).flags).read_volatile(),
                )
            };
            let last = i == 1 || self.segments[1] == 0;
            if tx_flags & OWNER != 0
                || (flags >> 12) & 0xfff != len as u32
                || flags & (OWNER | EOF | (1 << 28)) != if last { EOF } else { 0 }
            {
                return false;
            }
        }
        true
    }
}
