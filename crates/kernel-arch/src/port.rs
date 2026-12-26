//! Safe-wrapped x86-64 port I/O primitives and COM1 (`0x3F8`) 16550A serial logger.
//!
//! Provides typed and free-function wrappers around x86 `in`/`out` instructions plus a
//! lock-protected COM1 UART driver implementing [`core::fmt::Write`] and the
//! [`crate::serial_print!`] / [`crate::serial_println!`] macros.

use astralis_abi::SpinLock;
use core::fmt::{self, Write};

/// Standard I/O base port for COM1 (UART0).
pub const COM1_PORT: u16 = 0x03F8;
/// Standard I/O base port for COM2 (UART1).
pub const COM2_PORT: u16 = 0x02F8;
/// Legacy POST diagnostic port used for ~1 µs I/O bus delays.
pub const IO_WAIT_PORT: u16 = 0x0080;

/// Base oscillator clock for a standard PC 16550A UART (1.8432 MHz / 16 = 115200 Hz).
pub const UART_BASE_BAUD: u32 = 115_200;

/// UART register offsets from the COM base port.
mod uart_reg {
    pub const DATA: u16 = 0; // RBR / THR (DLAB=0) or DLL (DLAB=1)
    pub const IER: u16 = 1; // Interrupt Enable (DLAB=0) or DLM (DLAB=1)
    pub const FCR: u16 = 2; // FIFO Control Register (write)
    pub const LCR: u16 = 3; // Line Control Register
    pub const MCR: u16 = 4; // Modem Control Register
    pub const LSR: u16 = 5; // Line Status Register
}

/// Line Status Register bit masks.
const LSR_DATA_READY: u8 = 1 << 0;
const LSR_TX_EMPTY: u8 = 1 << 5;

/// Bounded wait iterations when polling UART LSR so systems without a physical COM1 never hang.
const UART_TX_POLL_LIMIT: usize = 8_192;

/// Reads a single byte (`u8`) from the specified x86 I/O port.
#[inline]
pub fn inb(port: u16) -> u8 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let value: u8;
        core::arch::asm!(
            "in al, dx",
            in("dx") port,
            out("al") value,
            options(nomem, nostack, preserves_flags),
        );
        value
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = port;
        0
    }
}

/// Writes a single byte (`u8`) to the specified x86 I/O port.
#[inline]
pub fn outb(port: u16, value: u8) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!(
            "out dx, al",
            in("dx") port,
            in("al") value,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (port, value);
    }
}

/// Reads a 16-bit word (`u16`) from the specified x86 I/O port.
#[inline]
pub fn inw(port: u16) -> u16 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let value: u16;
        core::arch::asm!(
            "in ax, dx",
            in("dx") port,
            out("ax") value,
            options(nomem, nostack, preserves_flags),
        );
        value
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = port;
        0
    }
}

/// Writes a 16-bit word (`u16`) to the specified x86 I/O port.
#[inline]
pub fn outw(port: u16, value: u16) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!(
            "out dx, ax",
            in("dx") port,
            in("ax") value,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (port, value);
    }
}

/// Reads a 32-bit doubleword (`u32`) from the specified x86 I/O port.
#[inline]
pub fn inl(port: u16) -> u32 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let value: u32;
        core::arch::asm!(
            "in eax, dx",
            in("dx") port,
            out("eax") value,
            options(nomem, nostack, preserves_flags),
        );
        value
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = port;
        0
    }
}

/// Writes a 32-bit doubleword (`u32`) to the specified x86 I/O port.
#[inline]
pub fn outl(port: u16, value: u32) {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!(
            "out dx, eax",
            in("dx") port,
            in("eax") value,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (port, value);
    }
}

/// Performs a short (~1 µs) I/O delay by writing `0` to legacy POST port `0x80`.
#[inline]
pub fn io_wait() {
    outb(IO_WAIT_PORT, 0);
}

/// Typed wrapper around an x86 I/O port address.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IoPort {
    address: u16,
}

impl IoPort {
    /// Creates a new handle to the given 16-bit I/O port address.
    pub const fn new(address: u16) -> Self {
        Self { address }
    }

    /// Returns the raw 16-bit port address.
    pub const fn address(self) -> u16 {
        self.address
    }

    /// Returns a new [`IoPort`] offset by `delta` bytes.
    pub const fn offset(self, delta: u16) -> Self {
        Self {
            address: self.address.wrapping_add(delta),
        }
    }

    #[inline]
    pub fn read_u8(self) -> u8 {
        inb(self.address)
    }

    #[inline]
    pub fn write_u8(self, value: u8) {
        outb(self.address, value);
    }

    #[inline]
    pub fn read_u16(self) -> u16 {
        inw(self.address)
    }

    #[inline]
    pub fn write_u16(self, value: u16) {
        outw(self.address, value);
    }

    #[inline]
    pub fn read_u32(self) -> u32 {
        inl(self.address)
    }

    #[inline]
    pub fn write_u32(self, value: u32) {
        outl(self.address, value);
    }
}

/// Computes the 16550A baud-rate divisor latch value for `baud_rate`.
///
/// Returns `None` if `baud_rate` is zero or exceeds [`UART_BASE_BAUD`].
pub const fn uart_baud_divisor(baud_rate: u32) -> Option<u16> {
    if baud_rate == 0 || baud_rate > UART_BASE_BAUD {
        return None;
    }
    let divisor = UART_BASE_BAUD / baud_rate;
    if divisor == 0 || divisor > u16::MAX as u32 {
        None
    } else {
        Some(divisor as u16)
    }
}

/// 16550A-compatible PC serial UART driver (COM1/COM2).
pub struct SerialPort {
    base: u16,
    initialized: bool,
    present: bool,
}

impl SerialPort {
    /// Constructs an uninitialized serial port handle at `base`.
    pub const fn new(base: u16) -> Self {
        Self {
            base,
            initialized: false,
            present: true,
        }
    }

    /// Returns the I/O base address of this UART.
    pub const fn base_port(&self) -> u16 {
        self.base
    }

    /// Returns `true` if [`Self::init`] has completed.
    pub const fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Initializes the UART to 115200 baud, 8N1, FIFO enabled.
    ///
    /// Performs a 16550A loopback probe and gracefully marks the port non-present on
    /// bare-metal boards lacking a legacy SuperIO UART so logging never hangs.
    pub fn init(&mut self) {
        self.init_with_baud(115_200);
    }

    /// Initializes the UART to `baud_rate`, 8 data bits, no parity, 1 stop bit.
    pub fn init_with_baud(&mut self, baud_rate: u32) {
        let divisor = uart_baud_divisor(baud_rate).unwrap_or(1);

        // Disable all UART interrupts.
        outb(self.base + uart_reg::IER, 0x00);
        // Enable DLAB to set baud divisor.
        outb(self.base + uart_reg::LCR, 0x80);
        outb(self.base + uart_reg::DATA, (divisor & 0xFF) as u8);
        outb(self.base + uart_reg::IER, ((divisor >> 8) & 0xFF) as u8);
        // 8 bits, no parity, 1 stop bit; clears DLAB.
        outb(self.base + uart_reg::LCR, 0x03);
        // Enable FIFO, clear RX/TX queues, 14-byte trigger threshold.
        outb(self.base + uart_reg::FCR, 0xC7);
        // IRQs enabled, RTS/DSR set.
        outb(self.base + uart_reg::MCR, 0x0B);

        // Probe hardware presence using local loopback test.
        outb(self.base + uart_reg::MCR, 0x1E);
        outb(self.base + uart_reg::DATA, 0xAE);
        let loopback = inb(self.base + uart_reg::DATA);

        // Restore normal operating mode (DTR + RTS + OUT1 + OUT2).
        outb(self.base + uart_reg::MCR, 0x0F);

        // Treat UART as present if loopback matches OR if LSR looks live (non-floating).
        let lsr = inb(self.base + uart_reg::LSR);
        self.present = loopback == 0xAE || (lsr != 0xFF && (lsr & LSR_TX_EMPTY) != 0);
        self.initialized = true;
    }

    /// Sends a single raw byte, waiting briefly for the transmitter holding register.
    pub fn write_byte(&self, byte: u8) {
        if !self.present {
            return;
        }
        for _ in 0..UART_TX_POLL_LIMIT {
            if (inb(self.base + uart_reg::LSR) & LSR_TX_EMPTY) != 0 {
                break;
            }
            core::hint::spin_loop();
        }
        outb(self.base + uart_reg::DATA, byte);
    }

    /// Non-blocking read of a byte from the UART receive buffer, if available.
    pub fn try_read_byte(&self) -> Option<u8> {
        if !self.present {
            return None;
        }
        if (inb(self.base + uart_reg::LSR) & LSR_DATA_READY) != 0 {
            Some(inb(self.base + uart_reg::DATA))
        } else {
            None
        }
    }
}

impl Write for SerialPort {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if !self.initialized {
            self.init();
        }
        for byte in s.bytes() {
            if byte == b'\n' {
                self.write_byte(b'\r');
            }
            self.write_byte(byte);
        }
        Ok(())
    }
}

/// Global lock-protected COM1 (`0x3F8`) serial console.
pub static COM1: SpinLock<SerialPort> = SpinLock::new(SerialPort::new(COM1_PORT));

/// Explicitly initializes the global COM1 serial port (115200 8N1).
pub fn init_serial() {
    COM1.lock().init();
}

/// Internal formatting helper invoked by [`crate::serial_print!`] and [`crate::serial_println!`].
#[doc(hidden)]
pub fn _serial_print(args: fmt::Arguments<'_>) {
    // Guard against deadlocking if an IRQ fires while COM1 is held on the same CPU.
    let was_enabled = crate::cpu::interrupts_enabled();
    if was_enabled {
        crate::cpu::cli();
    }
    {
        let mut serial = COM1.lock();
        let _ = serial.write_fmt(args);
    }
    if was_enabled {
        crate::cpu::sti();
    }
}

/// Writes formatted text to the global COM1 (`0x3F8`) serial port without a trailing newline.
#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => {
        $crate::port::_serial_print(core::format_args!($($arg)*))
    };
}

/// Writes formatted text followed by `\r\n` to the global COM1 (`0x3F8`) serial port.
#[macro_export]
macro_rules! serial_println {
    () => {
        $crate::serial_print!("\n")
    };
    ($fmt:expr) => {
        $crate::serial_print!(concat!($fmt, "\n"))
    };
    ($fmt:expr, $($arg:tt)*) => {
        $crate::serial_print!(concat!($fmt, "\n"), $($arg)*)
    };
}
