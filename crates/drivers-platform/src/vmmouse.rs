//! Native VMware Backdoor (`0x5658` / magic `0x564D5868`) detection and `vmmouse`
//! absolute pointer driver for 1:1 cursor tracking without mouse-grab drift.
//!
//! Hardware detection is strictly guarded by CPUID hypervisor presence checks so
//! bare-metal Intel/AMD machines never execute port `0x5658`.

use alloc::vec::Vec;
use astralis_abi::{InputEvent, MouseButtons};

use crate::io;

/// VMware Backdoor magic (`"VMXh"`).
pub const VMWARE_MAGIC: u32 = 0x564D_5868;
/// VMware Backdoor I/O port (`"VX"`).
pub const VMWARE_BACKDOOR_PORT: u16 = 0x5658;
/// Expected `vmmouse` version identifier (`"JUB4"` in little-endian).
pub const VMMOUSE_VERSION_ID: u32 = 0x3442_554A;

/// VMware Backdoor commands.
pub const VMMOUSE_CMD_GETVERSION: u32 = 10;
pub const VMMOUSE_CMD_ABSPOINTER_DATA: u32 = 39;
pub const VMMOUSE_CMD_ABSPOINTER_STATUS: u32 = 40;
pub const VMMOUSE_CMD_ABSPOINTER_COMMAND: u32 = 41;

/// Subcommands passed in `EBX` to `VMMOUSE_CMD_ABSPOINTER_COMMAND`.
pub const VMMOUSE_SUBCMD_ENABLE: u32 = 0x4541_4552; // "REAE"
pub const VMMOUSE_CMD_READ_ID: u32 = VMMOUSE_SUBCMD_ENABLE;
pub const VMMOUSE_SUBCMD_DISABLE: u32 = 0x0000_00F5;
pub const VMMOUSE_SUBCMD_REQUEST_RELATIVE: u32 = 0x4C45_5252; // "RREL"
pub const VMMOUSE_SUBCMD_REQUEST_ABSOLUTE: u32 = 0x5342_4152; // "RABS"
pub const VMMOUSE_CMD_REQUEST_ABSOLUTE: u32 = VMMOUSE_SUBCMD_REQUEST_ABSOLUTE;

/// Status/button masks returned by `VMMOUSE_CMD_ABSPOINTER_STATUS` / `DATA`.
pub const VMMOUSE_STATUS_ERROR: u32 = 0xFFFF_0000;
pub const VMMOUSE_FLAG_RELATIVE: u32 = 0x0001_0000;
pub const VMMOUSE_LEFT_BUTTON: u32 = 0x20;
pub const VMMOUSE_RIGHT_BUTTON: u32 = 0x10;
pub const VMMOUSE_MIDDLE_BUTTON: u32 = 0x08;

/// Registers exchanged across a VMware Backdoor hypercall (`in eax, dx`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BackdoorRegs {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
    pub esi: u32,
    pub edi: u32,
}

/// Decoded hypervisor identity from CPUID leaf `0x4000_0000`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HypervisorVendor {
    None,
    VMware,
    QemuTcg,
    Kvm,
    Other([u8; 12]),
}

impl HypervisorVendor {
    /// Returns `true` if probing VMware Backdoor port `0x5658` is safe on this hypervisor.
    ///
    /// Both VMware Workstation/ESXi and QEMU/KVM (`vmport=on`, `-device vmmouse`) safely
    /// emulate port `0x5658` without faulting; bare-metal CPUs (`None`) are never probed.
    pub const fn may_probe_vmware_backdoor(self) -> bool {
        matches!(self, Self::VMware | Self::QemuTcg | Self::Kvm)
    }

    pub const fn as_str(self) -> Option<&'static str> {
        match self {
            Self::None => None,
            Self::VMware => Some("VMware"),
            Self::QemuTcg => Some("QEMU TCG"),
            Self::Kvm => Some("KVM/QEMU"),
            Self::Other(_) => Some("Hypervisor"),
        }
    }
}

/// Detects the active hypervisor via CPUID leaves `1` and `0x4000_0000`.
pub fn detect_hypervisor() -> HypervisorVendor {
    let leaf1 = io::cpuid(1, 0);
    // CPUID.1:ECX[31] is guaranteed 0 on real bare-metal CPUs and 1 under hypervisors.
    if (leaf1.ecx & (1 << 31)) == 0 {
        return HypervisorVendor::None;
    }

    let hv = io::cpuid(0x4000_0000, 0);
    let mut sig = [0u8; 12];
    sig[0..4].copy_from_slice(&hv.ebx.to_le_bytes());
    sig[4..8].copy_from_slice(&hv.ecx.to_le_bytes());
    sig[8..12].copy_from_slice(&hv.edx.to_le_bytes());

    classify_hypervisor_signature(&sig)
}

/// Classifies a 12-byte CPUID `0x4000_0000` hypervisor signature.
pub const fn classify_hypervisor_signature(sig: &[u8; 12]) -> HypervisorVendor {
    match sig {
        b"VMwareVMware" => HypervisorVendor::VMware,
        b"TCGTCGTCGTCG" => HypervisorVendor::QemuTcg,
        b"KVMKVMKVM\0\0\0" => HypervisorVendor::Kvm,
        other => HypervisorVendor::Other(*other),
    }
}

/// Abstraction over the VMware Backdoor transport (real port `0x5658` on bare-metal, mockable in tests).
pub trait VmwareBackdoorTransport {
    fn is_hypervisor_compatible(&self) -> bool;
    fn call(&self, command: u32, param: u32) -> BackdoorRegs;
}

/// Real hardware VMware Backdoor transport using `in eax, dx` on port `0x5658`.
#[derive(Debug, Clone, Copy, Default)]
pub struct HardwareVmwareBackdoor;

impl VmwareBackdoorTransport for HardwareVmwareBackdoor {
    fn is_hypervisor_compatible(&self) -> bool {
        detect_hypervisor().may_probe_vmware_backdoor()
    }

    fn call(&self, command: u32, param: u32) -> BackdoorRegs {
        vmware_backdoor_call(command, param)
    }
}

/// Executes a low-level VMware Backdoor RPC on port `0x5658` with magic `0x564D5868`.
///
/// Only executes the `in eax, dx` instruction on `x86_64-unknown-none` targets; returns
/// zeroes on host builds so Ring 3 tests never fault.
pub fn vmware_backdoor_call(command: u32, param: u32) -> BackdoorRegs {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        let mut eax: u32 = VMWARE_MAGIC;
        let mut ebx: u64 = param as u64;
        let mut ecx: u32 = command;
        let mut edx: u32 = VMWARE_BACKDOOR_PORT as u32;
        let mut esi: u32 = 0;
        let mut edi: u32 = 0;

        // Safety: Caller verified hypervisor presence via CPUID before calling backdoor.
        // `xchg rbx, {b}` safely preserves LLVM's reserved `rbx` register without touching stack.
        unsafe {
            core::arch::asm!(
                "xchg rbx, {b}",
                "in eax, dx",
                "xchg rbx, {b}",
                inout("eax") eax,
                b = inout(reg) ebx,
                inout("ecx") ecx,
                inout("edx") edx,
                inout("esi") esi,
                inout("edi") edi,
                options(nomem, nostack, preserves_flags),
            );
        }

        BackdoorRegs {
            eax,
            ebx: ebx as u32,
            ecx,
            edx,
            esi,
            edi,
        }
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (command, param);
        BackdoorRegs::default()
    }
}

/// Decoded single sample from the VMware `vmmouse` pointer queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct VmmouseSample {
    /// Raw absolute X coordinate in `0..=65535` (or signed delta when `is_relative`).
    pub raw_x: u32,
    /// Raw absolute Y coordinate in `0..=65535` (or signed delta when `is_relative`).
    pub raw_y: u32,
    /// Scaled screen X coordinate in `0..screen_width`.
    pub screen_x: i32,
    /// Scaled screen Y coordinate in `0..screen_height`.
    pub screen_y: i32,
    /// Scroll wheel delta (positive = up, negative = down).
    pub wheel: i32,
    pub buttons: MouseButtons,
    pub is_relative: bool,
}

/// Native VMware `vmmouse` absolute pointer driver.
#[derive(Debug, Clone)]
pub struct VmmouseDriver {
    active: bool,
    screen_width: u32,
    screen_height: u32,
    cursor_x: i32,
    cursor_y: i32,
    last_buttons: MouseButtons,
    vmware_version: u32,
    vmware_product_type: u32,
}

impl VmmouseDriver {
    pub const fn new(screen_width: u32, screen_height: u32) -> Self {
        let w = if screen_width == 0 { 1 } else { screen_width };
        let h = if screen_height == 0 { 1 } else { screen_height };
        Self {
            active: false,
            screen_width: w,
            screen_height: h,
            cursor_x: (w / 2) as i32,
            cursor_y: (h / 2) as i32,
            last_buttons: MouseButtons {
                left: false,
                right: false,
                middle: false,
            },
            vmware_version: 0,
            vmware_product_type: 0,
        }
    }

    pub const fn is_active(&self) -> bool {
        self.active
    }

    pub const fn vmware_version(&self) -> u32 {
        self.vmware_version
    }

    pub const fn vmware_product_type(&self) -> u32 {
        self.vmware_product_type
    }

    pub const fn cursor_position(&self) -> (i32, i32) {
        (self.cursor_x, self.cursor_y)
    }

    pub fn set_screen_size(&mut self, width: u32, height: u32) {
        self.screen_width = width.max(1);
        self.screen_height = height.max(1);
        self.cursor_x = self.cursor_x.clamp(0, (self.screen_width - 1) as i32);
        self.cursor_y = self.cursor_y.clamp(0, (self.screen_height - 1) as i32);
    }

    /// Detects VMware Backdoor and enables `vmmouse` absolute pointer mode on real hardware.
    ///
    /// Returns `true` if `vmmouse` is enabled and active, or `false` cleanly on non-VMware machines.
    pub fn detect_and_enable(&mut self) -> bool {
        self.detect_and_enable_with(&HardwareVmwareBackdoor)
    }

    /// Detects and enables `vmmouse` absolute mode using a pluggable backdoor transport.
    pub fn detect_and_enable_with<T: VmwareBackdoorTransport>(&mut self, transport: &T) -> bool {
        self.active = false;
        if !transport.is_hypervisor_compatible() {
            return false;
        }

        // 1. Verify VMware Backdoor presence via CMD_GETVERSION (EBX must return VMWARE_MAGIC).
        let ver = transport.call(VMMOUSE_CMD_GETVERSION, 0);
        if ver.ebx != VMWARE_MAGIC {
            return false;
        }
        self.vmware_version = ver.eax;
        self.vmware_product_type = ver.ecx;

        // 2. Enable vmmouse absolute pointer protocol and read its version ID ("JUB4").
        let _ = transport.call(VMMOUSE_CMD_ABSPOINTER_COMMAND, VMMOUSE_SUBCMD_ENABLE);
        let st = transport.call(VMMOUSE_CMD_ABSPOINTER_STATUS, 0);
        if (st.eax & 0xFFFF) == 0 || (st.eax & VMMOUSE_STATUS_ERROR) == VMMOUSE_STATUS_ERROR {
            return false;
        }

        let id = transport.call(VMMOUSE_CMD_ABSPOINTER_DATA, 1);
        if id.eax != VMMOUSE_VERSION_ID {
            let _ = transport.call(VMMOUSE_CMD_ABSPOINTER_COMMAND, VMMOUSE_SUBCMD_DISABLE);
            return false;
        }

        // 3. Request absolute (0..=65535, 0..=65535) pointer coordinates.
        let _ = transport.call(
            VMMOUSE_CMD_ABSPOINTER_COMMAND,
            VMMOUSE_SUBCMD_REQUEST_ABSOLUTE,
        );
        self.active = true;
        true
    }

    /// Disables `vmmouse` and returns control to standard PS/2 relative packets.
    pub fn disable(&mut self) {
        self.disable_with(&HardwareVmwareBackdoor);
    }

    /// Disables `vmmouse` via a pluggable backdoor transport.
    pub fn disable_with<T: VmwareBackdoorTransport>(&mut self, transport: &T) {
        if self.active {
            let _ = transport.call(VMMOUSE_CMD_ABSPOINTER_COMMAND, VMMOUSE_SUBCMD_DISABLE);
            self.active = false;
        }
    }

    /// Polls all queued `vmmouse` packets from the live hardware backdoor into `out`.
    pub fn poll_events(&mut self, out: &mut Vec<InputEvent>) -> usize {
        self.poll_events_with(&HardwareVmwareBackdoor, out)
    }

    /// Polls all queued `vmmouse` packets via a pluggable backdoor transport into `out`.
    pub fn poll_events_with<T: VmwareBackdoorTransport>(
        &mut self,
        transport: &T,
        out: &mut Vec<InputEvent>,
    ) -> usize {
        if !self.active {
            return 0;
        }

        let mut packets_processed = 0usize;
        // Bounded drain to prevent livelock under high pointer update rates.
        for _ in 0..32 {
            let status = transport.call(VMMOUSE_CMD_ABSPOINTER_STATUS, 0).eax;
            if (status & VMMOUSE_STATUS_ERROR) == VMMOUSE_STATUS_ERROR {
                // Re-synchronize absolute mode on host reset/resize error.
                let _ = transport.call(
                    VMMOUSE_CMD_ABSPOINTER_COMMAND,
                    VMMOUSE_SUBCMD_REQUEST_ABSOLUTE,
                );
                break;
            }
            let queued_words = status & 0xFFFF;
            if queued_words < 4 {
                break;
            }

            let data = transport.call(VMMOUSE_CMD_ABSPOINTER_DATA, 4);
            let _ = self.decode_packet(data.eax, data.ebx, data.ecx, data.edx, out);
            packets_processed += 1;
        }

        packets_processed
    }

    /// Converts a raw 4-dword `vmmouse` packet `(status_buttons, x, y, z)` into screen coordinates
    /// and emits [`InputEvent::MouseMove`] (`absolute: true` when absolute), [`InputEvent::MouseButton`],
    /// and [`InputEvent::MouseScroll`] into `out`.
    pub fn decode_packet(
        &mut self,
        status_buttons: u32,
        raw_x: u32,
        raw_y: u32,
        raw_z: u32,
        out: &mut Vec<InputEvent>,
    ) -> VmmouseSample {
        let is_relative = (status_buttons & VMMOUSE_FLAG_RELATIVE) != 0;
        let buttons = MouseButtons {
            left: (status_buttons & VMMOUSE_LEFT_BUTTON) != 0,
            right: (status_buttons & VMMOUSE_RIGHT_BUTTON) != 0,
            middle: (status_buttons & VMMOUSE_MIDDLE_BUTTON) != 0,
        };

        let prev_x = self.cursor_x;
        let prev_y = self.cursor_y;

        if is_relative {
            let dx = raw_x as i32;
            let dy = raw_y as i32;
            self.cursor_x = (self.cursor_x + dx).clamp(0, (self.screen_width - 1) as i32);
            self.cursor_y = (self.cursor_y + dy).clamp(0, (self.screen_height - 1) as i32);
            if dx != 0 || dy != 0 {
                out.push(InputEvent::MouseMove {
                    x: self.cursor_x,
                    y: self.cursor_y,
                    dx,
                    dy,
                    absolute: false,
                });
            }
        } else {
            let sx = scale_vmmouse_coord(raw_x, self.screen_width);
            let sy = scale_vmmouse_coord(raw_y, self.screen_height);
            let dx = sx - prev_x;
            let dy = sy - prev_y;
            self.cursor_x = sx;
            self.cursor_y = sy;
            out.push(InputEvent::MouseMove {
                x: sx,
                y: sy,
                dx,
                dy,
                absolute: true,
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

        // VMware wheel Z is a signed 8-bit delta (+1 = down, -1 = up -> negate for UI delta_y).
        let wheel_raw = (raw_z & 0xFF) as i8;
        let wheel = -(wheel_raw as i32);
        if wheel != 0 {
            out.push(InputEvent::MouseScroll {
                delta_y: wheel,
                x: self.cursor_x,
                y: self.cursor_y,
            });
        }

        VmmouseSample {
            raw_x,
            raw_y,
            screen_x: self.cursor_x,
            screen_y: self.cursor_y,
            wheel,
            buttons,
            is_relative,
        }
    }
}

/// Scales a raw VMware `vmmouse` absolute coordinate (`0..=65535`) linearly into `0..dimension`.
#[inline]
pub const fn scale_vmmouse_coord(raw: u32, dimension: u32) -> i32 {
    if dimension <= 1 {
        return 0;
    }
    let clamped = if raw > 65535 { 65535 } else { raw } as u64;
    let max_coord = (dimension - 1) as u64;
    // Rounded scaling so 0 -> 0 and 65535 -> dimension - 1 with zero drift.
    ((clamped * max_coord + 32767) / 65535) as i32
}
