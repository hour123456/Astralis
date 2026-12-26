//! COM1 (`0x3F8`) 16550 UART serial logger for UEFI boot stage diagnostics.
//!
//! Uses direct x86-64 port I/O so logging remains operational both before and
//! after `ExitBootServices`, producing clean traces under QEMU `-serial stdio`.

use core::arch::asm;
use core::fmt::{self, Write};

const COM1_BASE: u16 = 0x3F8;
const REG_DATA: u16 = COM1_BASE;
const REG_IER: u16 = COM1_BASE + 1;
const REG_FCR: u16 = COM1_BASE + 2;
const REG_LCR: u16 = COM1_BASE + 3;
const REG_MCR: u16 = COM1_BASE + 4;
const REG_LSR: u16 = COM1_BASE + 5;

const LSR_THRE: u8 = 1 << 5;
const TX_SPIN_LIMIT: usize = 100_000;

#[inline]
unsafe fn outb(port: u16, value: u8) {
    asm!(
        "out dx, al",
        in("dx") port,
        in("al") value,
        options(nomem, nostack, preserves_flags),
    );
}

#[inline]
unsafe fn inb(port: u16) -> u8 {
    let value: u8;
    asm!(
        "in al, dx",
        out("al") value,
        in("dx") port,
        options(nomem, nostack, preserves_flags),
    );
    value
}

/// Initializes COM1 (`0x3F8`) to 115200 baud, 8N1, FIFO enabled.
pub fn init() {
    unsafe {
        outb(REG_IER, 0x00); // Disable all UART interrupts
        outb(REG_LCR, 0x80); // Enable DLAB to set baud rate divisor
        outb(REG_DATA, 0x01); // Divisor low byte: 1 -> 115200 baud
        outb(REG_IER, 0x00); // Divisor high byte: 0
        outb(REG_LCR, 0x03); // 8 data bits, no parity, 1 stop bit (8N1)
        outb(REG_FCR, 0xC7); // Enable FIFO, clear RX/TX queues, 14-byte threshold
        outb(REG_MCR, 0x0B); // DTR + RTS + OUT2
    }
}

/// Transmits a single raw byte on COM1 with a bounded wait so hardware without
/// a physical 16550 UART never hangs.
pub fn write_byte(byte: u8) {
    unsafe {
        for _ in 0..TX_SPIN_LIMIT {
            if (inb(REG_LSR) & LSR_THRE) != 0 {
                outb(REG_DATA, byte);
                return;
            }
            core::hint::spin_loop();
        }
    }
}

/// Zero-sized `fmt::Write` handle targeting COM1.
pub struct SerialWriter;

impl Write for SerialWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        for b in s.bytes() {
            if b == b'\n' {
                write_byte(b'\r');
            }
            write_byte(b);
        }
        Ok(())
    }
}

#[doc(hidden)]
pub fn _print(args: fmt::Arguments<'_>) {
    let _ = SerialWriter.write_fmt(args);
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => {
        $crate::serial::_print(core::format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! serial_println {
    () => {
        $crate::serial_print!("\n")
    };
    ($($arg:tt)*) => {
        $crate::serial::_print(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}
