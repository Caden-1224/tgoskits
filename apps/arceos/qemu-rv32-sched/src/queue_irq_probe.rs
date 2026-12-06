use core::sync::atomic::{AtomicUsize, Ordering};

use ax_runtime::task::{
    sync::{PrioritySemaphore, Queue, TrySendError},
    thread::ThreadState,
};
use ax_std::{
    os::arceos::modules::ax_hal::irq::{self, AutoEnable, IrqRequest, IrqReturn, IrqSource},
    println, thread,
    time::{Duration, Instant},
};
use axplat_qemu_riscv32::{config::UART_IRQ_NUMBER, console};

static QUEUE: Queue<u8, 2> = Queue::new();
static DRAIN_GATE: PrioritySemaphore = PrioritySemaphore::new(0);
const RECEIVING: usize = 1;
const WAITING_TO_DRAIN: usize = 2;
static RECV_STAGE: AtomicUsize = AtomicUsize::new(0);
static SENT: AtomicUsize = AtomicUsize::new(0);
static FULL: AtomicUsize = AtomicUsize::new(0);
static RETURNED: AtomicUsize = AtomicUsize::new(0);
static IRQ_BYTES: AtomicUsize = AtomicUsize::new(0);
static IRQ_ERRORS: AtomicUsize = AtomicUsize::new(0);

fn uart_rx() -> IrqReturn {
    let hardirq = irq::in_irq_context() && irq::interrupted_context().is_some();
    let mut count = 0;
    for _ in 0..16 {
        let Some(byte) = console::read_byte() else {
            break;
        };
        count += 1;
        match QUEUE.try_send_from_isr(byte) {
            Ok(()) => {
                SENT.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Full(item)) => {
                let old = RETURNED.load(Ordering::Relaxed);
                RETURNED.store((old << 8) | usize::from(item), Ordering::Relaxed);
                FULL.fetch_add(1, Ordering::Relaxed);
            }
            Err(TrySendError::Closed(_)) => {
                IRQ_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
        }
    }
    if !hardirq || count == 0 {
        IRQ_ERRORS.fetch_add(1, Ordering::Relaxed);
    }
    IRQ_BYTES.fetch_add(count, Ordering::Relaxed);
    if count == 0 {
        IrqReturn::Unhandled
    } else {
        IrqReturn::Handled
    }
}

fn wait_for(ready: impl Fn() -> bool, failure: &str) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{failure}: irq_bytes={} sent={} queued={}",
            IRQ_BYTES.load(Ordering::Relaxed),
            SENT.load(Ordering::Relaxed),
            QUEUE.len(),
        );
        thread::sleep(Duration::from_millis(1));
    }
}

fn receive() {
    RECV_STAGE.store(RECEIVING, Ordering::Relaxed);
    assert_eq!(QUEUE.recv(None), Ok(b'A'));
    let sent_at_resume = SENT.load(Ordering::Relaxed);
    assert!(sent_at_resume >= 1, "receiver resumed before ISR enqueue");
    assert_eq!(QUEUE.recv(None), Ok(b'\n'));
    println!("RV32_QUEUE_IRQ_WOKE bytes=410a sent_at_resume={sent_at_resume}");

    RECV_STAGE.store(WAITING_TO_DRAIN, Ordering::Relaxed);
    DRAIN_GATE.down().expect("wait to drain Full fixture");
    assert_eq!(QUEUE.recv(None), Ok(b'B'));
    assert_eq!(QUEUE.recv(None), Ok(b'C'));
    assert!(QUEUE.is_empty());
}

pub(super) fn run() {
    let line = irq::resolve_irq_source(IrqSource::ControllerLine {
        domain: irq::RISCV_PLIC_DOMAIN,
        hwirq: irq::HwIrq(UART_IRQ_NUMBER),
    })
    .expect("resolve UART PLIC source");
    let handle = irq::request_irq(
        line,
        IrqRequest::new(|_| uart_rx()).auto_enable(AutoEnable::Yes),
    )
    .expect("request Queue UART RX IRQ");
    console::set_rx_interrupt_enabled(true);
    let receiver = ax_runtime::thread::builder("uart-queue-rx".into())
        .spawn(receive)
        .expect("spawn Queue receiver");

    // Single core: in the receive stage the only place the receiver can be
    // blocked is recv(None). Host input starts only after observing that state.
    let blocked_at = |stage| {
        RECV_STAGE.load(Ordering::Relaxed) == stage && receiver.state() == ThreadState::Blocked
    };
    wait_for(|| blocked_at(RECEIVING), "receiver did not block in recv");
    assert!(QUEUE.is_empty());
    assert_eq!(IRQ_BYTES.load(Ordering::Relaxed), 0);
    println!("RV32_QUEUE_IRQ_BLOCKED_INPUT>");

    wait_for(
        || blocked_at(WAITING_TO_DRAIN),
        "ISR did not wake blocked receiver",
    );
    assert!(QUEUE.is_empty());
    assert_eq!(SENT.load(Ordering::Relaxed), 2);
    assert_eq!(FULL.load(Ordering::Relaxed), 0);
    println!("RV32_QUEUE_IRQ_FULL_INPUT>");
    wait_for(
        || IRQ_BYTES.load(Ordering::Relaxed) == 6,
        "Full input not serviced",
    );
    assert_eq!(SENT.load(Ordering::Relaxed), 4);
    assert_eq!(QUEUE.len(), 2);
    assert_eq!(FULL.load(Ordering::Relaxed), 2);
    assert_eq!(RETURNED.load(Ordering::Relaxed), 0x440a);
    assert_eq!(IRQ_ERRORS.load(Ordering::Relaxed), 0);

    console::set_rx_interrupt_enabled(false);
    irq::disable_irq(handle).expect("disable Queue UART RX IRQ");
    irq::free_irq(handle).expect("free Queue UART RX IRQ");
    DRAIN_GATE.up().expect("release Queue receiver");
    assert_eq!(receiver.join().expect("join Queue receiver"), 0);
    println!("RV32_QUEUE_IRQ_OK irq_bytes=6 accepted=4 full=2 returned=440a drained=4243");
}
