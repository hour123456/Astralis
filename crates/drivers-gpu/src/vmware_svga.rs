//! Native **VMware SVGA II (`0x15AD:0x0405`)** 2D & FIFO hardware display driver
//! implementing [`astralis_abi::DisplayAdapter`].
//!
//! Hardware architecture:
//! - PCI BAR0: 32-bit I/O ports (`BAR0 + 0` = Index, `BAR0 + 1` = Value).
//! - PCI BAR1: Linear Framebuffer VRAM (mapped PAT Write-Combining via `kernel_mm`).
//! - PCI BAR2: Command FIFO MMIO ring (mapped strongly Uncacheable via `kernel_mm`).
//!
//! Supports `SVGA_ID_2` (`0x9000_0002`) version negotiation, dynamic 32bpp modesetting,
//! FIFO ring initialization with wrap-around submission, dirty-rect `SVGA_CMD_UPDATE`,
//! hardware `SVGA_CMD_RECT_COPY`, alpha cursor definition (`SVGA_CMD_DEFINE_ALPHA_CURSOR`),
//! and hardware cursor position/visibility registers.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use astralis_abi::{
    DirtyRect, DisplayAdapter, DisplayMode, FramebufferInfo, GpuDeviceInfo, HalError, PixelFormat,
};
use drivers_platform::pci::{PciBarKind, PciDevice};

use crate::gop_vbe::present_dirty_rect_to_framebuffer;
use crate::io;

// ============================================================================
// PCI & I/O Port Constants
// ============================================================================

/// VMware Inc. PCI Vendor ID.
pub const VMWARE_VENDOR_ID: u16 = 0x15AD;
/// VMware SVGA II PCI Device ID.
pub const VMWARE_SVGA2_DEVICE_ID: u16 = 0x0405;

/// BAR0 I/O port offset for selecting the active SVGA register index (32-bit `outl`).
pub const SVGA_INDEX_PORT_OFFSET: u16 = 0x00;
/// BAR0 I/O port offset for reading/writing the selected SVGA register value (32-bit `inl`/`outl`).
pub const SVGA_VALUE_PORT_OFFSET: u16 = 0x01;
/// BAR0 I/O port offset for IRQ status.
pub const SVGA_IRQSTATUS_PORT_OFFSET: u16 = 0x08;

// ============================================================================
// SVGA II Register IDs & Version Magic
// ============================================================================

pub const SVGA_MAGIC: u32 = 0x9000_0000;
pub const SVGA_ID_2: u32 = SVGA_MAGIC | 2;
pub const SVGA_ID_1: u32 = SVGA_MAGIC | 1;
pub const SVGA_ID_0: u32 = SVGA_MAGIC;

pub const SVGA_REG_ID: u32 = 0;
pub const SVGA_REG_ENABLE: u32 = 1;
pub const SVGA_REG_WIDTH: u32 = 2;
pub const SVGA_REG_HEIGHT: u32 = 3;
pub const SVGA_REG_MAX_WIDTH: u32 = 4;
pub const SVGA_REG_MAX_HEIGHT: u32 = 5;
pub const SVGA_REG_DEPTH: u32 = 6;
pub const SVGA_REG_BITS_PER_PIXEL: u32 = 7;
pub const SVGA_REG_PSEUDOCOLOR: u32 = 8;
pub const SVGA_REG_RED_MASK: u32 = 9;
pub const SVGA_REG_GREEN_MASK: u32 = 10;
pub const SVGA_REG_BLUE_MASK: u32 = 11;
pub const SVGA_REG_BYTES_PER_LINE: u32 = 12;
pub const SVGA_REG_FB_START: u32 = 13;
pub const SVGA_REG_FB_OFFSET: u32 = 14;
pub const SVGA_REG_VRAM_SIZE: u32 = 15;
pub const SVGA_REG_FB_SIZE: u32 = 16;
pub const SVGA_REG_CAPABILITIES: u32 = 17;
pub const SVGA_REG_MEM_START: u32 = 18;
pub const SVGA_REG_MEM_SIZE: u32 = 19;
pub const SVGA_REG_CONFIG_DONE: u32 = 20;
pub const SVGA_REG_SYNC: u32 = 21;
pub const SVGA_REG_BUSY: u32 = 22;
pub const SVGA_REG_GUEST_ID: u32 = 23;
pub const SVGA_REG_CURSOR_ID: u32 = 24;
pub const SVGA_REG_CURSOR_X: u32 = 25;
pub const SVGA_REG_CURSOR_Y: u32 = 26;
pub const SVGA_REG_CURSOR_ON: u32 = 27;
pub const SVGA_REG_HOST_BITS_PER_PIXEL: u32 = 28;
pub const SVGA_REG_SCRATCH_SIZE: u32 = 29;
pub const SVGA_REG_MEM_REGS: u32 = 30;
pub const SVGA_REG_NUM_DISPLAYS: u32 = 31;
pub const SVGA_REG_PITCHLOCK: u32 = 32;
pub const SVGA_REG_IRQMASK: u32 = 33;

/// Guest OS identifier (`GUEST_OS_OTHER`) reported to VMware SVGA II.
pub const SVGA_GUEST_OS_OTHER: u32 = 0x500A;

// ============================================================================
// SVGA II Capability Bits
// ============================================================================

pub const SVGA_CAP_RECT_COPY: u32 = 0x0000_0002;
pub const SVGA_CAP_CURSOR: u32 = 0x0000_0020;
pub const SVGA_CAP_CURSOR_BYPASS: u32 = 0x0000_0040;
pub const SVGA_CAP_CURSOR_BYPASS_2: u32 = 0x0000_0080;
pub const SVGA_CAP_8BIT_EMULATION: u32 = 0x0000_0100;
pub const SVGA_CAP_ALPHA_CURSOR: u32 = 0x0000_0200;
pub const SVGA_CAP_3D: u32 = 0x0000_4000;
pub const SVGA_CAP_EXTENDED_FIFO: u32 = 0x0000_8000;
pub const SVGA_CAP_MULTIMON: u32 = 0x0001_0000;
pub const SVGA_CAP_PITCHLOCK: u32 = 0x0002_0000;
pub const SVGA_CAP_IRQMASK: u32 = 0x0004_0000;
pub const SVGA_CAP_DISPLAY_TOPOLOGY: u32 = 0x0008_0000;

// ============================================================================
// SVGA II FIFO Register Indices (32-bit Dword Offsets in BAR2) & Commands
// ============================================================================

pub const SVGA_FIFO_MIN: usize = 0;
pub const SVGA_FIFO_MAX: usize = 1;
pub const SVGA_FIFO_NEXT_CMD: usize = 2;
pub const SVGA_FIFO_STOP: usize = 3;
pub const SVGA_FIFO_CAPABILITIES: usize = 4;
pub const SVGA_FIFO_FLAGS: usize = 5;
pub const SVGA_FIFO_FENCE: usize = 6;
pub const SVGA_FIFO_3D_HWVERSION: usize = 7;
pub const SVGA_FIFO_PITCHLOCK: usize = 8;
pub const SVGA_FIFO_CURSOR_ON: usize = 9;
pub const SVGA_FIFO_CURSOR_X: usize = 10;
pub const SVGA_FIFO_CURSOR_Y: usize = 11;
pub const SVGA_FIFO_CURSOR_COUNT: usize = 12;
pub const SVGA_FIFO_CURSOR_LAST_UPDATED: usize = 13;
pub const SVGA_FIFO_RESERVED: usize = 14;
pub const SVGA_FIFO_NUM_REGS: usize = 293;

/// Extended FIFO capability flag for lock-free cursor bypass via FIFO registers.
pub const SVGA_FIFO_CAP_CURSOR_BYPASS_3: u32 = 1 << 4;

/// FIFO command opcode: Update dirty rectangle `(x, y, width, height)`.
pub const SVGA_CMD_UPDATE: u32 = 1;
/// FIFO command opcode: Hardware 2D rectangle copy `(src_x, src_y, dst_x, dst_y, w, h)`.
pub const SVGA_CMD_RECT_COPY: u32 = 3;
/// FIFO command opcode: Define monochrome/color hardware cursor.
pub const SVGA_CMD_DEFINE_CURSOR: u32 = 19;
/// FIFO command opcode: Define 32-bit premultiplied ARGB hardware alpha cursor.
pub const SVGA_CMD_DEFINE_ALPHA_CURSOR: u32 = 22;
/// FIFO command opcode: Verbose dirty rectangle update with reason tag.
pub const SVGA_CMD_UPDATE_VERBOSE: u32 = 25;
/// FIFO command opcode: Front-buffer ROP solid fill.
pub const SVGA_CMD_FRONT_ROP_FILL: u32 = 29;

/// Bounded polling limit when waiting for FIFO space or `SVGA_REG_BUSY`.
const SVGA_SYNC_POLL_LIMIT: usize = 200_000;

/// Maximum framebuffer mapping size (64 MiB) to bound page table usage cleanly.
const MAX_FB_MAP_BYTES: usize = 64 * 1024 * 1024;
/// Maximum FIFO MMIO mapping size (4 MiB).
const MAX_FIFO_MAP_BYTES: usize = 4 * 1024 * 1024;

/// Standard candidate 32bpp display resolutions offered by VMware SVGA II.
pub const SVGA_STANDARD_MODES: &[(u32, u32)] = &[
    (800, 600),
    (1024, 768),
    (1280, 720),
    (1280, 800),
    (1440, 900),
    (1600, 900),
    (1920, 1080),
    (2560, 1440),
];

// ============================================================================
// Pure FIFO Command Encoders
// ============================================================================

/// Encodes an `SVGA_CMD_UPDATE(x, y, width, height)` 5-dword FIFO packet.
#[inline]
pub const fn encode_cmd_update(x: u32, y: u32, width: u32, height: u32) -> [u32; 5] {
    [SVGA_CMD_UPDATE, x, y, width, height]
}

/// Encodes an `SVGA_CMD_RECT_COPY(src_x, src_y, dst_x, dst_y, width, height)` 7-dword FIFO packet.
#[inline]
pub const fn encode_cmd_rect_copy(
    src_x: u32,
    src_y: u32,
    dst_x: u32,
    dst_y: u32,
    width: u32,
    height: u32,
) -> [u32; 7] {
    [SVGA_CMD_RECT_COPY, src_x, src_y, dst_x, dst_y, width, height]
}

/// Encodes an `SVGA_CMD_DEFINE_ALPHA_CURSOR` FIFO packet (`6 + width * height` dwords).
///
/// Validates `width > 0`, `height > 0`, and `pixels_argb.len() == (width * height) as usize`.
pub fn encode_cmd_define_alpha_cursor(
    id: u32,
    hotspot_x: u32,
    hotspot_y: u32,
    width: u32,
    height: u32,
    pixels_argb: &[u32],
) -> Result<Vec<u32>, HalError> {
    if width == 0 || height == 0 {
        return Err(HalError::InvalidParam);
    }
    let expected_pixels = (width as usize)
        .checked_mul(height as usize)
        .ok_or(HalError::OutOfBounds)?;
    if pixels_argb.len() != expected_pixels {
        return Err(HalError::InvalidParam);
    }
    let mut words = Vec::with_capacity(6 + expected_pixels);
    words.push(SVGA_CMD_DEFINE_ALPHA_CURSOR);
    words.push(id);
    words.push(hotspot_x);
    words.push(hotspot_y);
    words.push(width);
    words.push(height);
    words.extend_from_slice(pixels_argb);
    Ok(words)
}

// ============================================================================
// Hardware / Mock Backend Trait
// ============================================================================

/// Low-level register, FIFO MMIO, and framebuffer access abstraction for VMware SVGA II.
///
/// Implemented by [`HardwareSvgaBackend`] for real VMware/QEMU `-vga vmware` execution and
/// [`MockSvgaBackend`] for deterministic host unit testing.
pub trait SvgaIoBackend: Send {
    /// Reads a 32-bit SVGA register (`index` via `BAR0 + 0`, value via `BAR0 + 1`).
    fn read_reg(&mut self, index: u32) -> u32;
    /// Writes a 32-bit SVGA register (`index` via `BAR0 + 0`, value via `BAR0 + 1`).
    fn write_reg(&mut self, index: u32, value: u32);
    /// Reads a 32-bit dword at `dword_index` from the BAR2 FIFO MMIO region.
    fn read_fifo(&self, dword_index: usize) -> u32;
    /// Writes a 32-bit dword at `dword_index` in the BAR2 FIFO MMIO region.
    fn write_fifo(&mut self, dword_index: usize, value: u32);
    /// Total accessible FIFO size in 32-bit dwords.
    fn fifo_dword_capacity(&self) -> usize;
    /// Virtual base address of the BAR1 linear framebuffer.
    fn fb_virt_addr(&self) -> u64;
    /// Accessible byte length of the BAR1 linear framebuffer.
    fn fb_byte_len(&self) -> usize;
}

/// Bare-metal x86-64 hardware backend for VMware SVGA II (`0x15AD:0x0405`).
pub struct HardwareSvgaBackend {
    io_base: u16,
    fb_virt: u64,
    fb_len: usize,
    fifo_virt: u64,
    fifo_dwords: usize,
}

// Safety: HardwareSvgaBackend owns exclusive access to the SVGA II PCI device BARs.
unsafe impl Send for HardwareSvgaBackend {}

impl HardwareSvgaBackend {
    /// Constructs a bare-metal backend from already-mapped BAR0/BAR1/BAR2 addresses.
    ///
    /// # Safety
    /// - `io_base` must be the valid PCI BAR0 I/O port base of a VMware SVGA II device.
    /// - `fb_virt` must map `fb_len` bytes of BAR1 framebuffer memory.
    /// - `fifo_virt` must map `fifo_bytes` bytes of BAR2 uncacheable FIFO MMIO memory.
    pub const unsafe fn new(
        io_base: u16,
        fb_virt: u64,
        fb_len: usize,
        fifo_virt: u64,
        fifo_bytes: usize,
    ) -> Self {
        Self {
            io_base,
            fb_virt,
            fb_len,
            fifo_virt,
            fifo_dwords: fifo_bytes / 4,
        }
    }
}

impl SvgaIoBackend for HardwareSvgaBackend {
    #[inline]
    fn read_reg(&mut self, index: u32) -> u32 {
        unsafe {
            io::outl(self.io_base.wrapping_add(SVGA_INDEX_PORT_OFFSET), index);
            io::inl(self.io_base.wrapping_add(SVGA_VALUE_PORT_OFFSET))
        }
    }

    #[inline]
    fn write_reg(&mut self, index: u32, value: u32) {
        unsafe {
            io::outl(self.io_base.wrapping_add(SVGA_INDEX_PORT_OFFSET), index);
            io::outl(self.io_base.wrapping_add(SVGA_VALUE_PORT_OFFSET), value);
        }
    }

    #[inline]
    fn read_fifo(&self, dword_index: usize) -> u32 {
        debug_assert!(dword_index < self.fifo_dwords);
        let addr = self.fifo_virt.wrapping_add((dword_index as u64) * 4);
        unsafe { io::mmio_read_u32(addr) }
    }

    #[inline]
    fn write_fifo(&mut self, dword_index: usize, value: u32) {
        debug_assert!(dword_index < self.fifo_dwords);
        let addr = self.fifo_virt.wrapping_add((dword_index as u64) * 4);
        unsafe { io::mmio_write_u32(addr, value) }
    }

    #[inline]
    fn fifo_dword_capacity(&self) -> usize {
        self.fifo_dwords
    }

    #[inline]
    fn fb_virt_addr(&self) -> u64 {
        self.fb_virt
    }

    #[inline]
    fn fb_byte_len(&self) -> usize {
        self.fb_len
    }
}

/// Deterministic in-memory mock VMware SVGA II device for host unit tests.
pub struct MockSvgaBackend {
    pub regs: [u32; 64],
    pub fifo: Vec<u32>,
    pub fb: Vec<u32>,
    pub sync_count: u32,
    pub auto_drain_on_sync: bool,
    pub drained_commands: Vec<u32>,
}

impl MockSvgaBackend {
    /// Creates a mock VMware SVGA II device with `max_width x max_height`, `fb_bytes` VRAM,
    /// and `fifo_bytes` FIFO MMIO ring.
    pub fn new(max_width: u32, max_height: u32, fb_bytes: usize, fifo_bytes: usize) -> Self {
        let mut regs = [0u32; 64];
        regs[SVGA_REG_ID as usize] = SVGA_ID_2;
        regs[SVGA_REG_MAX_WIDTH as usize] = max_width;
        regs[SVGA_REG_MAX_HEIGHT as usize] = max_height;
        regs[SVGA_REG_WIDTH as usize] = 800;
        regs[SVGA_REG_HEIGHT as usize] = 600;
        regs[SVGA_REG_DEPTH as usize] = 24;
        regs[SVGA_REG_BITS_PER_PIXEL as usize] = 32;
        regs[SVGA_REG_RED_MASK as usize] = 0x00FF_0000;
        regs[SVGA_REG_GREEN_MASK as usize] = 0x0000_FF00;
        regs[SVGA_REG_BLUE_MASK as usize] = 0x0000_00FF;
        regs[SVGA_REG_BYTES_PER_LINE as usize] = 800 * 4;
        regs[SVGA_REG_FB_OFFSET as usize] = 0;
        regs[SVGA_REG_VRAM_SIZE as usize] = fb_bytes as u32;
        regs[SVGA_REG_FB_SIZE as usize] = fb_bytes as u32;
        regs[SVGA_REG_MEM_SIZE as usize] = fifo_bytes as u32;
        regs[SVGA_REG_CAPABILITIES as usize] = SVGA_CAP_RECT_COPY
            | SVGA_CAP_CURSOR
            | SVGA_CAP_CURSOR_BYPASS
            | SVGA_CAP_ALPHA_CURSOR
            | SVGA_CAP_EXTENDED_FIFO;
        regs[SVGA_REG_MEM_REGS as usize] = SVGA_FIFO_NUM_REGS as u32;

        let fifo_dwords = (fifo_bytes / 4).max(64);
        let fb_pixels = (fb_bytes / 4).max(1);
        Self {
            regs,
            fifo: vec![0u32; fifo_dwords],
            fb: vec![0u32; fb_pixels],
            sync_count: 0,
            auto_drain_on_sync: false,
            drained_commands: Vec::new(),
        }
    }

    /// Consumes all currently queued dwords between `SVGA_FIFO_STOP` and `SVGA_FIFO_NEXT_CMD`,
    /// advancing `SVGA_FIFO_STOP` to `SVGA_FIFO_NEXT_CMD` just like a real VMware host.
    pub fn drain_fifo(&mut self) -> Vec<u32> {
        let min = self.fifo[SVGA_FIFO_MIN];
        let max = self.fifo[SVGA_FIFO_MAX];
        let next = self.fifo[SVGA_FIFO_NEXT_CMD];
        let mut stop = self.fifo[SVGA_FIFO_STOP];
        let mut out = Vec::new();
        if max <= min || (min & 3) != 0 || (max & 3) != 0 {
            return out;
        }
        while stop != next {
            out.push(self.fifo[(stop / 4) as usize]);
            stop += 4;
            if stop >= max {
                stop = min;
            }
        }
        self.fifo[SVGA_FIFO_STOP] = stop;
        self.drained_commands.extend_from_slice(&out);
        out
    }
}

impl SvgaIoBackend for MockSvgaBackend {
    fn read_reg(&mut self, index: u32) -> u32 {
        self.regs.get(index as usize).copied().unwrap_or(0)
    }

    fn write_reg(&mut self, index: u32, value: u32) {
        if let Some(slot) = self.regs.get_mut(index as usize) {
            match index {
                SVGA_REG_ID => {
                    if matches!(value, SVGA_ID_2 | SVGA_ID_1 | SVGA_ID_0) {
                        *slot = value;
                    }
                }
                SVGA_REG_SYNC => {
                    *slot = value;
                    self.sync_count = self.sync_count.saturating_add(1);
                    self.regs[SVGA_REG_BUSY as usize] = 0;
                    if self.auto_drain_on_sync {
                        let _ = self.drain_fifo();
                    }
                }
                _ => {
                    *slot = value;
                }
            }
        }
        if index == SVGA_REG_ENABLE {
            if value == 0 {
                self.regs[SVGA_REG_CONFIG_DONE as usize] = 0;
            } else {
                let w = self.regs[SVGA_REG_WIDTH as usize];
                let bpp = self.regs[SVGA_REG_BITS_PER_PIXEL as usize].max(32);
                self.regs[SVGA_REG_BYTES_PER_LINE as usize] = w.saturating_mul(bpp / 8);
            }
        }
    }

    fn read_fifo(&self, dword_index: usize) -> u32 {
        self.fifo.get(dword_index).copied().unwrap_or(0)
    }

    fn write_fifo(&mut self, dword_index: usize, value: u32) {
        if let Some(slot) = self.fifo.get_mut(dword_index) {
            *slot = value;
        }
    }

    fn fifo_dword_capacity(&self) -> usize {
        self.fifo.len()
    }

    fn fb_virt_addr(&self) -> u64 {
        self.fb.as_ptr() as u64
    }

    fn fb_byte_len(&self) -> usize {
        self.fb.len() * 4
    }
}

// ============================================================================
// VMware SVGA II DisplayAdapter Implementation
// ============================================================================

/// Native VMware SVGA II hardware display driver (`0x15AD:0x0405`).
pub struct VmwareSvgaDisplay<B: SvgaIoBackend = HardwareSvgaBackend> {
    backend: B,
    bar0_io: u16,
    bar1_phys: u64,
    bar2_phys: u64,
    svga_id: u32,
    capabilities: u32,
    max_width: u32,
    max_height: u32,
    vram_size: u64,
    fb_size: u64,
    fifo_min_bytes: u32,
    fifo_max_bytes: u32,
    fifo_ready: bool,
    pat_wc_enabled: bool,
    fb: FramebufferInfo,
    mode: DisplayMode,
    cursor_id: u32,
    cursor_x: i32,
    cursor_y: i32,
    cursor_visible: bool,
}

impl VmwareSvgaDisplay<HardwareSvgaBackend> {
    /// Probes and initializes a real PCI VMware SVGA II device (`0x15AD:0x0405`).
    ///
    /// Decodes PCI BAR0 (I/O ports), BAR1 (VRAM framebuffer, mapped PAT Write-Combining),
    /// and BAR2 (FIFO MMIO, mapped Uncacheable), negotiates `SVGA_ID_2`, initializes the
    /// command FIFO ring, and configures an initial 32bpp display mode.
    pub fn probe_pci(
        pci_dev: &PciDevice,
        hhdm_offset: u64,
        preferred_width: u32,
        preferred_height: u32,
    ) -> Result<Self, HalError> {
        if pci_dev.vendor_id != VMWARE_VENDOR_ID || pci_dev.device_id != VMWARE_SVGA2_DEVICE_ID {
            return Err(HalError::NoDevice);
        }

        pci_dev.enable_bus_mastering();

        let bar0 = pci_dev
            .bar_address_and_size(0)
            .or_else(|| pci_dev.bar_address(0))
            .ok_or(HalError::NoDevice)?;
        if bar0.kind != PciBarKind::Io || bar0.address == 0 || bar0.address > u16::MAX as u64 {
            return Err(HalError::NoDevice);
        }
        let bar0_io = bar0.address as u16;

        let bar1 = pci_dev
            .bar_address_and_size(1)
            .or_else(|| pci_dev.bar_address(1))
            .ok_or(HalError::NoDevice)?;
        if bar1.kind != PciBarKind::Memory || bar1.address == 0 {
            return Err(HalError::NoDevice);
        }

        let fifo_bar_idx = if bar1.is_64bit { 3 } else { 2 };
        let bar2 = pci_dev
            .bar_address_and_size(fifo_bar_idx)
            .or_else(|| pci_dev.bar_address(fifo_bar_idx))
            .ok_or(HalError::NoDevice)?;
        if bar2.kind != PciBarKind::Memory || bar2.address == 0 {
            return Err(HalError::NoDevice);
        }

        // Negotiate SVGA ID early over BAR0 I/O before mapping VRAM/FIFO apertures so we
        // can read exact FB_SIZE and MEM_SIZE registers.
        let mut probe_backend = unsafe { HardwareSvgaBackend::new(bar0_io, 0, 0, 0, 0) };
        let _ = negotiate_svga_id(&mut probe_backend)?;

        let reg_fb_size = probe_backend.read_reg(SVGA_REG_FB_SIZE) as usize;
        let reg_mem_size = probe_backend.read_reg(SVGA_REG_MEM_SIZE) as usize;

        let bar1_size = if bar1.size > 0 {
            (bar1.size as usize).min(MAX_FB_MAP_BYTES)
        } else {
            reg_fb_size.min(MAX_FB_MAP_BYTES)
        };
        let fb_map_len = if reg_fb_size > 0 && bar1_size > 0 {
            reg_fb_size.min(bar1_size)
        } else {
            bar1_size.max(reg_fb_size)
        }
        .min(MAX_FB_MAP_BYTES);

        let bar2_size = if bar2.size > 0 {
            (bar2.size as usize).min(MAX_FIFO_MAP_BYTES)
        } else {
            reg_mem_size.min(MAX_FIFO_MAP_BYTES)
        };
        let fifo_map_len = if reg_mem_size > 0 && bar2_size > 0 {
            reg_mem_size.min(bar2_size)
        } else {
            bar2_size.max(reg_mem_size)
        }
        .min(MAX_FIFO_MAP_BYTES);

        if fb_map_len < 4096 || fifo_map_len < 64 {
            return Err(HalError::NoDevice);
        }

        let (fb_virt, pat_wc_enabled) =
            io::map_framebuffer_wc_or_fallback(bar1.address, fb_map_len, hhdm_offset, 0);
        let fifo_virt = io::map_mmio_uc_or_fallback(bar2.address, fifo_map_len, hhdm_offset);

        let backend = unsafe {
            HardwareSvgaBackend::new(bar0_io, fb_virt, fb_map_len, fifo_virt, fifo_map_len)
        };

        Self::init_with_backend(
            backend,
            bar0_io,
            bar1.address,
            bar2.address,
            pat_wc_enabled,
            preferred_width,
            preferred_height,
        )
    }
}

impl<B: SvgaIoBackend> VmwareSvgaDisplay<B> {
    /// Initializes a VMware SVGA II driver over any [`SvgaIoBackend`] (hardware or mock).
    pub fn init_with_backend(
        mut backend: B,
        bar0_io: u16,
        bar1_phys: u64,
        bar2_phys: u64,
        pat_wc_enabled: bool,
        preferred_width: u32,
        preferred_height: u32,
    ) -> Result<Self, HalError> {
        let svga_id = negotiate_svga_id(&mut backend)?;

        let max_width = backend.read_reg(SVGA_REG_MAX_WIDTH).max(640);
        let max_height = backend.read_reg(SVGA_REG_MAX_HEIGHT).max(480);
        let vram_size = (backend.read_reg(SVGA_REG_VRAM_SIZE) as u64).max(backend.fb_byte_len() as u64);
        let reg_fb_size = backend.read_reg(SVGA_REG_FB_SIZE) as u64;
        let fb_size = if reg_fb_size > 0 {
            reg_fb_size.min(backend.fb_byte_len() as u64)
        } else {
            backend.fb_byte_len() as u64
        };
        let capabilities = backend.read_reg(SVGA_REG_CAPABILITIES);
        let reg_mem_size = backend.read_reg(SVGA_REG_MEM_SIZE) as usize;
        let fifo_avail_bytes = if reg_mem_size > 0 {
            reg_mem_size.min(backend.fifo_dword_capacity() * 4)
        } else {
            backend.fifo_dword_capacity() * 4
        };

        // Report guest OS type if SVGA ID_2.
        if svga_id == SVGA_ID_2 {
            backend.write_reg(SVGA_REG_GUEST_ID, SVGA_GUEST_OS_OTHER);
        }

        let mut driver = Self {
            backend,
            bar0_io,
            bar1_phys,
            bar2_phys,
            svga_id,
            capabilities,
            max_width,
            max_height,
            vram_size,
            fb_size,
            fifo_min_bytes: 0,
            fifo_max_bytes: 0,
            fifo_ready: false,
            pat_wc_enabled,
            fb: FramebufferInfo::empty(),
            mode: DisplayMode::default(),
            cursor_id: 0,
            cursor_x: 0,
            cursor_y: 0,
            cursor_visible: false,
        };

        // Select initial resolution (preferred if supported, else best fallback).
        let (init_w, init_h) = driver.pick_initial_mode(preferred_width, preferred_height)?;
        driver.apply_mode(init_w, init_h)?;

        // Initialize the BAR2 FIFO command ring.
        driver.init_fifo(fifo_avail_bytes)?;

        Ok(driver)
    }

    fn pick_initial_mode(&self, pref_w: u32, pref_h: u32) -> Result<(u32, u32), HalError> {
        if self.mode_fits(pref_w, pref_h) {
            return Ok((pref_w, pref_h));
        }
        for &(w, h) in &[(1280, 800), (1024, 768), (800, 600), (640, 480)] {
            if self.mode_fits(w, h) {
                return Ok((w, h));
            }
        }
        Err(HalError::NotSupported)
    }

    fn mode_fits(&self, width: u32, height: u32) -> bool {
        if width < 320 || height < 200 || width > self.max_width || height > self.max_height {
            return false;
        }
        let needed = (width as u64)
            .saturating_mul(height as u64)
            .saturating_mul(4);
        needed > 0 && needed <= self.fb_size
    }

    fn apply_mode(&mut self, width: u32, height: u32) -> Result<DisplayMode, HalError> {
        if !self.mode_fits(width, height) {
            return Err(HalError::NotSupported);
        }

        if self.fifo_ready {
            let _ = self.sync_fifo();
        }

        self.backend.write_reg(SVGA_REG_ENABLE, 0);
        self.backend.write_reg(SVGA_REG_WIDTH, width);
        self.backend.write_reg(SVGA_REG_HEIGHT, height);
        self.backend.write_reg(SVGA_REG_BITS_PER_PIXEL, 32);
        self.backend.write_reg(SVGA_REG_ENABLE, 1);
        if self.fifo_ready {
            // QEMU `-vga vmware` clears `s->config` when `SVGA_REG_ENABLE` transitions to 0,
            // so re-assert `CONFIG_DONE` after re-enabling to keep FIFO updates active.
            io::memory_barrier();
            self.backend.write_reg(SVGA_REG_CONFIG_DONE, 1);
        }

        let actual_w = self.backend.read_reg(SVGA_REG_WIDTH);
        let actual_h = self.backend.read_reg(SVGA_REG_HEIGHT);
        let actual_bpp = self.backend.read_reg(SVGA_REG_BITS_PER_PIXEL);
        if actual_w == 0 || actual_h == 0 || actual_bpp < 24 {
            return Err(HalError::IoError);
        }

        let bpp_bytes = (actual_bpp / 8).max(4);
        let bytes_per_line = {
            let bpl = self.backend.read_reg(SVGA_REG_BYTES_PER_LINE);
            if bpl >= actual_w.saturating_mul(bpp_bytes) {
                bpl
            } else {
                actual_w.saturating_mul(bpp_bytes)
            }
        };
        let fb_offset = self.backend.read_reg(SVGA_REG_FB_OFFSET) as u64;
        let stride = bytes_per_line / bpp_bytes;

        let red_mask = self.backend.read_reg(SVGA_REG_RED_MASK);
        let blue_mask = self.backend.read_reg(SVGA_REG_BLUE_MASK);
        let format = if red_mask == 0x0000_00FF && blue_mask == 0x00FF_0000 {
            PixelFormat::Rgb8888
        } else {
            PixelFormat::Bgr8888
        };

        let frame_bytes = (bytes_per_line as usize).saturating_mul(actual_h as usize);
        let usable_bytes = self.backend.fb_byte_len().saturating_sub(fb_offset as usize);
        if frame_bytes == 0 || frame_bytes > usable_bytes {
            return Err(HalError::BufferTooSmall);
        }

        self.fb = FramebufferInfo {
            phys_addr: self.bar1_phys.wrapping_add(fb_offset),
            virt_addr: self.backend.fb_virt_addr().wrapping_add(fb_offset),
            size: usable_bytes,
            width: actual_w,
            height: actual_h,
            stride,
            bpp: actual_bpp,
            format,
        };
        self.mode = DisplayMode::new(actual_w, actual_h, actual_bpp, 60);
        Ok(self.mode)
    }

    fn init_fifo(&mut self, fifo_avail_bytes: usize) -> Result<(), HalError> {
        let aligned_max = (fifo_avail_bytes & !3) as u32;
        if aligned_max < 64 {
            return Err(HalError::BufferTooSmall);
        }

        let min_bytes = if (self.capabilities & SVGA_CAP_EXTENDED_FIFO) != 0 {
            let mem_regs = self.backend.read_reg(SVGA_REG_MEM_REGS);
            let desired = if mem_regs >= 4 && (mem_regs as usize) <= SVGA_FIFO_NUM_REGS {
                mem_regs * 4
            } else {
                (SVGA_FIFO_NUM_REGS as u32) * 4
            };
            if (desired as usize) + 64 <= (aligned_max as usize) {
                desired
            } else {
                16
            }
        } else {
            16
        };

        self.backend.write_fifo(SVGA_FIFO_MIN, min_bytes);
        self.backend.write_fifo(SVGA_FIFO_MAX, aligned_max);
        self.backend.write_fifo(SVGA_FIFO_NEXT_CMD, min_bytes);
        self.backend.write_fifo(SVGA_FIFO_STOP, min_bytes);
        io::memory_barrier();

        self.backend.write_reg(SVGA_REG_CONFIG_DONE, 1);

        self.fifo_min_bytes = min_bytes;
        self.fifo_max_bytes = aligned_max;
        self.fifo_ready = true;
        Ok(())
    }

    /// Computes currently free bytes in the FIFO ring buffer.
    pub fn fifo_free_bytes(&self) -> u32 {
        if !self.fifo_ready || self.fifo_max_bytes <= self.fifo_min_bytes {
            return 0;
        }
        let next = self.backend.read_fifo(SVGA_FIFO_NEXT_CMD);
        let stop = self.backend.read_fifo(SVGA_FIFO_STOP);
        if next >= stop {
            (self.fifo_max_bytes - next) + (stop - self.fifo_min_bytes)
        } else {
            stop - next
        }
    }

    /// Enqueues a raw command dword slice into the BAR2 FIFO ring with wrap-around handling.
    pub fn submit_fifo_command(&mut self, words: &[u32]) -> Result<(), HalError> {
        if !self.fifo_ready {
            return Err(HalError::NotInitialized);
        }
        if words.is_empty() {
            return Ok(());
        }
        let bytes_needed = (words.len() as u32)
            .checked_mul(4)
            .ok_or(HalError::OutOfBounds)?;
        let ring_capacity = self.fifo_max_bytes.saturating_sub(self.fifo_min_bytes);
        // Keep at least 1 dword slack so `next_cmd == stop` unambiguously means empty.
        if bytes_needed.saturating_add(4) > ring_capacity {
            return Err(HalError::BufferTooSmall);
        }

        // Wait for sufficient free ring space, nudging host via `SVGA_REG_SYNC` if full.
        let mut waited = 0usize;
        while self.fifo_free_bytes() <= bytes_needed {
            if waited == 0 {
                self.backend.write_reg(SVGA_REG_SYNC, 1);
            }
            waited += 1;
            if waited >= SVGA_SYNC_POLL_LIMIT {
                return Err(HalError::Timeout);
            }
            core::hint::spin_loop();
        }

        let mut pos = self.backend.read_fifo(SVGA_FIFO_NEXT_CMD);
        if pos < self.fifo_min_bytes || pos >= self.fifo_max_bytes || (pos & 3) != 0 {
            pos = self.fifo_min_bytes;
        }

        for &word in words {
            self.backend.write_fifo((pos / 4) as usize, word);
            pos += 4;
            if pos >= self.fifo_max_bytes {
                pos = self.fifo_min_bytes;
            }
        }

        io::memory_barrier();
        self.backend.write_fifo(SVGA_FIFO_NEXT_CMD, pos);
        Ok(())
    }

    /// Triggers a host FIFO drain (`SVGA_REG_SYNC = 1`) and waits until `SVGA_REG_BUSY == 0`.
    pub fn sync_fifo(&mut self) -> Result<(), HalError> {
        self.backend.write_reg(SVGA_REG_SYNC, 1);
        for _ in 0..SVGA_SYNC_POLL_LIMIT {
            if self.backend.read_reg(SVGA_REG_BUSY) == 0 {
                return Ok(());
            }
            core::hint::spin_loop();
        }
        Err(HalError::Timeout)
    }

    /// Emits an `SVGA_CMD_UPDATE(x, y, width, height)` dirty-rect flush into the FIFO.
    pub fn cmd_update(&mut self, rect: DirtyRect) -> Result<(), HalError> {
        if rect.is_empty() {
            return Ok(());
        }
        let pkt = encode_cmd_update(rect.x, rect.y, rect.width, rect.height);
        self.submit_fifo_command(&pkt)?;
        // Prompt QEMU `-vga vmware` / VMware host to drain the FIFO update immediately.
        self.backend.write_reg(SVGA_REG_SYNC, 1);
        Ok(())
    }

    /// Emits an accelerated 2D `SVGA_CMD_RECT_COPY` command if supported by host capabilities.
    pub fn cmd_rect_copy(
        &mut self,
        src_x: u32,
        src_y: u32,
        dst_x: u32,
        dst_y: u32,
        width: u32,
        height: u32,
    ) -> Result<(), HalError> {
        if (self.capabilities & SVGA_CAP_RECT_COPY) == 0 {
            return Err(HalError::NotSupported);
        }
        let pkt = encode_cmd_rect_copy(src_x, src_y, dst_x, dst_y, width, height);
        self.submit_fifo_command(&pkt)
    }

    /// Defines a 32-bit premultiplied ARGB hardware cursor via `SVGA_CMD_DEFINE_ALPHA_CURSOR`.
    pub fn define_alpha_cursor(
        &mut self,
        id: u32,
        hotspot_x: u32,
        hotspot_y: u32,
        width: u32,
        height: u32,
        pixels_argb: &[u32],
    ) -> Result<(), HalError> {
        if (self.capabilities & (SVGA_CAP_ALPHA_CURSOR | SVGA_CAP_CURSOR)) == 0 {
            return Err(HalError::NotSupported);
        }
        let pkt =
            encode_cmd_define_alpha_cursor(id, hotspot_x, hotspot_y, width, height, pixels_argb)?;
        self.submit_fifo_command(&pkt)?;
        self.cursor_id = id;
        Ok(())
    }

    /// Returns the negotiated SVGA ID (`SVGA_ID_2`, `SVGA_ID_1`, or `SVGA_ID_0`).
    pub const fn svga_id(&self) -> u32 {
        self.svga_id
    }

    /// Returns the raw `SVGA_REG_CAPABILITIES` bitmask advertised by the host.
    pub const fn capabilities(&self) -> u32 {
        self.capabilities
    }

    /// Returns `(fifo_min_bytes, fifo_max_bytes)` ring bounds.
    pub const fn fifo_bounds(&self) -> (u32, u32) {
        (self.fifo_min_bytes, self.fifo_max_bytes)
    }

    /// Returns a shared reference to the underlying I/O backend (useful in tests).
    pub fn backend(&self) -> &B {
        &self.backend
    }

    /// Returns a mutable reference to the underlying I/O backend (useful in tests).
    pub fn backend_mut(&mut self) -> &mut B {
        &mut self.backend
    }

    /// Returns `(cursor_x, cursor_y, cursor_visible)`.
    pub const fn cursor_state(&self) -> (i32, i32, bool) {
        (self.cursor_x, self.cursor_y, self.cursor_visible)
    }

    /// Returns PCI BAR0 I/O base, BAR1 VRAM phys, and BAR2 FIFO phys.
    pub const fn bar_addresses(&self) -> (u16, u64, u64) {
        (self.bar0_io, self.bar1_phys, self.bar2_phys)
    }
}

impl<B: SvgaIoBackend> DisplayAdapter for VmwareSvgaDisplay<B> {
    fn info(&self) -> GpuDeviceInfo {
        let hw_cursor = (self.capabilities
            & (SVGA_CAP_CURSOR | SVGA_CAP_CURSOR_BYPASS | SVGA_CAP_ALPHA_CURSOR))
            != 0;
        GpuDeviceInfo {
            vendor_id: VMWARE_VENDOR_ID,
            device_id: VMWARE_SVGA2_DEVICE_ID,
            vendor_name: String::from("VMware Inc."),
            model_name: String::from("VMware SVGA II 2D/FIFO Adapter"),
            architecture: String::from(if (self.capabilities & SVGA_CAP_3D) != 0 {
                "SVGA II (FIFO + 3D)"
            } else {
                "SVGA II (2D FIFO)"
            }),
            driver_name: String::from("vmware-svga2"),
            vram_bytes: self.vram_size,
            bar0_phys: self.bar0_io as u64,
            vram_phys: self.bar1_phys,
            pat_wc_enabled: self.pat_wc_enabled,
            current_mode: self.mode,
            hw_cursor_supported: hw_cursor,
            dirty_rect_supported: true,
        }
    }

    fn current_mode(&self) -> DisplayMode {
        self.mode
    }

    fn supported_modes(&self) -> Vec<DisplayMode> {
        let mut modes = Vec::new();
        for &(w, h) in SVGA_STANDARD_MODES {
            if self.mode_fits(w, h) {
                modes.push(DisplayMode::new(w, h, 32, 60));
            }
        }
        if !modes
            .iter()
            .any(|m| m.width == self.mode.width && m.height == self.mode.height)
            && self.mode.width > 0
            && self.mode.height > 0
        {
            modes.push(self.mode);
        }
        modes
    }

    fn set_mode(&mut self, width: u32, height: u32) -> Result<DisplayMode, HalError> {
        self.apply_mode(width, height)
    }

    fn framebuffer_info(&self) -> FramebufferInfo {
        self.fb
    }

    fn present_rect(
        &mut self,
        rect: DirtyRect,
        pixels: &[u32],
        src_stride: usize,
    ) -> Result<(), HalError> {
        let clipped = unsafe { present_dirty_rect_to_framebuffer(&self.fb, rect, pixels, src_stride)? };
        if let Some(dirty) = clipped {
            self.cmd_update(dirty)?;
        }
        Ok(())
    }

    fn set_cursor_pos(&mut self, x: i32, y: i32, visible: bool) -> Result<(), HalError> {
        let hw_cursor = (self.capabilities
            & (SVGA_CAP_CURSOR | SVGA_CAP_CURSOR_BYPASS | SVGA_CAP_ALPHA_CURSOR))
            != 0;
        if !hw_cursor {
            return Err(HalError::NotSupported);
        }

        let cx = x.max(0) as u32;
        let cy = y.max(0) as u32;
        let on = if visible { 1u32 } else { 0u32 };

        self.backend.write_reg(SVGA_REG_CURSOR_ID, self.cursor_id);
        self.backend.write_reg(SVGA_REG_CURSOR_X, cx);
        self.backend.write_reg(SVGA_REG_CURSOR_Y, cy);
        self.backend.write_reg(SVGA_REG_CURSOR_ON, on);

        // Also mirror into extended FIFO bypass-3 registers when advertised by host.
        if self.fifo_ready && (self.fifo_min_bytes as usize) > SVGA_FIFO_CURSOR_COUNT * 4 {
            let fifo_caps = self.backend.read_fifo(SVGA_FIFO_CAPABILITIES);
            if (fifo_caps & SVGA_FIFO_CAP_CURSOR_BYPASS_3) != 0 {
                self.backend.write_fifo(SVGA_FIFO_CURSOR_ON, on);
                self.backend.write_fifo(SVGA_FIFO_CURSOR_X, cx);
                self.backend.write_fifo(SVGA_FIFO_CURSOR_Y, cy);
                let count = self.backend.read_fifo(SVGA_FIFO_CURSOR_COUNT).wrapping_add(1);
                self.backend.write_fifo(SVGA_FIFO_CURSOR_COUNT, count);
            }
        }

        self.cursor_x = x;
        self.cursor_y = y;
        self.cursor_visible = visible;
        Ok(())
    }
}

/// Negotiates the highest mutually supported SVGA register protocol version (`ID_2 -> ID_1 -> ID_0`).
pub fn negotiate_svga_id<B: SvgaIoBackend>(backend: &mut B) -> Result<u32, HalError> {
    for &candidate in &[SVGA_ID_2, SVGA_ID_1, SVGA_ID_0] {
        backend.write_reg(SVGA_REG_ID, candidate);
        if backend.read_reg(SVGA_REG_ID) == candidate {
            return Ok(candidate);
        }
    }
    Err(HalError::NoDevice)
}
