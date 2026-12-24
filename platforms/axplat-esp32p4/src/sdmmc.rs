//! Waveshare Rev1.2 onboard microSD, ESP32-P4 SDHOST Slot 0.
//!
//! Explicit commands own the slot for a complete identification/read session.
//! Register fields follow ESP-IDF v5.4 sdmmc_ll.h and sdmmc_struct.h.

use core::{
    arch::asm,
    hint::spin_loop,
    mem::MaybeUninit,
    ptr,
    sync::atomic::{AtomicBool, Ordering},
};

use ax_plat::irq::{IrqError, IrqId};
use sdmmc_host::legacy::response::{CsdResponse, R1Response};

pub use crate::sdmmc_model::{BLOCK, CardInfo, Error, Events, MAX_BLOCKS};
use crate::{
    peripheral_irq::claim_sdmmc_irq,
    read_reg,
    runtime::current_ticks,
    sdmmc_model::{
        COMMAND_ERRORS, COMMAND_EVENTS, ID_EVENTS, RESPONSE_TIMEOUT, SD_EVENTS, checked_address,
    },
    write_reg,
};

const HOST: usize = 0x5008_3000;
const CTRL: usize = HOST;
const CLKDIV: usize = HOST + 0x08;
const CLKSRC: usize = HOST + 0x0c;
const CLKENA: usize = HOST + 0x10;
const TMOUT: usize = HOST + 0x14;
const CTYPE: usize = HOST + 0x18;
const BLKSIZ: usize = HOST + 0x1c;
const BYTCNT: usize = HOST + 0x20;
const INTMASK: usize = HOST + 0x24;
const CMDARG: usize = HOST + 0x28;
const CMD: usize = HOST + 0x2c;
const RESP0: usize = HOST + 0x30;
const RINTSTS: usize = HOST + 0x44;
const STATUS: usize = HOST + 0x48;
const CARD_BYTES: usize = HOST + 0x5c;
const DMA_BYTES: usize = HOST + 0x60;
const BMOD: usize = HOST + 0x80;
const DBADDR: usize = HOST + 0x88;
const IDSTS: usize = HOST + 0x8c;
const IDINTEN: usize = HOST + 0x90;

const BUS_CLOCK: usize = 0x500e_6018;
const CLOCK_SOURCE: usize = 0x500e_6034;
const CLOCK_PHASE: usize = 0x500e_6038;
const MODULE_RESET: usize = 0x5011_104c;
const SD_CLOCK_EN: u32 = 1 << 14;
const SD_RESET: u32 = 1 << 28;
const SD_CLOCK_SOURCE_MASK: u32 = 7 << 22;
const SD_CLOCK_PHASE_MASK: u32 = 0x3fff_ff00;
const PHASE_UPDATE: u32 = 1 << 8;

const GPIO: usize = 0x500e_0000;
const GPIO_OUT_LOW: usize = GPIO + 0x18;
const GPIO_ENABLE: usize = GPIO + 0x30;
const GPIO_POWER_SELECT: usize = GPIO + 0x60c;
const SLOT_POWER: u32 = 1 << (45 - 32);
const CARD_DETECT_SELECT: usize = GPIO + 0x350;
const IO_MUX: usize = 0x500e_1000;
const LDO4: usize = 0x5011_51d8;
const LDO4_FORCE_SOFTWARE: u32 = 1 << 7;
const LDO4_ENABLE: u32 = 1 << 8;
const LDO4_BYPASS: u32 = 1 << 14;

const CONTROLLER_RESET: u32 = 1;
const START: u32 = 1 << 31;
const CLOCK_UPDATE: u32 = (1 << 21) | (1 << 13);
const SEND_INITIAL_CLOCKS: u32 = 1 << 15;
const RESPONSE_CRC: u32 = 1 << 8;
const RESPONSE_EXPECTED: u32 = 1 << 6;
const IF_COND: u32 = 0x1aa;
const TICKS_PER_MS: u64 = 16_000;

const SHORT: u32 = RESPONSE_EXPECTED | RESPONSE_CRC;
const LONG: u32 = SHORT | (1 << 7);
const ID_IDLE_MASK: u32 = 0xf << 13;
const DMA_CTRL: u32 = (1 << 25) | (1 << 5);
const DMA_BUS_ENABLE: u32 = (1 << 7) | (1 << 1);
const DATA_BUSY: u32 = (1 << 10) | (1 << 9);
const OWNER: u32 = 1 << 31;
const GUARD: usize = 128;
const SENTINEL: u8 = 0xa5;
const CACHE_GEOMETRY: usize = 0x3ff1_0278;
const CACHE_WB_INV: usize = 0x4fc0_03fc;
const CACHE_INV: usize = 0x4fc0_03e4;

static IN_USE: AtomicBool = AtomicBool::new(false);
static QUARANTINED: AtomicBool = AtomicBool::new(false);

struct Slot;

impl Slot {
    fn acquire() -> Result<Self, Error> {
        if IN_USE.swap(true, Ordering::Acquire) {
            return Err(Error::Busy);
        }
        let slot = Self;
        if QUARANTINED.load(Ordering::Relaxed) {
            return Err(Error::Quarantined);
        }
        Ok(slot)
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        IN_USE.store(false, Ordering::Release);
    }
}

fn enable_slot() -> Result<Clock, Error> {
    if !crate::supported_revision() {
        return Err(Error::UnsupportedRevision);
    }
    // The schematic ties VDD_IO_5 to VO4. For 3.3 V signaling, use the
    // regulator's bypass path to VDD_LDO (ESP_3V3). Do not change other rails.
    let ldo_mask = LDO4_FORCE_SOFTWARE | LDO4_ENABLE | (7 << 9) | LDO4_BYPASS;
    let ldo_3v3 = LDO4_FORCE_SOFTWARE | LDO4_ENABLE | LDO4_BYPASS;
    update(LDO4, ldo_mask, ldo_3v3);
    if read_reg(LDO4) & ldo_mask != ldo_3v3 {
        return Err(Error::IoSupply);
    }
    delay_ms(5);

    // GPIO45 is the active-low Q1 control, never SD D4. Preload low so
    // repeating the probe does not pulse the card's power off.
    write_reg(GPIO_OUT_LOW, SLOT_POWER);
    write_reg(GPIO_POWER_SELECT, (1 << 10) | 256); // GPIO data and output enable
    configure_pad(45, 1);
    write_reg(GPIO_ENABLE, SLOT_POWER);
    delay_ms(5);

    let clock = Clock::start();
    let deadline = current_ticks() + 25 * TICKS_PER_MS;
    write_reg(INTMASK, 0);
    write_reg(CTRL, CONTROLLER_RESET);
    if !wait_until(deadline, || read_reg(CTRL) & CONTROLLER_RESET == 0) {
        return Err(Error::ResetTimeout);
    }
    // No mechanical detect switch. Tie the internal active-low input low
    // so the host can send commands. Never report this as card presence.
    write_reg(CARD_DETECT_SELECT, (1 << 7) | 0x3e);
    for pin in 39..=44 {
        configure_pad(pin, 0);
    }
    write_reg(CTYPE, 0); // 1 bit, no voltage switch
    write_reg(CLKENA, 0);
    update_card_clock(deadline)?;
    write_reg(CLKSRC, 0);
    write_reg(CLKDIV, 20); // 160 MHz / 10 / (2 * 20) = 400 kHz
    write_reg(TMOUT, (40_000 << 8) | 0xff);
    update_card_clock(deadline)?;
    write_reg(CLKENA, 1);
    update_card_clock(deadline)?;
    Ok(clock)
}

pub fn claim_irq(cpu: usize) -> Result<(IrqId, usize), IrqError> {
    claim_sdmmc_irq(cpu)
}

/// Read and acknowledge status with the session's host clock on, serialized
/// against the submitting task's IRQ enable and retirement.
pub fn acknowledge_irq() -> Events {
    let events = Events {
        sd: read_reg(RINTSTS) & SD_EVENTS,
        idmac: read_reg(IDSTS) & ID_EVENTS,
    };
    write_reg(RINTSTS, events.sd);
    write_reg(IDSTS, events.idmac);
    fence();
    events
}

#[repr(C, align(128))]
struct Storage {
    descriptor: [u32; 4],
    before: [u8; GUARD],
    bytes: [u8; BLOCK * MAX_BLOCKS as usize],
    after: [u8; GUARD],
}

#[unsafe(link_section = ".dma.p4_sdmmc")]
static mut STORAGE: MaybeUninit<Storage> = MaybeUninit::uninit();

fn storage() -> *mut Storage {
    ptr::addr_of_mut!(STORAGE).cast()
}

fn fence() {
    // SAFETY: order SRAM and device MMIO on this hart.
    unsafe { asm!("fence iorw, iorw", options(nostack)) }
}

fn sync_cache(entry: usize) -> bool {
    fence();
    // SAFETY: rev3 ROM cache operation and its C ABI, on the exclusively
    // owned, whole-cache-line SRAM window verified before DMA starts.
    let operation: unsafe extern "C" fn(u32, u32, u32) -> i32 =
        unsafe { core::mem::transmute(entry) };
    let result = unsafe { operation(1 << 4, storage().addr() as u32, size_of::<Storage>() as u32) };
    fence();
    result == 0
}

/// Exclusive board slot ownership across identification, submission and DMA retirement.
pub struct Session {
    _clock: Clock,
    _slot: Slot,
    info: CardInfo,
    count: u8,
}

impl Session {
    /// Identify a native SD memory card at 400 kHz, 1 bit, 3.3 V.
    pub fn open() -> Result<Self, Error> {
        let slot = Slot::acquire()?;
        let clock = enable_slot()?;
        let info = identify()?;
        Ok(Self {
            _clock: clock,
            _slot: slot,
            info,
            count: 0,
        })
    }

    pub fn info(&self) -> CardInfo {
        self.info
    }

    pub fn start_read(&mut self, lba: u64, count: u8, deliver_irq: bool) -> Result<(), Error> {
        if self.count != 0 {
            return Err(Error::Busy);
        }
        let arg = checked_address(self.info, lba, count)?;
        if !matches!(read_reg(CACHE_GEOMETRY), 0x200 | 0x400) {
            return Err(Error::DmaMemory);
        }
        let base = storage();
        let len = usize::from(count) * BLOCK;
        // SAFETY: DMA is inactive and this session exclusively owns the
        // aligned linker-placed allocation. Initialize its complete extent.
        unsafe {
            base.write_bytes(SENTINEL, 1);
            let data = ptr::addr_of_mut!((*base).bytes);
            ptr::addr_of_mut!((*base).descriptor).write_volatile([
                OWNER | (1 << 4) | (1 << 3) | (1 << 2),
                len as u32,
                data.addr() as u32,
                0,
            ]);
        }
        if !sync_cache(CACHE_WB_INV) {
            return Err(Error::DmaMemory);
        }
        let deadline = current_ticks() + 10 * TICKS_PER_MS;
        write_reg(BMOD, 1);
        write_reg(CTRL, (1 << 2) | (1 << 1));
        if !wait_until(deadline, || {
            read_reg(BMOD) & 1 == 0 && read_reg(CTRL) & 6 == 0
        }) {
            return Err(Error::ResetTimeout);
        }
        acknowledge_irq();
        write_reg(BLKSIZ, BLOCK as u32);
        write_reg(BYTCNT, len as u32);
        write_reg(DBADDR, base.addr() as u32);
        self.count = count;
        write_reg(CTRL, DMA_CTRL | if deliver_irq { 1 << 4 } else { 0 });
        write_reg(BMOD, DMA_BUS_ENABLE);
        if deliver_irq {
            write_reg(INTMASK, SD_EVENTS);
            write_reg(IDINTEN, ID_EVENTS);
        }
        let cmd = if count == 1 { 17 } else { 18 | (1 << 12) };
        fence();
        write_reg(CMDARG, arg);
        write_reg(CMD, START | SHORT | (1 << 13) | (1 << 9) | cmd);
        fence();
        Ok(())
    }

    pub fn mask_irq(&mut self) {
        write_reg(INTMASK, 0);
        write_reg(IDINTEN, 0);
        fence();
    }

    pub fn finish_read<R>(
        &mut self,
        mut events: Events,
        accept: impl FnOnce(&[u8]) -> R,
    ) -> Result<R, Error> {
        if self.count == 0 {
            return Err(Error::Incomplete);
        }
        self.mask_irq();
        events.merge(acknowledge_irq());
        let count = self.count;
        let bytes = usize::from(count) * BLOCK;
        let success =
            events.completed(count) && R1Response::from_native_raw(read_reg(RESP0)).is_ok();
        if success {
            let deadline = current_ticks() + 10 * TICKS_PER_MS;
            if wait_until(deadline, dma_idle) {
                let length_matches =
                    read_reg(CARD_BYTES) == bytes as u32 && read_reg(DMA_BYTES) == bytes as u32;
                self.stop_dma();
                return if length_matches {
                    self.accept_read(bytes, accept)
                } else {
                    Err(Error::DmaFault)
                };
            }
        }

        // Stop the card's data phase first, then disable new IDMAC requests.
        // Reuse is allowed only if the bus state machine is idle after stop.
        let deadline = current_ticks() + 25 * TICKS_PER_MS;
        if wait_until(deadline, || read_reg(CMD) & START == 0) {
            let _ = command(12 | SHORT | (1 << 14), 0, deadline);
        }
        write_reg(BMOD, 0);
        write_reg(CTRL, 0);
        fence();
        if !wait_until(deadline, dma_idle) || events.fatal_bus_error() {
            QUARANTINED.store(true, Ordering::Relaxed);
            return Err(Error::Quarantined);
        }
        write_reg(BMOD, 1);
        write_reg(CTRL, 6);
        let reset_deadline = current_ticks() + 10 * TICKS_PER_MS;
        if !wait_until(reset_deadline, || {
            read_reg(BMOD) & 1 == 0 && read_reg(CTRL) & 6 == 0
        }) {
            QUARANTINED.store(true, Ordering::Relaxed);
            return Err(Error::Quarantined);
        }
        self.count = 0;
        Err(if events.failed() {
            Error::DmaFault
        } else {
            Error::Incomplete
        })
    }

    fn stop_dma(&mut self) {
        write_reg(BMOD, 0);
        write_reg(CTRL, 0);
        fence();
        self.count = 0;
    }

    fn accept_read<R>(&self, bytes: usize, accept: impl FnOnce(&[u8]) -> R) -> Result<R, Error> {
        if !sync_cache(CACHE_INV) {
            return Err(Error::DmaMemory);
        }
        let base = storage();
        // SAFETY: the data and descriptor were initialized and the IDMAC
        // has retired. This reference is scoped to the owning session.
        let buffer = unsafe { &*base };
        if buffer.descriptor[0] & OWNER != 0 {
            return Err(Error::DmaFault);
        }
        // The unused portion of the data window also acts as a guard.
        if buffer
            .before
            .iter()
            .chain(&buffer.bytes[bytes..])
            .chain(&buffer.after)
            .any(|&byte| byte != SENTINEL)
        {
            return Err(Error::DmaFault);
        }
        Ok(accept(&buffer.bytes[..bytes]))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        if self.count != 0 && !QUARANTINED.load(Ordering::Relaxed) {
            let _ = self.finish_read(Events::default(), |_| ());
        }
    }
}

fn dma_idle() -> bool {
    read_reg(IDSTS) & ID_IDLE_MASK == 0 && read_reg(STATUS) & DATA_BUSY == 0
}

fn identify() -> Result<CardInfo, Error> {
    let deadline = current_ticks() + 1_100 * TICKS_PER_MS;
    command(SEND_INITIAL_CLOCKS, 0, deadline)?; // CMD0
    let v2 = match command(8 | SHORT, IF_COND, deadline) {
        Ok(()) if read_reg(RESP0) & 0xfff == IF_COND => true,
        Ok(()) => return Err(Error::BadInterfaceCondition),
        Err(CommandFailure::NoResponse) => false,
        Err(err) => return Err(err.into()),
    };
    let mut arg = 0x00ff_8000; // 2.7–3.6 V, no 1.8 V request
    if v2 {
        arg |= 1 << 30;
    }
    let ocr = loop {
        r1(55, 0, deadline)?;
        command(41 | RESPONSE_EXPECTED, arg, deadline)?;
        let ocr = read_reg(RESP0);
        if ocr & (1 << 31) != 0 {
            break ocr;
        }
        if current_ticks() >= deadline {
            return Err(Error::CommandTimeout);
        }
        delay_ms(10);
    };
    if ocr & arg & 0x00ff_8000 == 0 {
        return Err(Error::InvalidCard);
    }
    command(2 | LONG, 0, deadline)?; // Consume the CID without exporting it.
    command(3 | SHORT, 0, deadline)?;
    let r6 = read_reg(RESP0);
    let rca = r6 & 0xffff_0000;
    if rca == 0 || r6 & 0xe000 != 0 {
        return Err(Error::InvalidCard);
    }
    command(9 | LONG, rca, deadline)?;
    let mut raw = [0; 16];
    for (index, word) in raw.as_chunks_mut::<4>().0.iter_mut().rev().enumerate() {
        word.copy_from_slice(&read_reg(RESP0 + index * 4).to_be_bytes());
    }
    let csd = CsdResponse::from_raw(raw);
    let block_addressed = ocr & (1 << 30) != 0;
    if csd.version() != u8::from(block_addressed) {
        return Err(Error::InvalidCard);
    }
    let blocks = csd
        .capacity_blocks()
        .filter(|&n| n != 0)
        .ok_or(Error::InvalidCard)?;
    r1(7, rca, deadline)?;
    if !wait_until(deadline, || read_reg(STATUS) & DATA_BUSY == 0) {
        return Err(Error::CommandTimeout);
    }
    if !block_addressed {
        r1(16, BLOCK as u32, deadline)?;
    }
    Ok(CardInfo {
        blocks,
        block_addressed,
    })
}

fn r1(cmd: u32, arg: u32, deadline: u64) -> Result<(), Error> {
    command(cmd | SHORT, arg, deadline)?;
    R1Response::from_native_raw(read_reg(RESP0)).map_err(|_| Error::InvalidCard)?;
    Ok(())
}

// The system-clock gate and register reset are separate from the card clock.
// Reset on every exit, including a stuck START bit; this also stops the card
// clock before gating the input clock. No unbounded recovery wait is needed.
struct Clock {
    bus: u32,
    source: u32,
    phase: u32,
}

impl Clock {
    fn start() -> Self {
        let clock = Self {
            bus: read_reg(BUS_CLOCK) & SD_CLOCK_EN,
            source: read_reg(CLOCK_SOURCE) & SD_CLOCK_SOURCE_MASK,
            phase: read_reg(CLOCK_PHASE) & SD_CLOCK_PHASE_MASK,
        };
        update(BUS_CLOCK, SD_CLOCK_EN, SD_CLOCK_EN);
        reset_module();
        update(CLOCK_SOURCE, SD_CLOCK_SOURCE_MASK, 1 << 24); // PLL160M, low-speed
        // Divide by 10 and enable the three low-speed phase clocks.
        set_phase((9 << 9) | (4 << 13) | (9 << 17) | (1 << 23) | (7 << 27));
        clock
    }
}

impl Drop for Clock {
    fn drop(&mut self) {
        reset_module();
        set_phase(self.phase & !PHASE_UPDATE);
        update(CLOCK_SOURCE, SD_CLOCK_SOURCE_MASK, self.source);
        update(BUS_CLOCK, SD_CLOCK_EN, self.bus);
    }
}

fn reset_module() {
    update(MODULE_RESET, SD_RESET, SD_RESET);
    update(MODULE_RESET, SD_RESET, 0);
}

fn set_phase(value: u32) {
    update(CLOCK_PHASE, SD_CLOCK_PHASE_MASK, value | PHASE_UPDATE);
    update(CLOCK_PHASE, SD_CLOCK_PHASE_MASK, value);
}

fn configure_pad(pin: usize, function: u32) {
    const MASK: u32 = (7 << 12) | (3 << 10) | (1 << 9) | (3 << 7);
    update(IO_MUX + 4 * (pin + 1), MASK, (function << 12) | (1 << 9));
}

fn update(addr: usize, mask: u32, value: u32) {
    write_reg(addr, (read_reg(addr) & !mask) | value);
}

fn update_card_clock(deadline: u64) -> Result<(), Error> {
    write_reg(RINTSTS, COMMAND_EVENTS);
    write_reg(CMDARG, 0);
    write_reg(CMD, START | CLOCK_UPDATE);
    if wait_until(deadline, || read_reg(CMD) & START == 0)
        && read_reg(RINTSTS) & COMMAND_ERRORS == 0
    {
        Ok(())
    } else {
        Err(Error::ClockUpdate)
    }
}

#[derive(Clone, Copy)]
enum CommandFailure {
    NoResponse,
    Deadline,
    Hardware,
}

impl From<CommandFailure> for Error {
    fn from(failure: CommandFailure) -> Self {
        match failure {
            CommandFailure::Deadline => Self::CommandTimeout,
            CommandFailure::NoResponse => Self::NoResponse,
            CommandFailure::Hardware => Self::CommandError,
        }
    }
}

fn command(flags: u32, arg: u32, deadline: u64) -> Result<(), CommandFailure> {
    write_reg(RINTSTS, COMMAND_EVENTS);
    write_reg(CMDARG, arg);
    write_reg(CMD, START | flags);
    if !wait_until(deadline, || read_reg(CMD) & START == 0) {
        return Err(CommandFailure::Deadline);
    }
    if !wait_until(deadline, || read_reg(RINTSTS) & COMMAND_EVENTS != 0) {
        return Err(CommandFailure::Deadline);
    }
    let events = read_reg(RINTSTS) & COMMAND_EVENTS;
    write_reg(RINTSTS, events);
    if events & COMMAND_ERRORS != 0 {
        Err(CommandFailure::Hardware)
    } else if events & RESPONSE_TIMEOUT != 0 {
        Err(CommandFailure::NoResponse)
    } else {
        Ok(())
    }
}

fn wait_until(deadline: u64, mut ready: impl FnMut() -> bool) -> bool {
    while current_ticks() < deadline {
        if ready() {
            return true;
        }
        spin_loop();
    }
    false
}

fn delay_ms(ms: u64) {
    let deadline = current_ticks() + ms * TICKS_PER_MS;
    while current_ticks() < deadline {
        spin_loop();
    }
}
