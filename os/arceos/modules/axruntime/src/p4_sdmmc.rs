//! Blocking, read-only access to the onboard ESP32-P4 microSD slot.

use alloc::{boxed::Box, sync::Arc};
use core::time::Duration;

use ax_block::{BlockError, BlockResult, block::BlockDevice};
use ax_hal::{
    irq, percpu,
    platform::sdmmc::{self, BLOCK, CardInfo, Events, MAX_BLOCKS, Session},
    time::monotonic_time,
};
use ax_lazyinit::OnceLock;
use ax_task::{
    sync::{RawSpinLock, TaskNotification, TaskNotificationReservation},
    thread::current::validate_blocking_context,
    time::{
        MonotonicDeadline,
        timer::{cancel_kernel_timer, register_kernel_timer},
    },
};

#[derive(Debug, Clone, Copy)]
pub enum Error {
    Device(sdmmc::Error),
    Irq(irq::IrqError),
    Context,
    Notification,
    Timer,
    Timeout {
        resume_hart: usize,
        elapsed_us: u128,
    },
}

impl From<sdmmc::Error> for Error {
    fn from(error: sdmmc::Error) -> Self {
        Self::Device(error)
    }
}

pub struct Report<T> {
    pub summary: T,
    pub generation: u32,
    pub irq_hart: usize,
    pub resume_hart: usize,
    pub elapsed_us: u128,
}

pub struct ReadSummary {
    pub bytes: usize,
    pub crc32: [u32; MAX_BLOCKS as usize],
}

/// Explicit, read-only block endpoint for the onboard slot.
pub struct SdCard(CardInfo);

impl SdCard {
    pub fn open() -> Result<Self, Error> {
        info().map(Self)
    }
}

impl BlockDevice for SdCard {
    fn name(&self) -> &str {
        "p4-microsd"
    }

    fn num_blocks(&self) -> u64 {
        self.0.blocks
    }

    fn block_size(&self) -> usize {
        BLOCK
    }

    fn is_read_only(&self) -> bool {
        true
    }

    fn read_block(&mut self, mut lba: u64, buf: &mut [u8]) -> BlockResult {
        let count = (buf.len() / BLOCK) as u64;
        if !buf.len().is_multiple_of(BLOCK)
            || lba.checked_add(count).is_none_or(|end| end > self.0.blocks)
        {
            return Err(BlockError::InvalidRequest);
        }
        if buf.is_empty() {
            return Ok(());
        }
        validate_blocking_context().map_err(|_| BlockError::InvalidState)?;
        let mut session = Session::open().map_err(|error| block_error(error.into()))?;
        if session.info() != self.0 {
            return Err(BlockError::InvalidState);
        }
        for chunk in buf.chunks_mut(BLOCK * usize::from(MAX_BLOCKS)) {
            let count = (chunk.len() / BLOCK) as u8;
            transfer(&mut session, lba, count, false, |bytes| {
                chunk.copy_from_slice(bytes)
            })
            .map_err(block_error)?;
            lba += u64::from(count);
        }
        Ok(())
    }

    fn write_block(&mut self, _lba: u64, _buf: &[u8]) -> BlockResult {
        Err(BlockError::Unsupported)
    }

    fn flush(&mut self) -> BlockResult {
        Err(BlockError::Unsupported)
    }
}

fn block_error(error: Error) -> BlockError {
    match error {
        Error::Device(sdmmc::Error::Range) => BlockError::InvalidRequest,
        Error::Device(sdmmc::Error::Busy) => BlockError::ResourceBusy,
        Error::Device(sdmmc::Error::NoResponse) => BlockError::NotFound,
        Error::Context => BlockError::InvalidState,
        Error::Timeout { .. } => BlockError::TimedOut,
        Error::Irq(inner) => BlockError::Irq(inner),
        _ => BlockError::Io,
    }
}

struct Request {
    generation: u32,
    count: u8,
    deadline: MonotonicDeadline,
    slot: Arc<TaskNotificationReservation>,
    events: Events,
    outcome: Option<Outcome>,
}

#[derive(Clone, Copy)]
enum Outcome {
    Timeout,
    Irq(usize),
}

struct State {
    generation: u32,
    request: Option<Request>,
}

static STATE: RawSpinLock<State> = RawSpinLock::new(State {
    generation: 0,
    request: None,
});
static IRQ: OnceLock<Result<(), irq::IrqError>> = OnceLock::new();

fn install_irq() -> Result<(), Error> {
    (*IRQ.call_once(|| {
        let (id, owner) = sdmmc::claim_irq(0)?;
        let cpu = irq::CpuId(owner);
        let request = irq::IrqRequest::new(|_| on_irq())
            .hard_handler()
            .affinity(irq::IrqAffinity::Fixed(cpu))
            .scope(irq::IrqScope::PerCpu {
                cpus: irq::CpuMask::from_cpu(cpu),
            })
            .auto_enable(irq::AutoEnable::No);
        let handle = irq::request_irq(id, request)?;
        if let Err(error) = irq::enable_irq(handle) {
            let _ = irq::free_irq(handle);
            return Err(error);
        }
        Ok(())
    }))
    .map_err(Error::Irq)
}

fn on_irq() -> irq::IrqReturn {
    let mut state = STATE.lock_irqsave();
    let Some(request) = &mut state.request else {
        return irq::IrqReturn::Unhandled;
    };
    let events = sdmmc::acknowledge_irq();
    if events.is_empty() {
        return irq::IrqReturn::Unhandled;
    }
    request.events.merge(events);
    if request.outcome.is_none()
        && (request.events.failed() || request.events.completed(request.count))
    {
        let outcome = if ax_hal::time::monotonic_time_nanos() >= request.deadline.as_nanos() {
            Outcome::Timeout
        } else {
            Outcome::Irq(percpu::this_cpu_id())
        };
        complete(request, outcome);
    }
    irq::IrqReturn::Handled
}

fn complete(request: &mut Request, outcome: Outcome) {
    request.outcome = Some(outcome);
    let _ = request.slot.notify(request.generation);
}

fn expire(generation: u32) {
    let mut state = STATE.lock_irqsave();
    if let Some(request) = &mut state.request
        && request.generation == generation
        && request.outcome.is_none()
    {
        complete(request, Outcome::Timeout);
    }
}

pub fn info() -> Result<CardInfo, Error> {
    validate_blocking_context().map_err(|_| Error::Context)?;
    Ok(Session::open()?.info())
}

/// Holds an identified card selected across consecutive bounded reads.
pub struct Reader(Session);

impl Reader {
    pub fn open() -> Result<Self, Error> {
        validate_blocking_context().map_err(|_| Error::Context)?;
        Ok(Self(Session::open()?))
    }

    pub fn num_blocks(&self) -> u64 {
        self.0.info().blocks
    }

    /// Provides the bytes only after successful DMA retirement.
    pub fn read<R>(
        &mut self,
        lba: u64,
        count: u8,
        withhold_irq: bool,
        accept: impl FnOnce(&[u8]) -> R,
    ) -> Result<Report<R>, Error> {
        validate_blocking_context().map_err(|_| Error::Context)?;
        transfer(&mut self.0, lba, count, withhold_irq, accept)
    }
}

/// Withholding delivery exercises the real IDMAC transfer and timer recovery.
pub fn read(lba: u64, count: u8, withhold_irq: bool) -> Result<Report<ReadSummary>, Error> {
    Reader::open()?.read(lba, count, withhold_irq, |bytes| {
        let mut crc32 = [0; MAX_BLOCKS as usize];
        for (crc, block) in crc32.iter_mut().zip(bytes.as_chunks::<BLOCK>().0) {
            *crc = block_crc32(block);
        }
        ReadSummary {
            bytes: bytes.len(),
            crc32,
        }
    })
}

fn transfer<R>(
    session: &mut Session,
    lba: u64,
    count: u8,
    withhold_irq: bool,
    accept: impl FnOnce(&[u8]) -> R,
) -> Result<Report<R>, Error> {
    install_irq()?;
    let slot = Arc::new(TaskNotification::reserve().map_err(|_| Error::Notification)?);
    let (generation, start, deadline) = {
        // Keep IRQ acknowledgement outside the start and retirement windows.
        let mut state = STATE.lock_irqsave();
        state.generation = state.generation.wrapping_add(1);
        let generation = state.generation;
        let start = monotonic_time();
        let timeout = Duration::from_millis(if withhold_irq { 250 } else { 500 });
        let deadline = MonotonicDeadline::from_duration(start.saturating_add(timeout));
        session.start_read(lba, count, !withhold_irq)?;
        state.request = Some(Request {
            generation,
            count,
            deadline,
            slot: Arc::clone(&slot),
            events: Events::default(),
            outcome: None,
        });
        (generation, start, deadline)
    };
    let timer = register_kernel_timer(deadline, Box::new(move |_| expire(generation)));
    let received = timer.is_ok() && slot.wait(None) == Ok(generation);
    let request = {
        let mut state = STATE.lock_irqsave();
        session.mask_irq();
        state.request.take().expect("active SDMMC read")
    };
    if let Ok(timer) = &timer {
        let _ = cancel_kernel_timer(*timer);
    }
    let on_time = received && matches!(request.outcome, Some(Outcome::Irq(_)));
    let retired = session.finish_read(request.events, |bytes| on_time.then(|| accept(bytes)));
    if matches!(retired, Err(sdmmc::Error::Quarantined)) {
        return Err(sdmmc::Error::Quarantined.into());
    }
    let resume_hart = percpu::this_cpu_id();
    let elapsed_us = monotonic_time().saturating_sub(start).as_micros();
    if timer.is_err() {
        return Err(Error::Timer);
    }
    if !received {
        return Err(Error::Context);
    }
    match request.outcome {
        Some(Outcome::Irq(irq_hart)) => Ok(Report {
            summary: retired?.ok_or(Error::Context)?,
            generation,
            irq_hart,
            resume_hart,
            elapsed_us,
        }),
        Some(Outcome::Timeout) => Err(Error::Timeout {
            resume_hart,
            elapsed_us,
        }),
        None => Err(Error::Context),
    }
}

/// CRC32 used by the read-only console summary.
pub fn block_crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in bytes {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}
