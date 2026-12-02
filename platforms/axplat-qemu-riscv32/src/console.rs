//! Polling NS16550 console driver for the QEMU virt UART.
//!
//! The early boot slice deliberately uses polling only: no interrupt handler,
//! no allocation, and no dependency on the scheduler.

use core::fmt::{self, Write};

use crate::config::UART_BASE;

const RBR_THR_DLL: usize = 0;
const IER_DLM: usize = 1;
const FCR_IIR: usize = 2;
const LCR: usize = 3;
const MCR: usize = 4;
const LSR: usize = 5;

const LSR_DATA_READY: u8 = 1 << 0;
const LSR_THR_EMPTY: u8 = 1 << 5;

#[inline]
fn reg(offset: usize) -> *mut u8 {
    (UART_BASE + offset) as *mut u8
}

/// Reads one UART register.
#[inline]
fn read_reg(offset: usize) -> u8 {
    // SAFETY: the platform owns the mapped UART MMIO aperture and this module
    // is the only writer before the runtime console takes over.
    unsafe { core::ptr::read_volatile(reg(offset)) }
}

/// Writes one UART register.
#[inline]
fn write_reg(offset: usize, value: u8) {
    // SAFETY: the platform owns the mapped UART MMIO aperture and this module
    // is the only writer before the runtime console takes over.
    unsafe { core::ptr::write_volatile(reg(offset), value) }
}

/// Initializes the UART for 8N1 polling operation.
pub fn init() {
    write_reg(IER_DLM, 0x00);
    write_reg(LCR, 0x03);
    write_reg(FCR_IIR, 0x07);
    write_reg(MCR, 0x03);
}

/// Writes one byte, spinning until the transmit holding register is empty.
pub fn write_byte(byte: u8) {
    while read_reg(LSR) & LSR_THR_EMPTY == 0 {
        core::hint::spin_loop();
    }
    write_reg(RBR_THR_DLL, byte);
}

/// Writes all bytes in the slice.
pub fn write_bytes(bytes: &[u8]) {
    for &byte in bytes {
        write_byte(byte);
    }
}

/// Writes a string followed by CRLF.
pub fn write_line(text: &str) {
    write_bytes(text.as_bytes());
    write_bytes(b"\r\n");
}

/// Reads one byte if the UART has one ready.
pub fn read_byte() -> Option<u8> {
    if read_reg(LSR) & LSR_DATA_READY != 0 {
        Some(read_reg(RBR_THR_DLL))
    } else {
        None
    }
}

struct ConsoleWriter;

impl Write for ConsoleWriter {
    fn write_str(&mut self, text: &str) -> fmt::Result {
        write_bytes(text.as_bytes());
        Ok(())
    }
}

/// Formats arguments to the polling console.
pub fn print(args: fmt::Arguments<'_>) {
    let _ = ConsoleWriter.write_fmt(args);
}
