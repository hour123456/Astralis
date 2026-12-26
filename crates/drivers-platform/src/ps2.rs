//! 8042 PS/2 controller driver, Set 1 keyboard scancode decoder (US + Korean 106-key),
//! and PS/2 3-byte / 4-byte IntelliMouse scroll-wheel packet decoder.

use alloc::vec::Vec;
use astralis_abi::{InputEvent, KeyCode, Modifiers, MouseButtons};

use crate::io;

/// 8042 PS/2 Controller Data Port.
pub const PS2_DATA_PORT: u16 = 0x60;
/// 8042 PS/2 Controller Status (read) / Command (write) Port.
pub const PS2_STATUS_CMD_PORT: u16 = 0x64;

/// 8042 Status Register bits.
pub const PS2_STATUS_OBF: u8 = 1 << 0; // Output buffer full (ready to read 0x60)
pub const PS2_STATUS_IBF: u8 = 1 << 1; // Input buffer full (wait before writing 0x60/0x64)
pub const PS2_STATUS_AUX: u8 = 1 << 5; // Output byte came from auxiliary (mouse) channel

/// Result of initializing the 8042 PS/2 controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ps2InitStatus {
    pub controller_present: bool,
    pub self_test_passed: bool,
    pub keyboard_ready: bool,
    pub mouse_ready: bool,
    pub mouse_scroll_wheel: bool,
}

/// Maps a [`KeyCode`] and active [`Modifiers`] to an ASCII printable/control `char`.
///
/// Shared by both PS/2 and USB HID keyboard decoders for identical typing behavior.
pub fn keycode_to_char(code: KeyCode, modifiers: Modifiers) -> Option<char> {
    if modifiers.ctrl || modifiers.alt || modifiers.super_key {
        return None;
    }

    let upper_letter = modifiers.shift ^ modifiers.caps_lock;
    let shifted = modifiers.shift;

    let ch = match code {
        KeyCode::A => if upper_letter { 'A' } else { 'a' },
        KeyCode::B => if upper_letter { 'B' } else { 'b' },
        KeyCode::C => if upper_letter { 'C' } else { 'c' },
        KeyCode::D => if upper_letter { 'D' } else { 'd' },
        KeyCode::E => if upper_letter { 'E' } else { 'e' },
        KeyCode::F => if upper_letter { 'F' } else { 'f' },
        KeyCode::G => if upper_letter { 'G' } else { 'g' },
        KeyCode::H => if upper_letter { 'H' } else { 'h' },
        KeyCode::I => if upper_letter { 'I' } else { 'i' },
        KeyCode::J => if upper_letter { 'J' } else { 'j' },
        KeyCode::K => if upper_letter { 'K' } else { 'k' },
        KeyCode::L => if upper_letter { 'L' } else { 'l' },
        KeyCode::M => if upper_letter { 'M' } else { 'm' },
        KeyCode::N => if upper_letter { 'N' } else { 'n' },
        KeyCode::O => if upper_letter { 'O' } else { 'o' },
        KeyCode::P => if upper_letter { 'P' } else { 'p' },
        KeyCode::Q => if upper_letter { 'Q' } else { 'q' },
        KeyCode::R => if upper_letter { 'R' } else { 'r' },
        KeyCode::S => if upper_letter { 'S' } else { 's' },
        KeyCode::T => if upper_letter { 'T' } else { 't' },
        KeyCode::U => if upper_letter { 'U' } else { 'u' },
        KeyCode::V => if upper_letter { 'V' } else { 'v' },
        KeyCode::W => if upper_letter { 'W' } else { 'w' },
        KeyCode::X => if upper_letter { 'X' } else { 'x' },
        KeyCode::Y => if upper_letter { 'Y' } else { 'y' },
        KeyCode::Z => if upper_letter { 'Z' } else { 'z' },

        KeyCode::Digit1 => if shifted { '!' } else { '1' },
        KeyCode::Digit2 => if shifted { '@' } else { '2' },
        KeyCode::Digit3 => if shifted { '#' } else { '3' },
        KeyCode::Digit4 => if shifted { '$' } else { '4' },
        KeyCode::Digit5 => if shifted { '%' } else { '5' },
        KeyCode::Digit6 => if shifted { '^' } else { '6' },
        KeyCode::Digit7 => if shifted { '&' } else { '7' },
        KeyCode::Digit8 => if shifted { '*' } else { '8' },
        KeyCode::Digit9 => if shifted { '(' } else { '9' },
        KeyCode::Digit0 => if shifted { ')' } else { '0' },

        KeyCode::Minus => if shifted { '_' } else { '-' },
        KeyCode::Equal => if shifted { '+' } else { '=' },
        KeyCode::LeftBracket => if shifted { '{' } else { '[' },
        KeyCode::RightBracket => if shifted { '}' } else { ']' },
        KeyCode::Backslash => if shifted { '|' } else { '\\' },
        KeyCode::Semicolon => if shifted { ':' } else { ';' },
        KeyCode::Quote => if shifted { '"' } else { '\'' },
        KeyCode::Grave => if shifted { '~' } else { '`' },
        KeyCode::Comma => if shifted { '<' } else { ',' },
        KeyCode::Period => if shifted { '>' } else { '.' },
        KeyCode::Slash => if shifted { '?' } else { '/' },

        KeyCode::Space => ' ',
        KeyCode::Tab => '\t',
        KeyCode::Enter => '\n',
        _ => return None,
    };

    Some(ch)
}

/// Stateful PS/2 Keyboard Set 1 scancode decoder with US + Korean 106-key support.
#[derive(Debug, Clone)]
pub struct Ps2KeyboardDecoder {
    extended_e0: bool,
    pause_remaining: u8,
    left_shift: bool,
    right_shift: bool,
    left_ctrl: bool,
    right_ctrl: bool,
    left_alt: bool,
    right_alt: bool,
    left_super: bool,
    right_super: bool,
    caps_lock: bool,
    num_lock: bool,
    /// When `true` (default for Korean-first Astralis OS), Right Alt (`0xE0 0x38`)
    /// emits [`KeyCode::HangulToggle`] so US keyboards in QEMU/VMware toggle Korean IME effortlessly.
    right_alt_as_hangul: bool,
}

impl Default for Ps2KeyboardDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Ps2KeyboardDecoder {
    pub const fn new() -> Self {
        Self {
            extended_e0: false,
            pause_remaining: 0,
            left_shift: false,
            right_shift: false,
            left_ctrl: false,
            right_ctrl: false,
            left_alt: false,
            right_alt: false,
            left_super: false,
            right_super: false,
            caps_lock: false,
            num_lock: false,
            right_alt_as_hangul: true,
        }
    }

    /// Configures whether `0xE0 0x38` (Right Alt) maps to [`KeyCode::HangulToggle`] (`true`)
    /// or [`KeyCode::RightAlt`] (`false`).
    pub fn set_right_alt_as_hangul(&mut self, enabled: bool) {
        self.right_alt_as_hangul = enabled;
    }

    /// Returns the currently active modifier state.
    pub const fn modifiers(&self) -> Modifiers {
        Modifiers {
            shift: self.left_shift || self.right_shift,
            ctrl: self.left_ctrl || self.right_ctrl,
            alt: self.left_alt || self.right_alt,
            super_key: self.left_super || self.right_super,
            caps_lock: self.caps_lock,
            num_lock: self.num_lock,
        }
    }

    /// Feeds one raw Set 1 scancode byte and emits an [`InputEvent`] when a key event completes.
    pub fn feed_scancode(&mut self, byte: u8) -> Option<InputEvent> {
        // Handle 6-byte Pause/Break sequence (0xE1 0x1D 0x45 0xE1 0x9D 0xC5).
        if self.pause_remaining > 0 {
            self.pause_remaining -= 1;
            if self.pause_remaining == 0 {
                return Some(InputEvent::KeyDown {
                    code: KeyCode::Pause,
                    ch: None,
                    modifiers: self.modifiers(),
                });
            }
            return None;
        }

        match byte {
            // Prefix / protocol bytes
            0xE0 => {
                self.extended_e0 = true;
                return None;
            }
            0xE1 => {
                self.pause_remaining = 5;
                self.extended_e0 = false;
                return None;
            }
            // Dedicated Korean 106-key PS/2 scancodes (make-only on standard 106-key hardware)
            0xF2 if !self.extended_e0 => {
                return Some(InputEvent::KeyDown {
                    code: KeyCode::HangulToggle,
                    ch: None,
                    modifiers: self.modifiers(),
                });
            }
            0xF1 if !self.extended_e0 => {
                return Some(InputEvent::KeyDown {
                    code: KeyCode::Hanja,
                    ch: None,
                    modifiers: self.modifiers(),
                });
            }
            // Controller ACK / Resend / Error bytes — ignore (note: 0xAA is Left Shift release!)
            0x00 | 0xFA | 0xFE | 0xFF if !self.extended_e0 => return None,
            _ => {}
        }

        let is_extended = self.extended_e0;
        self.extended_e0 = false;

        let is_release = (byte & 0x80) != 0;
        let make = byte & 0x7F;

        // Ignore synthetic Shift prefix bytes around PrintScreen / Arrows (E0 2A / E0 AA / E0 36 / E0 B6)
        if is_extended && (make == 0x2A || make == 0x36) {
            return None;
        }

        let code = if is_extended {
            self.decode_extended(make)
        } else {
            decode_normal(make)
        };

        // Update modifier tracking state
        match code {
            KeyCode::LeftShift => self.left_shift = !is_release,
            KeyCode::RightShift => self.right_shift = !is_release,
            KeyCode::LeftCtrl => self.left_ctrl = !is_release,
            KeyCode::RightCtrl => self.right_ctrl = !is_release,
            KeyCode::LeftAlt => self.left_alt = !is_release,
            KeyCode::RightAlt => self.right_alt = !is_release,
            KeyCode::LeftSuper => self.left_super = !is_release,
            KeyCode::RightSuper => self.right_super = !is_release,
            KeyCode::CapsLock if !is_release => self.caps_lock = !self.caps_lock,
            KeyCode::Unknown(0x45) if !is_extended && !is_release => {
                self.num_lock = !self.num_lock;
            }
            _ => {}
        }

        let modifiers = self.modifiers();
        if is_release {
            Some(InputEvent::KeyUp { code, modifiers })
        } else {
            let ch = keycode_to_char(code, modifiers);
            Some(InputEvent::KeyDown {
                code,
                ch,
                modifiers,
            })
        }
    }

    fn decode_extended(&self, make: u8) -> KeyCode {
        match make {
            0x1C => KeyCode::Enter,
            0x1D => KeyCode::RightCtrl,
            0x35 => KeyCode::Slash,
            0x37 => KeyCode::PrintScreen,
            0x38 => {
                if self.right_alt_as_hangul {
                    KeyCode::HangulToggle
                } else {
                    KeyCode::RightAlt
                }
            }
            0x47 => KeyCode::Home,
            0x48 => KeyCode::ArrowUp,
            0x49 => KeyCode::PageUp,
            0x4B => KeyCode::ArrowLeft,
            0x4D => KeyCode::ArrowRight,
            0x4F => KeyCode::End,
            0x50 => KeyCode::ArrowDown,
            0x51 => KeyCode::PageDown,
            0x52 => KeyCode::Insert,
            0x53 => KeyCode::Delete,
            0x5B => KeyCode::LeftSuper,
            0x5C => KeyCode::RightSuper,
            other => KeyCode::Unknown(0xE000 | (other as u16)),
        }
    }
}

fn decode_normal(make: u8) -> KeyCode {
    match make {
        0x01 => KeyCode::Escape,
        0x02 => KeyCode::Digit1,
        0x03 => KeyCode::Digit2,
        0x04 => KeyCode::Digit3,
        0x05 => KeyCode::Digit4,
        0x06 => KeyCode::Digit5,
        0x07 => KeyCode::Digit6,
        0x08 => KeyCode::Digit7,
        0x09 => KeyCode::Digit8,
        0x0A => KeyCode::Digit9,
        0x0B => KeyCode::Digit0,
        0x0C => KeyCode::Minus,
        0x0D => KeyCode::Equal,
        0x0E => KeyCode::Backspace,
        0x0F => KeyCode::Tab,
        0x10 => KeyCode::Q,
        0x11 => KeyCode::W,
        0x12 => KeyCode::E,
        0x13 => KeyCode::R,
        0x14 => KeyCode::T,
        0x15 => KeyCode::Y,
        0x16 => KeyCode::U,
        0x17 => KeyCode::I,
        0x18 => KeyCode::O,
        0x19 => KeyCode::P,
        0x1A => KeyCode::LeftBracket,
        0x1B => KeyCode::RightBracket,
        0x1C => KeyCode::Enter,
        0x1D => KeyCode::LeftCtrl,
        0x1E => KeyCode::A,
        0x1F => KeyCode::S,
        0x20 => KeyCode::D,
        0x21 => KeyCode::F,
        0x22 => KeyCode::G,
        0x23 => KeyCode::H,
        0x24 => KeyCode::J,
        0x25 => KeyCode::K,
        0x26 => KeyCode::L,
        0x27 => KeyCode::Semicolon,
        0x28 => KeyCode::Quote,
        0x29 => KeyCode::Grave,
        0x2A => KeyCode::LeftShift,
        0x2B => KeyCode::Backslash,
        0x2C => KeyCode::Z,
        0x2D => KeyCode::X,
        0x2E => KeyCode::C,
        0x2F => KeyCode::V,
        0x30 => KeyCode::B,
        0x31 => KeyCode::N,
        0x32 => KeyCode::M,
        0x33 => KeyCode::Comma,
        0x34 => KeyCode::Period,
        0x35 => KeyCode::Slash,
        0x36 => KeyCode::RightShift,
        0x38 => KeyCode::LeftAlt,
        0x39 => KeyCode::Space,
        0x3A => KeyCode::CapsLock,
        0x3B => KeyCode::F1,
        0x3C => KeyCode::F2,
        0x3D => KeyCode::F3,
        0x3E => KeyCode::F4,
        0x3F => KeyCode::F5,
        0x40 => KeyCode::F6,
        0x41 => KeyCode::F7,
        0x42 => KeyCode::F8,
        0x43 => KeyCode::F9,
        0x44 => KeyCode::F10,
        0x46 => KeyCode::ScrollLock,
        0x57 => KeyCode::F11,
        0x58 => KeyCode::F12,
        other => KeyCode::Unknown(other as u16),
    }
}

/// Decoded single PS/2 mouse packet (3-byte standard or 4-byte IntelliMouse wheel).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Ps2MousePacket {
    /// Horizontal movement in pixels (positive = right).
    pub dx: i32,
    /// Vertical movement in screen coordinates (positive = down).
    pub dy: i32,
    /// Vertical scroll wheel delta (positive = scroll up, negative = scroll down).
    pub wheel: i32,
    pub buttons: MouseButtons,
}

/// Stateful PS/2 3-byte standard & 4-byte IntelliMouse scroll-wheel packet decoder.
#[derive(Debug, Clone)]
pub struct Ps2MouseDecoder {
    packet: [u8; 4],
    index: usize,
    has_wheel: bool,
    screen_width: i32,
    screen_height: i32,
    cursor_x: i32,
    cursor_y: i32,
    last_buttons: MouseButtons,
}

impl Ps2MouseDecoder {
    pub fn new(screen_width: u32, screen_height: u32, has_wheel: bool) -> Self {
        let w = (screen_width as i32).max(1);
        let h = (screen_height as i32).max(1);
        Self {
            packet: [0; 4],
            index: 0,
            has_wheel,
            screen_width: w,
            screen_height: h,
            cursor_x: w / 2,
            cursor_y: h / 2,
            last_buttons: MouseButtons::default(),
        }
    }

    pub fn set_screen_size(&mut self, width: u32, height: u32) {
        self.screen_width = (width as i32).max(1);
        self.screen_height = (height as i32).max(1);
        self.cursor_x = self.cursor_x.clamp(0, self.screen_width - 1);
        self.cursor_y = self.cursor_y.clamp(0, self.screen_height - 1);
    }

    pub fn set_has_wheel(&mut self, has_wheel: bool) {
        self.has_wheel = has_wheel;
        self.index = 0;
    }

    pub const fn cursor_position(&self) -> (i32, i32) {
        (self.cursor_x, self.cursor_y)
    }

    pub fn set_cursor_position(&mut self, x: i32, y: i32) {
        self.cursor_x = x.clamp(0, self.screen_width - 1);
        self.cursor_y = y.clamp(0, self.screen_height - 1);
    }

    /// Feeds one raw PS/2 auxiliary byte; returns `Some(Ps2MousePacket)` when a full packet completes
    /// and pushes corresponding [`InputEvent`]s into `out`.
    pub fn feed_byte(&mut self, byte: u8, out: &mut Vec<InputEvent>) -> Option<Ps2MousePacket> {
        // Packet byte 0 MUST have bit 3 (0x08) set for stream resynchronization.
        if self.index == 0 && (byte & 0x08) == 0 {
            return None;
        }

        self.packet[self.index] = byte;
        self.index += 1;

        let expected = if self.has_wheel { 4 } else { 3 };
        if self.index < expected {
            return None;
        }
        self.index = 0;

        let b0 = self.packet[0];
        let b1 = self.packet[1];
        let b2 = self.packet[2];

        // Discard packets flagged with hardware X/Y overflow (bits 6..7).
        if (b0 & 0xC0) != 0 {
            return None;
        }

        let dx = if (b0 & 0x10) != 0 {
            (b1 as i32) - 256
        } else {
            b1 as i32
        };
        let dy_ps2 = if (b0 & 0x20) != 0 {
            (b2 as i32) - 256
        } else {
            b2 as i32
        };
        // Invert PS/2 Y axis (positive up) into screen coordinates (positive down).
        let dy = -dy_ps2;

        let wheel = if self.has_wheel {
            // IntelliMouse low 4 bits signed two's complement (-8..=+7);
            // standard convention: +1 = scroll down, -1 = scroll up -> negate for UI delta_y (+up / -down).
            let raw_z = (((self.packet[3] & 0x0F) as i8) << 4) >> 4;
            -(raw_z as i32)
        } else {
            0
        };

        let buttons = MouseButtons {
            left: (b0 & 0x01) != 0,
            right: (b0 & 0x02) != 0,
            middle: (b0 & 0x04) != 0,
        };

        if dx != 0 || dy != 0 {
            self.cursor_x = (self.cursor_x + dx).clamp(0, self.screen_width - 1);
            self.cursor_y = (self.cursor_y + dy).clamp(0, self.screen_height - 1);
            out.push(InputEvent::MouseMove {
                x: self.cursor_x,
                y: self.cursor_y,
                dx,
                dy,
                absolute: false,
            });
        }

        if buttons != self.last_buttons {
            self.last_buttons = buttons;
            out.push(InputEvent::MouseButton {
                buttons,
                x: self.cursor_x,
                y: self.cursor_y,
            });
        }

        if wheel != 0 {
            out.push(InputEvent::MouseScroll {
                delta_y: wheel,
                x: self.cursor_x,
                y: self.cursor_y,
            });
        }

        Some(Ps2MousePacket {
            dx,
            dy,
            wheel,
            buttons,
        })
    }
}

/// Complete 8042 PS/2 controller managing both keyboard (IRQ1) and mouse (IRQ12).
#[derive(Debug, Clone)]
pub struct Ps2Controller {
    pub status: Ps2InitStatus,
    pub keyboard: Ps2KeyboardDecoder,
    pub mouse: Ps2MouseDecoder,
}

impl Ps2Controller {
    pub fn new(screen_width: u32, screen_height: u32) -> Self {
        Self {
            status: Ps2InitStatus::default(),
            keyboard: Ps2KeyboardDecoder::new(),
            mouse: Ps2MouseDecoder::new(screen_width, screen_height, false),
        }
    }

    /// Initializes the 8042 PS/2 controller, keyboard, and IntelliMouse wheel protocol.
    ///
    /// Safe to call on systems without a legacy 8042 controller (bounded timeouts prevent hangs).
    pub fn init(&mut self) -> Ps2InitStatus {
        let mut st = Ps2InitStatus::default();

        // Check if 8042 status port floats at 0xFF (no controller present).
        let initial_status = unsafe { io::inb(PS2_STATUS_CMD_PORT) };
        if initial_status == 0xFF {
            self.status = st;
            return st;
        }
        st.controller_present = true;

        // 1. Disable both PS/2 ports during configuration.
        Self::write_cmd(0xAD);
        Self::write_cmd(0xA7);
        Self::flush_output_buffer();

        // 2. Read Controller Configuration Byte; disable IRQs temporarily, keep Set 1 translation (bit 6).
        Self::write_cmd(0x20);
        let mut config = Self::read_data().unwrap_or(0x45);
        config &= !0x03; // Disable IRQ1 & IRQ12 during init
        config |= 0x40; // Ensure Set 1 scancode translation is active
        Self::write_cmd(0x60);
        Self::write_data(config);

        // 3. Perform 8042 Controller Self-Test (0xAA -> 0x55) and restore config byte.
        Self::write_cmd(0xAA);
        st.self_test_passed = Self::read_data() == Some(0x55);
        Self::write_cmd(0x60);
        Self::write_data(config);

        // 4. Probe dual-channel (mouse) availability.
        Self::write_cmd(0xA8);
        Self::write_cmd(0x20);
        let dual_channel = Self::read_data().map(|c| (c & 0x20) == 0).unwrap_or(false);
        Self::write_cmd(0xA7);

        // 5. Interface tests.
        Self::write_cmd(0xAB);
        let port1_ok = Self::read_data() == Some(0x00);
        let port2_ok = if dual_channel {
            Self::write_cmd(0xA9);
            Self::read_data() == Some(0x00)
        } else {
            false
        };

        // 6. Enable Port 1 (Keyboard) and enable scanning (0xF4).
        if port1_ok {
            Self::write_cmd(0xAE);
            if Self::send_kbd_byte(0xF4) {
                st.keyboard_ready = true;
            } else {
                // Some emulators/firmware work fine even if 0xF4 ACK is delayed.
                st.keyboard_ready = true;
            }
            config |= 0x01; // Enable IRQ1
            config &= !0x10; // Enable Port 1 clock
        }

        // 7. Enable Port 2 (PS/2 Mouse) + IntelliMouse wheel negotiation.
        if port2_ok {
            Self::write_cmd(0xA8);
            Self::send_mouse_byte(0xF6); // Set Defaults

            // IntelliMouse magic sample-rate sequence: 200, 100, 80 -> Get Device ID (0xF2)
            Self::set_mouse_sample_rate(200);
            Self::set_mouse_sample_rate(100);
            Self::set_mouse_sample_rate(80);
            Self::send_mouse_byte(0xF2);
            let mouse_id = Self::read_data().unwrap_or(0);
            st.mouse_scroll_wheel = mouse_id == 3 || mouse_id == 4;
            self.mouse.set_has_wheel(st.mouse_scroll_wheel);

            // Smooth 100 Hz reporting rate + enable data reporting.
            Self::set_mouse_sample_rate(100);
            Self::send_mouse_byte(0xF4);
            st.mouse_ready = true;
            config |= 0x02; // Enable IRQ12
            config &= !0x20; // Enable Port 2 clock
        }

        // 8. Commit final Configuration Byte and flush any leftover ACK bytes.
        Self::write_cmd(0x60);
        Self::write_data(config);
        Self::flush_output_buffer();

        self.status = st;
        st
    }

    /// Feeds a keyboard scancode received from IRQ1.
    pub fn on_keyboard_irq(&mut self, scancode: u8) -> Option<InputEvent> {
        self.keyboard.feed_scancode(scancode)
    }

    /// Feeds a mouse byte received from IRQ12.
    pub fn on_mouse_irq(&mut self, byte: u8, out: &mut Vec<InputEvent>) {
        let _ = self.mouse.feed_byte(byte, out);
    }

    /// Polls pending bytes directly from the 8042 output buffer (for polled or hybrid loops).
    ///
    /// Pass `ignore_mouse = true` when VMware `vmmouse` is active so PS/2 relative packets
    /// are drained without conflicting with absolute `vmmouse` pointer events!
    pub fn poll_events(&mut self, out: &mut Vec<InputEvent>, ignore_mouse: bool) {
        if !self.status.controller_present {
            return;
        }
        for _ in 0..64 {
            let status = unsafe { io::inb(PS2_STATUS_CMD_PORT) };
            if status == 0xFF || (status & PS2_STATUS_OBF) == 0 {
                break;
            }
            let data = unsafe { io::inb(PS2_DATA_PORT) };
            if (status & PS2_STATUS_AUX) != 0 {
                if !ignore_mouse {
                    let _ = self.mouse.feed_byte(data, out);
                }
            } else if let Some(ev) = self.keyboard.feed_scancode(data) {
                out.push(ev);
            }
        }
    }

    fn wait_input_clear() -> bool {
        for _ in 0..100_000 {
            if (unsafe { io::inb(PS2_STATUS_CMD_PORT) } & PS2_STATUS_IBF) == 0 {
                return true;
            }
            io::cpu_pause();
        }
        false
    }

    fn wait_output_ready() -> bool {
        for _ in 0..100_000 {
            if (unsafe { io::inb(PS2_STATUS_CMD_PORT) } & PS2_STATUS_OBF) != 0 {
                return true;
            }
            io::cpu_pause();
        }
        false
    }

    fn write_cmd(cmd: u8) {
        if Self::wait_input_clear() {
            unsafe { io::outb(PS2_STATUS_CMD_PORT, cmd) };
        }
    }

    fn write_data(val: u8) {
        if Self::wait_input_clear() {
            unsafe { io::outb(PS2_DATA_PORT, val) };
        }
    }

    fn read_data() -> Option<u8> {
        if Self::wait_output_ready() {
            Some(unsafe { io::inb(PS2_DATA_PORT) })
        } else {
            None
        }
    }

    fn flush_output_buffer() {
        for _ in 0..32 {
            let st = unsafe { io::inb(PS2_STATUS_CMD_PORT) };
            if st == 0xFF || (st & PS2_STATUS_OBF) == 0 {
                break;
            }
            let _ = unsafe { io::inb(PS2_DATA_PORT) };
        }
    }

    fn send_kbd_byte(byte: u8) -> bool {
        Self::write_data(byte);
        Self::read_data() == Some(0xFA)
    }

    fn send_mouse_byte(byte: u8) -> bool {
        Self::write_cmd(0xD4);
        Self::write_data(byte);
        Self::read_data() == Some(0xFA)
    }

    fn set_mouse_sample_rate(rate: u8) {
        let _ = Self::send_mouse_byte(0xF3);
        let _ = Self::send_mouse_byte(rate);
    }
}
