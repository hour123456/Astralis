//! COM1 (`0x3F8`) serial debug console for 64-bit Legacy BIOS Stage 2.

use core::fmt::{self, Write};

const COM1_DATA: u16 = 0x3F8;
const COM1_LSR: u16 = 0x3FD;

/// Zero-sized COM1 writer usable with `core::fmt::Write`.
pub struct SerialPort;

impl SerialPort {
    /// Writes a single byte to COM1 with a bounded spin timeout so headless
    /// real hardware without a UART never deadlocks.
    #[inline]
    pub fn write_byte(b: u8) {
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        unsafe {
            for _ in 0..65_536u32 {
                if (inb(COM1_LSR) & 0x20) != 0 {
                    break;
                }
            }
            outb(COM1_DATA, b);
        }
        #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
        let _ = (b, COM1_DATA, COM1_LSR);
    }

    /// Writes a UTF-8 string to COM1, expanding `\n` to `\r\n`.
    pub fn write_str_raw(s: &str) {
        for b in s.bytes() {
            if b == b'\n' {
                Self::write_byte(b'\r');
            }
            Self::write_byte(b);
        }
    }
}

impl Write for SerialPort {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        Self::write_str_raw(s);
        Ok(())
    }
}

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[inline]
unsafe fn inb(port: u16) -> u8 {
    let val: u8;
    core::arch::asm!(
        "in al, dx",
        in("dx") port,
        out("al") val,
        options(nomem, nostack, preserves_flags),
    );
    val
}

#[cfg(all(target_arch = "x86_64", target_os = "none"))]
#[inline]
unsafe fn outb(port: u16, val: u8) {
    core::arch::asm!(
        "out dx, al",
        in("dx") port,
        in("al") val,
        options(nomem, nostack, preserves_flags),
    );
}

#[macro_export]
macro_rules! serial_print {
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = write!($crate::serial::SerialPort, $($arg)*);
    }};
}

#[macro_export]
macro_rules! serial_println {
    () => {{
        $crate::serial::SerialPort::write_str_raw("\n");
    }};
    ($($arg:tt)*) => {{
        use core::fmt::Write;
        let _ = writeln!($crate::serial::SerialPort, $($arg)*);
    }};
}
