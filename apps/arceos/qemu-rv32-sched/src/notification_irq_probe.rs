use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use ax_runtime::task::thread::ThreadState;
use ax_std::{
    os::arceos::modules::ax_hal::irq::{self, AutoEnable, IrqRequest, IrqReturn, IrqSource},
    println,
    sync::TaskNotification,
    thread,
    time::{Duration, Instant},
};
use axplat_qemu_riscv32::{config::UART_IRQ_NUMBER, console};

const VALUE: u32 = 0xc100_004e;
static IRQ_BYTES: AtomicU32 = AtomicU32::new(0);
static SENT: AtomicBool = AtomicBool::new(false);
static RESUMED: AtomicBool = AtomicBool::new(false);

fn receiver() {
    assert_eq!(TaskNotification::wait(None), Ok(VALUE));
    assert!(SENT.load(Ordering::Acquire));
    RESUMED.store(true, Ordering::Release);
}

pub(super) fn run() {
    let target = ax_runtime::thread::builder("uart-notification-rx".into())
        .spawn(receiver)
        .expect("spawn notification receiver");
    let sender = target.notification_sender();
    let line = irq::resolve_irq_source(IrqSource::ControllerLine {
        domain: irq::RISCV_PLIC_DOMAIN,
        hwirq: irq::HwIrq(UART_IRQ_NUMBER),
    })
    .expect("resolve UART PLIC source");
    let handle = irq::request_irq(
        line,
        IrqRequest::new(move |_| {
            let hardirq = irq::in_irq_context() && irq::interrupted_context().is_some();
            let mut count = 0;
            for _ in 0..16 {
                let Some(byte) = console::read_byte() else {
                    break;
                };
                count += 1;
                if byte == b'N' && hardirq && sender.send_from_isr(VALUE).is_ok() {
                    SENT.store(true, Ordering::Release);
                }
            }
            IRQ_BYTES.fetch_add(count, Ordering::Release);
            if count == 0 {
                IrqReturn::Unhandled
            } else {
                IrqReturn::Handled
            }
        })
        .auto_enable(AutoEnable::Yes),
    )
    .expect("request notification UART RX IRQ");
    console::set_rx_interrupt_enabled(true);

    let start = Instant::now();
    while target.state() != ThreadState::Blocked {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "receiver did not block in notification wait"
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(IRQ_BYTES.load(Ordering::Acquire), 0);
    println!("RV32_NOTIFICATION_IRQ_BLOCKED_INPUT>");
    let start = Instant::now();
    while IRQ_BYTES.load(Ordering::Acquire) < 2 || !RESUMED.load(Ordering::Acquire) {
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "IRQ did not wake notification receiver: bytes={} sent={}",
            IRQ_BYTES.load(Ordering::Acquire),
            SENT.load(Ordering::Acquire)
        );
        thread::sleep(Duration::from_millis(1));
    }
    assert_eq!(IRQ_BYTES.load(Ordering::Acquire), 2);
    console::set_rx_interrupt_enabled(false);
    irq::disable_irq(handle).expect("disable notification UART RX IRQ");
    irq::free_irq(handle).expect("free notification UART RX IRQ");
    assert_eq!(target.join().expect("join notification receiver"), 0);
    println!("RV32_NOTIFICATION_IRQ_OK bytes=2 value={VALUE:08x}");
}
