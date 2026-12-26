//! Non-blocking COM1 (`0x3F8`) serial automation command receiver & parser.
//!
//! Accumulates incoming bytes on every main-loop iteration without ever blocking
//! PS/2, VMware `vmmouse`, or USB HID input.

use alloc::string::{String, ToString};

use aero_installer::parse_theme_config_key;
use astralis_abi::{AeroThemeColor, Language};
use kernel_arch::port::COM1;

use crate::config::parse_lang;

/// Maximum length of a single serial command line.
const MAX_LINE_LEN: usize = 256;

/// Parsed kernel automation command received over COM1 serial.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SerialCommand {
    Ping,
    DumpState,
    AutoInstall { disk_index: usize },
    EnterLive,
    Login,
    OpenApp(String),
    StartMenu,
    TermCmd(String),
    ApplyUpdateLocal,
    SetLang(Language),
    SetTheme(AeroThemeColor),
    Reboot,
    Shutdown,
    Unknown(String),
}

/// Stateful non-blocking line reader for COM1 UART RX.
pub struct SerialCommandReader {
    buf: [u8; MAX_LINE_LEN],
    len: usize,
}

impl SerialCommandReader {
    pub const fn new() -> Self {
        Self {
            buf: [0u8; MAX_LINE_LEN],
            len: 0,
        }
    }

    /// Drains pending COM1 RX bytes (bounded per call) and returns a parsed [`SerialCommand`]
    /// as soon as a complete `\n` or `\r`-terminated line arrives.
    pub fn poll_command(&mut self) -> Option<SerialCommand> {
        for _ in 0..64 {
            let maybe_byte = {
                let port = COM1.lock();
                port.try_read_byte()
            };
            let Some(byte) = maybe_byte else {
                break;
            };

            if byte == b'\n' || byte == b'\r' {
                if self.len > 0 {
                    let line = core::str::from_utf8(&self.buf[..self.len])
                        .unwrap_or("")
                        .trim()
                        .to_string();
                    self.len = 0;
                    if !line.is_empty() {
                        return Some(parse_command(&line));
                    }
                }
            } else if byte == 0x08 || byte == 0x7F {
                if self.len > 0 {
                    self.len -= 1;
                }
            } else if byte >= 0x20 && self.len < MAX_LINE_LEN {
                self.buf[self.len] = byte;
                self.len += 1;
            }
        }
        None
    }
}

/// Parses a trimmed command line into a typed [`SerialCommand`].
pub fn parse_command(line: &str) -> SerialCommand {
    let trimmed = line.trim();
    let mut parts = trimmed.splitn(2, |c: char| c.is_ascii_whitespace());
    let verb = parts.next().unwrap_or("");
    let rest = parts.next().unwrap_or("").trim();

    if verb.eq_ignore_ascii_case("PING") {
        SerialCommand::Ping
    } else if verb.eq_ignore_ascii_case("DUMP_STATE") {
        SerialCommand::DumpState
    } else if verb.eq_ignore_ascii_case("AUTO_INSTALL") {
        let disk_index = if rest.is_empty() {
            0
        } else {
            rest.parse::<usize>().unwrap_or(0)
        };
        SerialCommand::AutoInstall { disk_index }
    } else if verb.eq_ignore_ascii_case("ENTER_LIVE") {
        SerialCommand::EnterLive
    } else if verb.eq_ignore_ascii_case("LOGIN") {
        SerialCommand::Login
    } else if verb.eq_ignore_ascii_case("OPEN_APP") {
        SerialCommand::OpenApp(rest.to_string())
    } else if verb.eq_ignore_ascii_case("START_MENU") {
        SerialCommand::StartMenu
    } else if verb.eq_ignore_ascii_case("TERM_CMD") {
        SerialCommand::TermCmd(rest.to_string())
    } else if verb.eq_ignore_ascii_case("APPLY_UPDATE_LOCAL") {
        SerialCommand::ApplyUpdateLocal
    } else if verb.eq_ignore_ascii_case("SET_LANG") {
        match parse_lang(rest) {
            Some(lang) => SerialCommand::SetLang(lang),
            None => SerialCommand::Unknown(trimmed.to_string()),
        }
    } else if verb.eq_ignore_ascii_case("SET_THEME") {
        match parse_theme_config_key(rest) {
            Some(theme) => SerialCommand::SetTheme(theme),
            None => SerialCommand::Unknown(trimmed.to_string()),
        }
    } else if verb.eq_ignore_ascii_case("REBOOT") {
        SerialCommand::Reboot
    } else if verb.eq_ignore_ascii_case("SHUTDOWN") {
        SerialCommand::Shutdown
    } else {
        SerialCommand::Unknown(trimmed.to_string())
    }
}
