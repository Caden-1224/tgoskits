use core::sync::atomic::{AtomicUsize, Ordering};

use ax_std::{
    os::arceos::modules::ax_hal::irq::{self, AutoEnable, IrqRequest, IrqReturn, IrqSource},
    println, thread,
    time::{Duration, Instant},
};
use axplat_qemu_riscv32::{config::UART_IRQ_NUMBER, console};

static ENTRIES: AtomicUsize = AtomicUsize::new(0);
static EMPTY_ENTRIES: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);
static BYTE_COUNT: AtomicUsize = AtomicUsize::new(0);
static IRQ_ERRORS: AtomicUsize = AtomicUsize::new(0);

fn external_pending() -> bool {
    const MIP_MEIP: usize = 1 << 11;
    let mip: usize;
    // SAFETY: the probe runs in M-mode and only reads interrupt state.
    unsafe { core::arch::asm!("csrr {}, mip", out(reg) mip, options(nostack)) };
    mip & MIP_MEIP != 0
}

fn wait_for(mut ready: impl FnMut() -> bool, failure: &str) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{failure}: bytes={:08x} entries={} rx_ready={}",
            BYTES.load(Ordering::Relaxed),
            ENTRIES.load(Ordering::Relaxed),
            console::rx_ready(),
        );
        thread::sleep(Duration::from_millis(1));
    }
}

pub(super) fn run() {
    let line = irq::resolve_irq_source(IrqSource::ControllerLine {
        domain: irq::RISCV_PLIC_DOMAIN,
        hwirq: irq::HwIrq(UART_IRQ_NUMBER),
    })
    .expect("resolve RV32 UART PLIC source 10");
    let handle = irq::request_irq(
        line,
        IrqRequest::new(|ctx| {
            if !irq::in_irq_context() || irq::interrupted_context().is_none() {
                IRQ_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
            ENTRIES.fetch_add(1, Ordering::Relaxed);
            let mut count = 0;
            let mut bytes = BYTES.load(Ordering::Relaxed);
            // One NS16550 FIFO per entry; a still-asserted RX line can retrigger.
            for _ in 0..16 {
                let Some(byte) = console::read_byte() else {
                    break;
                };
                bytes = (bytes << 8) | usize::from(byte);
                count += 1;
            }
            BYTES.store(bytes, Ordering::Relaxed);
            BYTE_COUNT.fetch_add(count, Ordering::Relaxed);
            // Mask the line from its own action after the first batch. The
            // platform must still complete the token before applying the mask.
            if bytes == 0x410a && count != 0 && irq::set_enable(ctx.irq, false).is_err() {
                IRQ_ERRORS.fetch_add(1, Ordering::Relaxed);
            }
            if count == 0 {
                EMPTY_ENTRIES.fetch_add(1, Ordering::Relaxed);
                IrqReturn::Unhandled
            } else {
                IrqReturn::Handled
            }
        })
        .auto_enable(AutoEnable::No),
    )
    .expect("request UART RX IRQ masked");

    console::set_rx_interrupt_enabled(true);
    println!("RV32_PLIC_MASKED_INPUT>");
    wait_for(console::rx_ready, "first host UART input never arrived");
    assert!(!external_pending(), "masked PLIC asserted MEIP");
    assert_eq!(ENTRIES.load(Ordering::Relaxed), 0, "masked PLIC dispatched");
    assert!(console::rx_ready(), "masked RX byte was consumed");
    println!("RV32_PLIC_MASKED_OK entries=0 rx_ready=true");
    irq::enable_irq(handle).expect("enable UART PLIC IRQ");
    wait_for(
        || BYTES.load(Ordering::Relaxed) == 0x410a,
        "first UART IRQ not delivered",
    );
    let first_entries = ENTRIES.load(Ordering::Relaxed);
    assert!((1..=2).contains(&first_entries));

    println!("RV32_PLIC_REARM_INPUT>");
    wait_for(console::rx_ready, "second host UART input never arrived");
    assert!(!external_pending(), "PLIC did not apply the handler's mask");
    assert_eq!(ENTRIES.load(Ordering::Relaxed), first_entries);
    irq::set_enable(line, true).expect("rearm UART after handler mask");
    wait_for(
        || BYTES.load(Ordering::Relaxed) == 0x410a420a,
        "second UART IRQ not delivered",
    );
    assert!(!external_pending(), "PLIC still has a pending external IRQ");
    assert_eq!(
        IRQ_ERRORS.load(Ordering::Relaxed),
        0,
        "invalid IRQ context or mask"
    );
    assert_eq!(BYTE_COUNT.load(Ordering::Relaxed), 4);
    let entries = ENTRIES.load(Ordering::Relaxed);
    assert!((1..=2).contains(&(entries - first_entries)));
    assert_eq!(
        EMPTY_ENTRIES.load(Ordering::Relaxed),
        0,
        "spurious repeat IRQ"
    );
    assert!(!console::rx_ready(), "UART RX was not acknowledged");

    console::set_rx_interrupt_enabled(false);
    irq::disable_irq(handle).expect("disable UART PLIC IRQ");
    irq::free_irq(handle).expect("free UART RX IRQ");
    println!("RV32_PLIC_OK source=10 entries={entries} empty=0 bytes=410a420a");
}
