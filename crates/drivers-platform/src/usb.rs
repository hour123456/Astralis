//! Native USB xHCI (USB 3.0+, PCI `0C:03:30`) and EHCI (USB 2.0, PCI `0C:03:20`)
//! controller detection, BIOS-to-OS handoff (`USBLEGSUP`), reset, root-hub port/speed
//! enumeration, and USB HID Boot-Protocol keyboard/mouse decoder with safe polling hook.

use alloc::collections::VecDeque;
use alloc::vec::Vec;
use astralis_abi::{InputEvent, KeyCode, Modifiers, MouseButtons};

use crate::io;
use crate::pci::{PciBarKind, PciDevice};
use crate::ps2::keycode_to_char;

/// PCI Class/Subclass/Prog-IF identifiers for USB Host Controllers.
pub const PCI_CLASS_SERIAL_BUS: u8 = 0x0C;
pub const PCI_SUBCLASS_USB: u8 = 0x03;
pub const PCI_PROGIF_UHCI: u8 = 0x00;
pub const PCI_PROGIF_OHCI: u8 = 0x10;
pub const PCI_PROGIF_EHCI: u8 = 0x20;
pub const PCI_PROGIF_XHCI: u8 = 0x30;

/// USB Host Controller generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbControllerKind {
    Xhci,
    Ehci,
    Ohci,
    Uhci,
}

impl UsbControllerKind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xhci => "USB 3.0+ xHCI",
            Self::Ehci => "USB 2.0 EHCI",
            Self::Ohci => "USB 1.1 OHCI",
            Self::Uhci => "USB 1.1 UHCI",
        }
    }
}

/// Negotiated USB root-hub port speed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbSpeed {
    Disconnected,
    LowSpeed,
    FullSpeed,
    HighSpeed,
    SuperSpeed,
    SuperSpeedPlus,
}

impl UsbSpeed {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Disconnected => "Disconnected",
            Self::LowSpeed => "Low-Speed (1.5 Mbps)",
            Self::FullSpeed => "Full-Speed (12 Mbps)",
            Self::HighSpeed => "High-Speed (480 Mbps)",
            Self::SuperSpeed => "SuperSpeed (5 Gbps)",
            Self::SuperSpeedPlus => "SuperSpeed+ (10+ Gbps)",
        }
    }

    pub const fn speed_kbps(self) -> u32 {
        match self {
            Self::Disconnected => 0,
            Self::LowSpeed => 1_500,
            Self::FullSpeed => 12_000,
            Self::HighSpeed => 480_000,
            Self::SuperSpeed => 5_000_000,
            Self::SuperSpeedPlus => 10_000_000,
        }
    }
}

/// Status of a single USB root-hub port on an xHCI or EHCI controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UsbPortStatus {
    /// 1-based root-hub port index.
    pub port_number: u8,
    pub connected: bool,
    pub enabled: bool,
    pub powered: bool,
    pub in_reset: bool,
    /// For EHCI: `true` if routed to a companion UHCI/OHCI controller.
    pub owner_companion: bool,
    pub speed: UsbSpeed,
    pub raw_portsc: u32,
}

/// Decodes an xHCI Operational `PORTSC` register into a [`UsbPortStatus`].
pub const fn parse_xhci_portsc(port_number: u8, portsc: u32) -> UsbPortStatus {
    let connected = (portsc & (1 << 0)) != 0;
    let enabled = (portsc & (1 << 1)) != 0;
    let in_reset = (portsc & (1 << 4)) != 0;
    let powered = (portsc & (1 << 9)) != 0;
    let speed_id = (portsc >> 10) & 0x0F;

    let speed = if !connected {
        UsbSpeed::Disconnected
    } else {
        match speed_id {
            1 => UsbSpeed::FullSpeed,
            2 => UsbSpeed::LowSpeed,
            3 => UsbSpeed::HighSpeed,
            4 => UsbSpeed::SuperSpeed,
            5..=15 => UsbSpeed::SuperSpeedPlus,
            _ => UsbSpeed::FullSpeed,
        }
    };

    UsbPortStatus {
        port_number,
        connected,
        enabled,
        powered,
        in_reset,
        owner_companion: false,
        speed,
        raw_portsc: portsc,
    }
}

/// Decodes an EHCI Operational `PORTSC` register into a [`UsbPortStatus`].
pub const fn parse_ehci_portsc(port_number: u8, portsc: u32) -> UsbPortStatus {
    let connected = (portsc & (1 << 0)) != 0;
    let enabled = (portsc & (1 << 2)) != 0;
    let in_reset = (portsc & (1 << 8)) != 0;
    let line_status = (portsc >> 10) & 0x03;
    let powered = (portsc & (1 << 12)) != 0;
    let owner_companion = (portsc & (1 << 13)) != 0;

    let speed = if !connected {
        UsbSpeed::Disconnected
    } else if line_status == 0x01 {
        // K-state on D+/D- lines signals Low-Speed (1.5 Mbps) device
        UsbSpeed::LowSpeed
    } else if enabled {
        UsbSpeed::HighSpeed
    } else {
        UsbSpeed::FullSpeed
    };

    UsbPortStatus {
        port_number,
        connected,
        enabled,
        powered,
        in_reset,
        owner_companion,
        speed,
        raw_portsc: portsc,
    }
}

/// Native xHCI (USB 3.0+, PCI `0C:03:30`) Host Controller state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct XhciController {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub mmio_phys: u64,
    pub mmio_virt: u64,
    pub cap_length: u8,
    pub hci_version: u16,
    pub max_slots: u8,
    pub max_intrs: u16,
    pub max_ports: u8,
    pub xecp_offset: u32,
    pub dboff: u32,
    pub rtsoff: u32,
    pub bios_handoff_ok: bool,
    pub reset_ok: bool,
    pub ports: Vec<UsbPortStatus>,
}

impl XhciController {
    /// Detects, claims BIOS ownership (`USBLEGSUP`), resets, and enumerates root-hub ports
    /// on a PCI `0C:03:30` xHCI controller.
    pub fn init_from_pci(dev: &PciDevice, hhdm_offset: u64) -> Option<Self> {
        if dev.class_code != PCI_CLASS_SERIAL_BUS
            || dev.subclass != PCI_SUBCLASS_USB
            || dev.prog_if != PCI_PROGIF_XHCI
        {
            return None;
        }

        dev.enable_bus_mastering();
        let bar0 = dev.bar_address(0)?;
        if bar0.kind != PciBarKind::Memory || bar0.address == 0 {
            return None;
        }

        let mmio_phys = bar0.address;
        let mmio_virt = hhdm_offset.wrapping_add(mmio_phys);

        let cap_word = unsafe { io::mmio_read_u32(mmio_virt) };
        let cap_length = (cap_word & 0xFF) as u8;
        let hci_version = ((cap_word >> 16) & 0xFFFF) as u16;
        if cap_length < 0x20 || cap_word == 0xFFFF_FFFF {
            return None;
        }

        let hcsparams1 = unsafe { io::mmio_read_u32(mmio_virt + 0x04) };
        let hccparams1 = unsafe { io::mmio_read_u32(mmio_virt + 0x10) };
        let dboff = unsafe { io::mmio_read_u32(mmio_virt + 0x14) } & !0x03;
        let rtsoff = unsafe { io::mmio_read_u32(mmio_virt + 0x18) } & !0x1F;

        let max_slots = (hcsparams1 & 0xFF) as u8;
        let max_intrs = ((hcsparams1 >> 8) & 0x07FF) as u16;
        let max_ports = ((hcsparams1 >> 24) & 0xFF) as u8;
        let xecp_offset = ((hccparams1 >> 16) & 0xFFFF) * 4;

        let mut ctrl = Self {
            bus: dev.bus,
            device: dev.device,
            function: dev.function,
            vendor_id: dev.vendor_id,
            device_id: dev.device_id,
            mmio_phys,
            mmio_virt,
            cap_length,
            hci_version,
            max_slots,
            max_intrs,
            max_ports,
            xecp_offset,
            dboff,
            rtsoff,
            bios_handoff_ok: false,
            reset_ok: false,
            ports: Vec::new(),
        };

        ctrl.bios_handoff_ok = ctrl.perform_bios_handoff();
        ctrl.reset_ok = ctrl.halt_and_reset();
        ctrl.refresh_ports();
        Some(ctrl)
    }

    #[inline]
    const fn op_base(&self) -> u64 {
        self.mmio_virt.wrapping_add(self.cap_length as u64)
    }

    /// Performs xHCI BIOS-to-OS handoff via the `USBLEGSUP` extended capability (Cap ID `0x01`).
    fn perform_bios_handoff(&self) -> bool {
        if self.xecp_offset == 0 {
            return true;
        }
        let mut offset = self.xecp_offset as u64;
        for _ in 0..64 {
            let cap_addr = self.mmio_virt.wrapping_add(offset);
            let leg_sup = unsafe { io::mmio_read_u32(cap_addr) };
            if leg_sup == 0 || leg_sup == 0xFFFF_FFFF {
                break;
            }
            let cap_id = (leg_sup & 0xFF) as u8;
            let next_dwords = ((leg_sup >> 8) & 0xFF) as u64;

            if cap_id == 0x01 {
                // Bit 16: HC BIOS Owned Semaphore; Bit 24: HC OS Owned Semaphore.
                if (leg_sup & (1 << 16)) != 0 {
                    unsafe {
                        io::mmio_write_u32(cap_addr, leg_sup | (1 << 24));
                    }
                    let mut released = false;
                    for _ in 0..200_000 {
                        let cur = unsafe { io::mmio_read_u32(cap_addr) };
                        if (cur & (1 << 16)) == 0 {
                            released = true;
                            break;
                        }
                        io::cpu_pause();
                    }
                    // Disable legacy BIOS SMIs (bits 0..15 = 0) and clear RW1C status flags (bits 29..31 = 1).
                    let ctl_sts = unsafe { io::mmio_read_u32(cap_addr + 4) };
                    let cleaned = (ctl_sts & 0x000E_0000) | 0xE000_0000;
                    unsafe {
                        io::mmio_write_u32(cap_addr + 4, cleaned);
                    }
                    return released;
                }
                return true;
            }

            if next_dwords == 0 {
                break;
            }
            offset = offset.wrapping_add(next_dwords * 4);
        }
        true
    }

    /// Halts the xHCI controller (`USBCMD.RS = 0`) and executes a Host Controller Reset (`HCRST`).
    fn halt_and_reset(&self) -> bool {
        let usbcmd = self.op_base();
        let usbsts = self.op_base() + 0x04;

        // Wait for Controller Not Ready (CNR, bit 11) to clear before issuing commands.
        for _ in 0..200_000 {
            if (unsafe { io::mmio_read_u32(usbsts) } & (1 << 11)) == 0 {
                break;
            }
            io::cpu_pause();
        }

        // Clear Run/Stop (bit 0) and wait for HCHalted (bit 0).
        let cmd = unsafe { io::mmio_read_u32(usbcmd) };
        unsafe { io::mmio_write_u32(usbcmd, cmd & !1) };
        for _ in 0..200_000 {
            if (unsafe { io::mmio_read_u32(usbsts) } & 1) != 0 {
                break;
            }
            io::cpu_pause();
        }

        // Issue Host Controller Reset (HCRST, bit 1).
        let cmd2 = unsafe { io::mmio_read_u32(usbcmd) };
        unsafe { io::mmio_write_u32(usbcmd, cmd2 | (1 << 1)) };
        for _ in 0..300_000 {
            let c = unsafe { io::mmio_read_u32(usbcmd) };
            let s = unsafe { io::mmio_read_u32(usbsts) };
            if (c & (1 << 1)) == 0 && (s & (1 << 11)) == 0 {
                return true;
            }
            io::cpu_pause();
        }
        false
    }

    /// Reads all root-hub `PORTSC` registers (`op_base + 0x400 + i * 0x10`) and updates `self.ports`.
    pub fn refresh_ports(&mut self) {
        self.ports.clear();
        let count = self.max_ports.min(64);
        let port_base = self.op_base().wrapping_add(0x400);
        for i in 0..count {
            let portsc = unsafe { io::mmio_read_u32(port_base + (i as u64) * 0x10) };
            self.ports.push(parse_xhci_portsc(i + 1, portsc));
        }
    }
}

/// Native EHCI (USB 2.0, PCI `0C:03:20`) Host Controller state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EhciController {
    pub bus: u8,
    pub device: u8,
    pub function: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub mmio_phys: u64,
    pub mmio_virt: u64,
    pub cap_length: u8,
    pub hci_version: u16,
    pub num_ports: u8,
    pub eecp_offset: u8,
    pub bios_handoff_ok: bool,
    pub reset_ok: bool,
    pub ports: Vec<UsbPortStatus>,
}

impl EhciController {
    /// Detects, claims BIOS ownership (`USBLEGSUP` via PCI EECP), resets, routes ports,
    /// and enumerates root-hub ports on a PCI `0C:03:20` EHCI controller.
    pub fn init_from_pci(dev: &PciDevice, hhdm_offset: u64) -> Option<Self> {
        if dev.class_code != PCI_CLASS_SERIAL_BUS
            || dev.subclass != PCI_SUBCLASS_USB
            || dev.prog_if != PCI_PROGIF_EHCI
        {
            return None;
        }

        dev.enable_bus_mastering();
        let bar0 = dev.bar_address(0)?;
        if bar0.kind != PciBarKind::Memory || bar0.address == 0 {
            return None;
        }

        let mmio_phys = bar0.address;
        let mmio_virt = hhdm_offset.wrapping_add(mmio_phys);

        let cap_word = unsafe { io::mmio_read_u32(mmio_virt) };
        let cap_length = (cap_word & 0xFF) as u8;
        let hci_version = ((cap_word >> 16) & 0xFFFF) as u16;
        if cap_length < 0x10 || cap_word == 0xFFFF_FFFF {
            return None;
        }

        let hcsparams = unsafe { io::mmio_read_u32(mmio_virt + 0x04) };
        let hccparams = unsafe { io::mmio_read_u32(mmio_virt + 0x08) };
        let num_ports = (hcsparams & 0x0F) as u8;
        let eecp_offset = ((hccparams >> 8) & 0xFF) as u8;

        let mut ctrl = Self {
            bus: dev.bus,
            device: dev.device,
            function: dev.function,
            vendor_id: dev.vendor_id,
            device_id: dev.device_id,
            mmio_phys,
            mmio_virt,
            cap_length,
            hci_version,
            num_ports,
            eecp_offset,
            bios_handoff_ok: false,
            reset_ok: false,
            ports: Vec::new(),
        };

        ctrl.bios_handoff_ok = ctrl.perform_bios_handoff(dev);
        ctrl.reset_ok = ctrl.halt_and_reset();
        ctrl.refresh_ports();
        Some(ctrl)
    }

    #[inline]
    const fn op_base(&self) -> u64 {
        self.mmio_virt.wrapping_add(self.cap_length as u64)
    }

    /// Performs EHCI BIOS-to-OS handoff via PCI Config Space `EECP` -> `USBLEGSUP` (Cap ID `0x01`).
    fn perform_bios_handoff(&self, dev: &PciDevice) -> bool {
        let mut eecp = self.eecp_offset;
        for _ in 0..16 {
            if eecp < 0x40 {
                break;
            }
            let leg_sup = dev.read_u32(eecp as u16);
            if leg_sup == 0 || leg_sup == 0xFFFF_FFFF {
                break;
            }
            let cap_id = (leg_sup & 0xFF) as u8;
            let next_eecp = ((leg_sup >> 8) & 0xFF) as u8;

            if cap_id == 0x01 {
                if (leg_sup & (1 << 16)) != 0 {
                    dev.write_u32(eecp as u16, leg_sup | (1 << 24));
                    let mut released = false;
                    for _ in 0..200_000 {
                        if (dev.read_u32(eecp as u16) & (1 << 16)) == 0 {
                            released = true;
                            break;
                        }
                        io::cpu_pause();
                    }
                    // Clear legacy SMI enables in USBLEGCTLSTS (eecp + 4).
                    dev.write_u32((eecp as u16) + 4, 0);
                    return released;
                }
                return true;
            }

            if next_eecp == 0 || next_eecp == eecp {
                break;
            }
            eecp = next_eecp;
        }
        true
    }

    /// Halts the EHCI controller, issues `HCRESET`, and sets `CONFIGFLAG = 1`.
    fn halt_and_reset(&self) -> bool {
        let usbcmd = self.op_base();
        let usbsts = self.op_base() + 0x04;
        let configflag = self.op_base() + 0x40;

        // Clear Run/Stop (bit 0) and wait for HCHalted (bit 12).
        let cmd = unsafe { io::mmio_read_u32(usbcmd) };
        unsafe { io::mmio_write_u32(usbcmd, cmd & !1) };
        for _ in 0..200_000 {
            if (unsafe { io::mmio_read_u32(usbsts) } & (1 << 12)) != 0 {
                break;
            }
            io::cpu_pause();
        }

        // Issue Host Controller Reset (bit 1).
        let cmd2 = unsafe { io::mmio_read_u32(usbcmd) };
        unsafe { io::mmio_write_u32(usbcmd, cmd2 | (1 << 1)) };
        let mut reset_done = false;
        for _ in 0..300_000 {
            if (unsafe { io::mmio_read_u32(usbcmd) } & (1 << 1)) == 0 {
                reset_done = true;
                break;
            }
            io::cpu_pause();
        }

        // Route all root ports to EHCI.
        unsafe { io::mmio_write_u32(configflag, 1) };
        reset_done
    }

    /// Reads all EHCI root-hub `PORTSC` registers (`op_base + 0x44 + i * 4`).
    pub fn refresh_ports(&mut self) {
        self.ports.clear();
        let count = self.num_ports.min(15);
        let port_base = self.op_base().wrapping_add(0x44);
        for i in 0..count {
            let portsc = unsafe { io::mmio_read_u32(port_base + (i as u64) * 4) };
            self.ports.push(parse_ehci_portsc(i + 1, portsc));
        }
    }
}

// ============================================================================
// USB HID Boot-Protocol Keyboard & Mouse Decoders
// ============================================================================

/// USB HID Boot-Protocol Keyboard modifier bitfield (report byte 0).
pub const HID_MOD_LEFT_CTRL: u8 = 1 << 0;
pub const HID_MOD_LEFT_SHIFT: u8 = 1 << 1;
pub const HID_MOD_LEFT_ALT: u8 = 1 << 2;
pub const HID_MOD_LEFT_GUI: u8 = 1 << 3;
pub const HID_MOD_RIGHT_CTRL: u8 = 1 << 4;
pub const HID_MOD_RIGHT_SHIFT: u8 = 1 << 5;
pub const HID_MOD_RIGHT_ALT: u8 = 1 << 6;
pub const HID_MOD_RIGHT_GUI: u8 = 1 << 7;

/// Maps a USB HID Usage Page `0x07` (Keyboard/Keypad) Usage ID to [`KeyCode`].
pub const fn hid_usage_to_keycode(usage: u8) -> KeyCode {
    match usage {
        0x04 => KeyCode::A,
        0x05 => KeyCode::B,
        0x06 => KeyCode::C,
        0x07 => KeyCode::D,
        0x08 => KeyCode::E,
        0x09 => KeyCode::F,
        0x0A => KeyCode::G,
        0x0B => KeyCode::H,
        0x0C => KeyCode::I,
        0x0D => KeyCode::J,
        0x0E => KeyCode::K,
        0x0F => KeyCode::L,
        0x10 => KeyCode::M,
        0x11 => KeyCode::N,
        0x12 => KeyCode::O,
        0x13 => KeyCode::P,
        0x14 => KeyCode::Q,
        0x15 => KeyCode::R,
        0x16 => KeyCode::S,
        0x17 => KeyCode::T,
        0x18 => KeyCode::U,
        0x19 => KeyCode::V,
        0x1A => KeyCode::W,
        0x1B => KeyCode::X,
        0x1C => KeyCode::Y,
        0x1D => KeyCode::Z,
        0x1E => KeyCode::Digit1,
        0x1F => KeyCode::Digit2,
        0x20 => KeyCode::Digit3,
        0x21 => KeyCode::Digit4,
        0x22 => KeyCode::Digit5,
        0x23 => KeyCode::Digit6,
        0x24 => KeyCode::Digit7,
        0x25 => KeyCode::Digit8,
        0x26 => KeyCode::Digit9,
        0x27 => KeyCode::Digit0,
        0x28 => KeyCode::Enter,
        0x29 => KeyCode::Escape,
        0x2A => KeyCode::Backspace,
        0x2B => KeyCode::Tab,
        0x2C => KeyCode::Space,
        0x2D => KeyCode::Minus,
        0x2E => KeyCode::Equal,
        0x2F => KeyCode::LeftBracket,
        0x30 => KeyCode::RightBracket,
        0x31 | 0x32 => KeyCode::Backslash,
        0x33 => KeyCode::Semicolon,
        0x34 => KeyCode::Quote,
        0x35 => KeyCode::Grave,
        0x36 => KeyCode::Comma,
        0x37 => KeyCode::Period,
        0x38 => KeyCode::Slash,
        0x39 => KeyCode::CapsLock,
        0x3A => KeyCode::F1,
        0x3B => KeyCode::F2,
        0x3C => KeyCode::F3,
        0x3D => KeyCode::F4,
        0x3E => KeyCode::F5,
        0x3F => KeyCode::F6,
        0x40 => KeyCode::F7,
        0x41 => KeyCode::F8,
        0x42 => KeyCode::F9,
        0x43 => KeyCode::F10,
        0x44 => KeyCode::F11,
        0x45 => KeyCode::F12,
        0x46 => KeyCode::PrintScreen,
        0x47 => KeyCode::ScrollLock,
        0x48 => KeyCode::Pause,
        0x49 => KeyCode::Insert,
        0x4A => KeyCode::Home,
        0x4B => KeyCode::PageUp,
        0x4C => KeyCode::Delete,
        0x4D => KeyCode::End,
        0x4E => KeyCode::PageDown,
        0x4F => KeyCode::ArrowRight,
        0x50 => KeyCode::ArrowLeft,
        0x51 => KeyCode::ArrowDown,
        0x52 => KeyCode::ArrowUp,
        0x58 => KeyCode::Enter,
        // USB HID Korean LANG1 (Hangul/English toggle) and LANG2 (Hanja)
        0x90 => KeyCode::HangulToggle,
        0x91 => KeyCode::Hanja,
        other => KeyCode::Unknown(other as u16),
    }
}

/// Stateful USB HID Boot-Protocol 8-byte keyboard report decoder.
#[derive(Debug, Clone)]
pub struct UsbHidKeyboardDecoder {
    prev_report: [u8; 8],
    caps_lock: bool,
    num_lock: bool,
    right_alt_as_hangul: bool,
}

impl Default for UsbHidKeyboardDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl UsbHidKeyboardDecoder {
    pub const fn new() -> Self {
        Self {
            prev_report: [0; 8],
            caps_lock: false,
            num_lock: false,
            right_alt_as_hangul: true,
        }
    }

    pub fn set_right_alt_as_hangul(&mut self, enabled: bool) {
        self.right_alt_as_hangul = enabled;
    }

    /// Computes active [`Modifiers`] from a HID modifier bitmask + lock states.
    pub const fn modifiers_from_byte(&self, mod_byte: u8) -> Modifiers {
        let alt_mask = if self.right_alt_as_hangul {
            HID_MOD_LEFT_ALT
        } else {
            HID_MOD_LEFT_ALT | HID_MOD_RIGHT_ALT
        };
        Modifiers {
            shift: (mod_byte & (HID_MOD_LEFT_SHIFT | HID_MOD_RIGHT_SHIFT)) != 0,
            ctrl: (mod_byte & (HID_MOD_LEFT_CTRL | HID_MOD_RIGHT_CTRL)) != 0,
            alt: (mod_byte & alt_mask) != 0,
            super_key: (mod_byte & (HID_MOD_LEFT_GUI | HID_MOD_RIGHT_GUI)) != 0,
            caps_lock: self.caps_lock,
            num_lock: self.num_lock,
        }
    }

    /// Decodes a standard 8-byte USB HID Boot Keyboard report and pushes key transitions into `out`.
    pub fn decode_report(&mut self, report: &[u8; 8], out: &mut Vec<InputEvent>) {
        // Ignore Phantom / ErrorRollOver state (0x01 in key slots) to preserve key tracking.
        if report[2..8].contains(&0x01) {
            return;
        }

        let prev_mods = self.prev_report[0];
        let curr_mods = report[0];
        let active_mods = self.modifiers_from_byte(curr_mods);

        // 1. Emit modifier key transitions (bits 0..7).
        let mod_keys = [
            (HID_MOD_LEFT_CTRL, KeyCode::LeftCtrl),
            (HID_MOD_LEFT_SHIFT, KeyCode::LeftShift),
            (HID_MOD_LEFT_ALT, KeyCode::LeftAlt),
            (HID_MOD_LEFT_GUI, KeyCode::LeftSuper),
            (HID_MOD_RIGHT_CTRL, KeyCode::RightCtrl),
            (HID_MOD_RIGHT_SHIFT, KeyCode::RightShift),
            (
                HID_MOD_RIGHT_ALT,
                if self.right_alt_as_hangul {
                    KeyCode::HangulToggle
                } else {
                    KeyCode::RightAlt
                },
            ),
            (HID_MOD_RIGHT_GUI, KeyCode::RightSuper),
        ];

        for &(mask, code) in &mod_keys {
            let was = (prev_mods & mask) != 0;
            let now = (curr_mods & mask) != 0;
            if now && !was {
                out.push(InputEvent::KeyDown {
                    code,
                    ch: None,
                    modifiers: active_mods,
                });
            } else if !now && was {
                out.push(InputEvent::KeyUp {
                    code,
                    modifiers: active_mods,
                });
            }
        }

        // 2. Emit KeyUp for keys present in previous report but absent in current report.
        for &prev_usage in &self.prev_report[2..8] {
            if prev_usage >= 0x04 && !report[2..8].contains(&prev_usage) {
                let code = hid_usage_to_keycode(prev_usage);
                out.push(InputEvent::KeyUp {
                    code,
                    modifiers: active_mods,
                });
            }
        }

        // 3. Emit KeyDown for newly pressed keys in current report.
        for &curr_usage in &report[2..8] {
            if curr_usage >= 0x04 && !self.prev_report[2..8].contains(&curr_usage) {
                let code = hid_usage_to_keycode(curr_usage);
                if code == KeyCode::CapsLock {
                    self.caps_lock = !self.caps_lock;
                } else if curr_usage == 0x53 {
                    self.num_lock = !self.num_lock;
                }
                let mods_now = self.modifiers_from_byte(curr_mods);
                let ch = keycode_to_char(code, mods_now);
                out.push(InputEvent::KeyDown {
                    code,
                    ch,
                    modifiers: mods_now,
                });
            }
        }

        self.prev_report = *report;
    }
}

/// Stateful USB HID Boot-Protocol 3-byte / 4-byte mouse report decoder.
#[derive(Debug, Clone)]
pub struct UsbHidMouseDecoder {
    screen_width: i32,
    screen_height: i32,
    cursor_x: i32,
    cursor_y: i32,
    last_buttons: MouseButtons,
}

impl UsbHidMouseDecoder {
    pub fn new(screen_width: u32, screen_height: u32) -> Self {
        let w = (screen_width as i32).max(1);
        let h = (screen_height as i32).max(1);
        Self {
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

    pub const fn cursor_position(&self) -> (i32, i32) {
        (self.cursor_x, self.cursor_y)
    }

    /// Decodes a 3-byte or 4-byte USB HID Boot Mouse report (`[buttons, dx, dy, (wheel)]`).
    pub fn decode_report(&mut self, report: &[u8], out: &mut Vec<InputEvent>) {
        if report.len() < 3 {
            return;
        }

        let b0 = report[0];
        let dx = (report[1] as i8) as i32;
        let dy = (report[2] as i8) as i32;
        let wheel = if report.len() >= 4 {
            (report[3] as i8) as i32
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
    }
}

/// Queued raw USB HID report awaiting processing by [`UsbSubsystem::poll_events`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PendingHidReport {
    Keyboard([u8; 8]),
    Mouse { data: [u8; 4], len: u8 },
}

/// High-level USB platform host manager combining xHCI/EHCI discovery and HID polling.
pub struct UsbSubsystem {
    pub xhci: Vec<XhciController>,
    pub ehci: Vec<EhciController>,
    pub keyboard: UsbHidKeyboardDecoder,
    pub mouse: UsbHidMouseDecoder,
    pending_reports: VecDeque<PendingHidReport>,
    poll_hook: Option<fn(&mut UsbSubsystem)>,
}

impl UsbSubsystem {
    pub fn new(screen_width: u32, screen_height: u32) -> Self {
        Self {
            xhci: Vec::new(),
            ehci: Vec::new(),
            keyboard: UsbHidKeyboardDecoder::new(),
            mouse: UsbHidMouseDecoder::new(screen_width, screen_height),
            pending_reports: VecDeque::new(),
            poll_hook: None,
        }
    }

    /// Discovers and initializes all PCI xHCI (`0C:03:30`) and EHCI (`0C:03:20`) controllers.
    pub fn discover_from_pci(
        devices: &[PciDevice],
        hhdm_offset: u64,
        screen_width: u32,
        screen_height: u32,
    ) -> Self {
        let mut sub = Self::new(screen_width, screen_height);
        for dev in devices {
            if dev.class_code == PCI_CLASS_SERIAL_BUS && dev.subclass == PCI_SUBCLASS_USB {
                match dev.prog_if {
                    PCI_PROGIF_XHCI => {
                        if let Some(ctrl) = XhciController::init_from_pci(dev, hhdm_offset) {
                            sub.xhci.push(ctrl);
                        }
                    }
                    PCI_PROGIF_EHCI => {
                        if let Some(ctrl) = EhciController::init_from_pci(dev, hhdm_offset) {
                            sub.ehci.push(ctrl);
                        }
                    }
                    _ => {}
                }
            }
        }
        sub
    }

    /// Installs an optional hardware polling hook invoked safely during [`Self::poll_events`].
    pub fn set_poll_hook(&mut self, hook: Option<fn(&mut UsbSubsystem)>) {
        self.poll_hook = hook;
    }

    /// Re-reads live root-hub port status registers across all discovered xHCI and EHCI controllers.
    pub fn refresh_all_ports(&mut self) {
        for c in &mut self.xhci {
            c.refresh_ports();
        }
        for c in &mut self.ehci {
            c.refresh_ports();
        }
    }

    /// Returns total connected root-hub ports across all discovered xHCI and EHCI controllers.
    pub fn connected_port_count(&self) -> usize {
        let xhci_cnt = self
            .xhci
            .iter()
            .flat_map(|c| c.ports.iter())
            .filter(|p| p.connected)
            .count();
        let ehci_cnt = self
            .ehci
            .iter()
            .flat_map(|c| c.ports.iter())
            .filter(|p| p.connected)
            .count();
        xhci_cnt + ehci_cnt
    }

    /// Enqueues a raw 8-byte USB HID Boot Keyboard report for decoding.
    pub fn submit_keyboard_report(&mut self, report: [u8; 8]) {
        if self.pending_reports.len() < 128 {
            self.pending_reports
                .push_back(PendingHidReport::Keyboard(report));
        }
    }

    /// Enqueues a raw 3- or 4-byte USB HID Boot Mouse report for decoding.
    pub fn submit_mouse_report(&mut self, report: &[u8]) {
        if report.len() >= 3 && self.pending_reports.len() < 128 {
            let len = report.len().min(4);
            let mut data = [0u8; 4];
            data[..len].copy_from_slice(&report[..len]);
            self.pending_reports.push_back(PendingHidReport::Mouse {
                data,
                len: len as u8,
            });
        }
    }

    /// Safe polling entry point: invokes any registered USB poll hook and decodes all pending
    /// HID keyboard/mouse reports into [`InputEvent`]s. Never faults even when no USB host is present.
    pub fn poll_events(&mut self, out: &mut Vec<InputEvent>) -> usize {
        if let Some(hook) = self.poll_hook {
            hook(self);
        }

        let before = out.len();
        while let Some(item) = self.pending_reports.pop_front() {
            match item {
                PendingHidReport::Keyboard(rep) => self.keyboard.decode_report(&rep, out),
                PendingHidReport::Mouse { data, len } => {
                    self.mouse.decode_report(&data[..len as usize], out)
                }
            }
        }
        out.len() - before
    }
}
