//! Blocking task interface to the ESP32-P4 SRAM GDMA channel pair.

use alloc::{boxed::Box, sync::Arc};
use core::time::Duration;

pub use ax_hal::platform::gdma::{CAPACITY, DESCRIPTOR_LIMIT, GUARD, WINDOW};
use ax_hal::{
    irq, percpu,
    platform::gdma::{Channel, CompletionIrq, Event, RangeError},
    time::monotonic_time,
};
use ax_lazyinit::OnceLock;
use ax_task::{
    sync::{RawSpinLock, TaskNotification, TaskNotificationReservation},
    thread::{
        ThreadHandle, ThreadState,
        current::{current_thread_handle, validate_blocking_context},
    },
    time::{
        MonotonicDeadline,
        timer::{cancel_kernel_timer, register_kernel_timer},
    },
};

use crate::p4_gdma_state::{Outcome, RequestState};

/// Failure to install, submit, complete, or retire a copy.
#[derive(Clone, Copy, Debug)]
pub enum Error {
    Irq(irq::IrqError),
    NotReady,
    Busy,
    Range(RangeError),
    Context,
    Timer,
    Notification,
    Cache,
    Isolated,
}

/// Final result, after safe descriptor and buffer retirement.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ResultKind {
    Copied,
    Timeout,
    DeviceError,
}

/// Correlated request, IRQ and resumed-task observations.
#[derive(Clone, Copy, Debug)]
pub struct Report {
    pub generation: u32,
    pub result: ResultKind,
    pub task_id: u64,
    pub submit_hart: usize,
    pub submit_ns: u64,
    pub irq: Option<IrqSample>,
    pub released: Option<ParkSample>,
    pub resumes_hart: usize,
    pub resumes_ns: u64,
    pub notifications: u32,
}

/// Physical device IRQ observation (not a synthetic test notification).
#[derive(Clone, Copy, Debug)]
pub struct IrqSample {
    pub hart: usize,
    pub ns: u64,
    pub event: Event,
    pub was_blocked: bool,
    pub wake_park: Option<u64>,
}

/// Exact notification park observed before opening the test IRQ gate.
#[derive(Clone, Copy, Debug)]
pub struct ParkSample {
    pub hart: usize,
    pub ns: u64,
    pub generation: u64,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Delivery {
    Normal,
    Gated,
    Withheld,
}

struct Active {
    generation: u32,
    target: ThreadHandle,
    slot: Arc<TaskNotificationReservation>,
    tail: u32,
    deadline: MonotonicDeadline,
    delivery: Delivery,
    released: Option<ParkSample>,
    eof_seen: bool,
    error_seen: bool,
    irq: Option<IrqSample>,
    notifications: u32,
}

struct State {
    request: RequestState,
    active: Option<Active>,
    channel: Option<Channel>,
    isolated: bool,
}

static INIT: OnceLock<Result<(), Error>> = OnceLock::new();
static STATE: RawSpinLock<State> = RawSpinLock::new(State {
    request: RequestState::new(),
    active: None,
    channel: None,
    isolated: false,
});

/// Install the masked device and its fixed-hart IRQ action once during startup.
pub fn init(cpu: usize) -> Result<(), Error> {
    *INIT.call_once(|| {
        let (channel, mut device, id, owner) = Channel::claim(cpu).map_err(Error::Irq)?;
        let cpu = irq::CpuId(owner);
        let request = irq::IrqRequest::new(move |_| on_irq(&mut device))
            .hard_handler()
            .affinity(irq::IrqAffinity::Fixed(cpu))
            .scope(irq::IrqScope::PerCpu {
                cpus: irq::CpuMask::from_cpu(cpu),
            })
            .auto_enable(irq::AutoEnable::No);
        let handle = irq::request_irq(id, request).map_err(Error::Irq)?;
        if let Err(error) = irq::enable_irq(handle) {
            let _ = irq::free_irq(handle);
            return Err(Error::Irq(error));
        }
        STATE.lock_irqsave().channel = Some(channel);
        Ok(())
    })
}

fn on_irq(device: &mut CompletionIrq) -> irq::IrqReturn {
    // Read/ack status inside the same critical section as request retirement
    // and start. An already dispatched action cannot relabel stale status.
    let mut state = STATE.lock_irqsave();
    let Some(event) = device.acknowledge() else {
        return irq::IrqReturn::Unhandled;
    };
    let State {
        request, active, ..
    } = &mut *state;
    if let Some(active) = active {
        let ns = ax_hal::time::monotonic_time_nanos();
        let complete = event.completes(active.tail);
        active.eof_seen |= complete;
        active.error_seen |= event.has_error();
        let outcome = if ns >= active.deadline.as_nanos() {
            Outcome::Timeout
        } else if complete {
            Outcome::RxEof
        } else {
            Outcome::DeviceError
        };
        if request.finish(active.generation, outcome) {
            let was_blocked = active.target.state() == ThreadState::Blocked;
            // The state lock orders publication against cancel/reuse. The
            // scheduler does not acquire the GDMA lock on its wake path.
            let wake = active.slot.notify(active.generation);
            active.notifications += u32::from(wake.is_ok());
            active.irq = Some(IrqSample {
                hart: percpu::this_cpu_id(),
                ns,
                event,
                was_blocked,
                wake_park: wake.ok().flatten(),
            });
        }
    }
    irq::IrqReturn::Handled
}

fn expire(generation: u32) {
    let mut state = STATE.lock_irqsave();
    if state.request.finish(generation, Outcome::Timeout) {
        Channel::set_delivery(false);
        let active = state.active.as_mut().expect("active GDMA request");
        active.notifications += u32::from(active.slot.notify(generation).is_ok());
    }
}

/// Copy `len` bytes at offset [`GUARD`] between two on-chip windows. `fill`
/// runs before DMA, `inspect` runs only after retirement, including a timeout
/// if terminal hardware writeback proved it safe. Neither callback may escape
/// a buffer reference. The task's #37 inbox must be empty; it is reserved
/// against other senders until the copy returns.
pub fn copy(
    len: usize,
    timeout: Duration,
    fill: impl FnOnce(&mut [u8; WINDOW], &mut [u8; WINDOW]),
    inspect: impl FnOnce(&[u8; WINDOW], &[u8; WINDOW]),
) -> Result<Report, Error> {
    copy_inner(len, timeout, Delivery::Normal, fill, inspect)
}

/// Board-test control: either gate the real IRQ until the caller parks, or
/// withhold it until the deadline. The engine and descriptors are unchanged.
#[doc(hidden)]
pub fn copy_test(
    len: usize,
    timeout: Duration,
    withhold: bool,
    fill: impl FnOnce(&mut [u8; WINDOW], &mut [u8; WINDOW]),
    inspect: impl FnOnce(&[u8; WINDOW], &[u8; WINDOW]),
) -> Result<Report, Error> {
    copy_inner(
        len,
        timeout,
        if withhold {
            Delivery::Withheld
        } else {
            Delivery::Gated
        },
        fill,
        inspect,
    )
}

/// Test observer running on the submitter's hart after it has switched out.
#[doc(hidden)]
pub fn release_test_irq() {
    let mut state = STATE.lock_irqsave();
    let State {
        request, active, ..
    } = &mut *state;
    let Some(active) = active else {
        return;
    };
    if active.delivery != Delivery::Gated
        || active.target.state() != ThreadState::Blocked
        || !request.pending(active.generation)
    {
        return;
    }
    let Some(generation) = active.slot.waiting_park() else {
        return;
    };
    active.released = Some(ParkSample {
        generation,
        hart: percpu::this_cpu_id(),
        ns: ax_hal::time::monotonic_time_nanos(),
    });
    active.delivery = Delivery::Normal;
    Channel::set_delivery(true);
}

/// CPU comparison using the same owned source and destination as the GDMA copy.
pub fn copy_cpu(
    len: usize,
    fill: impl FnOnce(&mut [u8; WINDOW], &mut [u8; WINDOW]),
    inspect: impl FnOnce(&[u8; WINDOW], &[u8; WINDOW]),
) -> Result<(), Error> {
    validate_blocking_context().map_err(|_| Error::Context)?;
    let mut channel = take_channel()?;
    if let Err(error) = channel.prepare(len) {
        STATE.lock_irqsave().channel = Some(channel);
        return Err(Error::Range(error));
    }
    channel
        .buffers(|src, dst| {
            fill(src, dst);
            let range = GUARD..GUARD + len;
            dst[range.clone()].copy_from_slice(&src[range]);
            inspect(src, dst);
        })
        .expect("CPU owns prepared windows");
    STATE.lock_irqsave().channel = Some(channel);
    Ok(())
}

fn take_channel() -> Result<Channel, Error> {
    INIT.get()
        .ok_or(Error::NotReady)?
        .as_ref()
        .map_err(|e| *e)?;
    let mut state = STATE.lock_irqsave();
    if state.isolated {
        return Err(Error::Isolated);
    }
    state.channel.take().ok_or(Error::Busy)
}

fn copy_inner(
    len: usize,
    timeout: Duration,
    delivery: Delivery,
    fill: impl FnOnce(&mut [u8; WINDOW], &mut [u8; WINDOW]),
    inspect: impl FnOnce(&[u8; WINDOW], &[u8; WINDOW]),
) -> Result<Report, Error> {
    validate_blocking_context().map_err(|_| Error::Context)?;
    let target = current_thread_handle().map_err(|_| Error::Context)?;
    let slot = Arc::new(TaskNotification::reserve().map_err(|_| Error::Notification)?);
    let mut channel = take_channel()?;
    let tail = match channel.prepare(len) {
        Ok(tail) => tail,
        Err(error) => {
            STATE.lock_irqsave().channel = Some(channel);
            return Err(Error::Range(error));
        }
    };
    channel.buffers(fill).expect("prepared, not started");
    let (generation, start, deadline, submit_hart, started) = {
        // Publish the request and start without a scheduling gap. A short
        // transfer deadline must not elapse while allocating the timer entry.
        let mut state = STATE.lock_irqsave();
        let start = monotonic_time();
        let deadline = MonotonicDeadline::from_duration(start.saturating_add(timeout));
        let submit_hart = percpu::this_cpu_id();
        let generation = state.request.begin();
        state.active = Some(Active {
            generation,
            slot: Arc::clone(&slot),
            target,
            tail,
            deadline,
            delivery,
            released: None,
            eof_seen: false,
            error_seen: false,
            irq: None,
            notifications: 0,
        });
        let started = !timeout.is_zero() && channel.start(delivery == Delivery::Normal);
        (generation, start, deadline, submit_hart, started)
    };
    // An IRQ may publish completion before registration or the first wait.
    // The reserved inbox retains it and a racing callback cannot win twice.
    let timer =
        started.then(|| register_kernel_timer(deadline, Box::new(move |_| expire(generation))));
    if timeout.is_zero() {
        expire(generation);
    }
    let received =
        (matches!(timer, Some(Ok(_))) || timeout.is_zero()) && slot.wait(None) == Ok(generation);
    let resumes_hart = percpu::this_cpu_id();
    let resumes_ns = ax_hal::time::monotonic_time_nanos();
    let (outcome, active) = {
        let mut state = STATE.lock_irqsave();
        Channel::set_delivery(false);
        (
            state.request.retire(generation),
            state.active.take().expect("active GDMA request"),
        )
    };
    if let Some(Ok(timer)) = &timer {
        let _ = cancel_kernel_timer(*timer);
    }
    if started && !channel.retire(tail, active.eof_seen, active.error_seen) {
        STATE.lock_irqsave().isolated = true;
        return Err(Error::Isolated);
    }
    if received {
        channel
            .buffers(|src, dst| inspect(src, dst))
            .expect("retired");
    }
    STATE.lock_irqsave().channel = Some(channel);
    if !started && !timeout.is_zero() {
        return Err(Error::Cache);
    }
    if matches!(timer, Some(Err(_))) {
        return Err(Error::Timer);
    }
    let result = match outcome {
        Some(Outcome::RxEof) => ResultKind::Copied,
        Some(Outcome::Timeout) => ResultKind::Timeout,
        Some(Outcome::DeviceError) => ResultKind::DeviceError,
        None => return Err(Error::Context),
    };
    if !received {
        return Err(Error::Context);
    }
    Ok(Report {
        generation,
        result,
        task_id: active.target.id().as_u64(),
        submit_hart,
        submit_ns: start.as_nanos() as u64,
        irq: active.irq,
        released: active.released,
        resumes_hart,
        resumes_ns,
        notifications: active.notifications,
    })
}
