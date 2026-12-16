//! UART0 receive interrupt routing for the polling early console.
//!
//! The boot chain leaves UART0 clocked and its pins muxed. This module only
//! routes source 31 through the Interrupt Matrix to a free CPU-local CLIC line
//! and owns the UART receive interrupt enables; it never reprograms baud rate,
//! pins, or the TX path.

use ax_plat::console::ConsoleIrqEvent;

use crate::{UART0, read_reg, write_reg};

/// CLIC line reserved for the console. Lines 3/7 and 16..48 are reset at boot.
pub(crate) const UART_IRQ: usize = 17;

const UART_SOURCE: u32 = 31;
const UART_ROUTE_CORE0: usize = 0x500d_6000 + 4 * UART_SOURCE as usize; // CORE0_UART0_INTR_MAP_REG
const INT_RAW: usize = UART0 + 0x04;
const INT_ST: usize = UART0 + 0x08;
const INT_ENA: usize = UART0 + 0x0c;
const INT_CLR: usize = UART0 + 0x10;
const CONF0: usize = UART0 + 0x20;
const CONF1: usize = UART0 + 0x24;
const TOUT_CONF: usize = UART0 + 0x64;
const REG_UPDATE: usize = UART0 + 0x98;

const RXFIFO_FULL: u32 = 1 << 0;
const FRAME_ERROR: u32 = 1 << 3;
const PARITY_ERROR: u32 = 1 << 2;
const RXFIFO_OVF: u32 = 1 << 4;
const RXFIFO_TOUT: u32 = 1 << 8;
const RX_EVENTS: u32 = RXFIFO_FULL | RXFIFO_TOUT | PARITY_ERROR | FRAME_ERROR | RXFIFO_OVF;

/// One byte per full interrupt keeps wake latency below the line rate; the
/// timeout also delivers a short, unterminated line without waiting for a
/// second byte. Twenty bit-times are about two characters at 115200 8N1.
const FIFO_FULL_THRESHOLD: u32 = 1;
const RX_TIMEOUT_BITS: u32 = 20;
const RXFIFO_RST: u32 = 1 << 22;

pub(crate) fn route() {
    write_reg(UART_ROUTE_CORE0, UART_IRQ as u32);
}

pub(crate) fn enable() {
    route();
    // Do not clear pending RX status here: a FIFO overflow that happened while
    // the source was throttled (INT_ENA off) must reach handle_irq(), where it
    // triggers the RX FIFO reset. Initialization disables the source first,
    // which clears any earlier pending events.
    let conf1 = read_reg(CONF1);
    write_reg(CONF1, (conf1 & !0xff) | FIFO_FULL_THRESHOLD);
    let tout = read_reg(TOUT_CONF);
    write_reg(
        TOUT_CONF,
        (tout & !(0x3ff << 2)) | (1 << 0) | (RX_TIMEOUT_BITS << 2),
    );
    let enabled = read_reg(INT_ENA);
    write_reg(INT_ENA, enabled | RX_EVENTS);
    sync_regs();
}

/// Commit UART configuration writes and wait for the register sync to finish.
fn sync_regs() {
    write_reg(REG_UPDATE, 1);
    while read_reg(REG_UPDATE) & 1 != 0 {
        core::hint::spin_loop();
    }
}

pub(crate) fn disable() {
    let enabled = read_reg(INT_ENA);
    write_reg(INT_ENA, enabled & !RX_EVENTS);
    write_reg(INT_CLR, RX_EVENTS);
}

pub(crate) fn handle_irq() -> ConsoleIrqEvent {
    let status = read_reg(INT_ST) & RX_EVENTS;
    if status == 0 {
        return ConsoleIrqEvent::empty();
    }
    // Acknowledge exactly the device bits observed; RX drain follows in the
    // caller. INT_CLR is write-one-to-clear.
    write_reg(INT_CLR, status);
    if status & RXFIFO_OVF != 0 {
        reset_rx_fifo();
    }

    events_for_status(status)
}

fn reset_rx_fifo() {
    // An overflow leaves the RX FIFO pointer inconsistent: later bytes are
    // counted but read back as stale FIFO data. Reset the receive FIFO and
    // commit the change through REG_UPDATE before accepting new bytes.
    write_reg(CONF0, read_reg(CONF0) | RXFIFO_RST);
    sync_regs();
    write_reg(CONF0, read_reg(CONF0) & !RXFIFO_RST);
    sync_regs();
}

/// Polling-mode overrun probe: the platform owns the register while the app
/// only sees a boolean. The receive path keeps the same FIFO reset as IRQ mode.
pub(crate) fn poll_overflow() -> bool {
    if read_reg(INT_RAW) & RXFIFO_OVF == 0 {
        return false;
    }
    write_reg(INT_CLR, RX_EVENTS);
    reset_rx_fifo();
    true
}

fn events_for_status(status: u32) -> ConsoleIrqEvent {
    let status = status & RX_EVENTS;
    let mut events = ConsoleIrqEvent::empty();
    if status & (RXFIFO_FULL | RXFIFO_TOUT | RXFIFO_OVF) != 0 {
        events |= ConsoleIrqEvent::RX_READY;
    }
    if status & (PARITY_ERROR | FRAME_ERROR) != 0 {
        events |= ConsoleIrqEvent::RX_ERROR;
    }
    if status & RXFIFO_OVF != 0 {
        events |= ConsoleIrqEvent::OVERRUN;
    }
    events
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_maps_receive_and_error_events_without_tx_bits() {
        assert_eq!(events_for_status(RXFIFO_FULL), ConsoleIrqEvent::RX_READY);
        assert_eq!(events_for_status(RXFIFO_TOUT), ConsoleIrqEvent::RX_READY);
        assert_eq!(
            events_for_status(RXFIFO_OVF),
            ConsoleIrqEvent::RX_READY | ConsoleIrqEvent::OVERRUN
        );
        assert_eq!(
            events_for_status(FRAME_ERROR | PARITY_ERROR),
            ConsoleIrqEvent::RX_ERROR
        );
        assert!(events_for_status(1 << 1).is_empty());
    }
}
