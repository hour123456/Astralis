//! Native **Bochs / QEMU BGA (`0x1234:0x1111`)** modesetting display driver implementing
//! [`astralis_abi::DisplayAdapter`].
//!
//! Uses the VBE DISPI I/O register interface (`0x01CE` index / `0x01CF` data) and PCI BAR0
//! linear framebuffer (mapped PAT Write-Combining via `kernel_mm`) to support live resolution
//! switching (`800x600`, `1024x768`, `1280x720`, `1280x800`, `1440x900`, `1920x1080` @ 32bpp)
//! on QEMU `-vga std` and VirtualBox BGA adapters.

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
// PCI & VBE DISPI Hardware Constants
// ============================================================================

/// QEMU / Bochs PCI Vendor ID.
pub const BOCHS_VENDOR_ID: u16 = 0x1234;
/// QEMU / Bochs BGA PCI Device ID.
pub const BOCHS_BGA_DEVICE_ID: u16 = 0x1111;

/// Oracle VirtualBox PCI Vendor ID (BGA-compatible graphics adapter).
pub const VBOX_VENDOR_ID: u16 = 0x80EE;
/// Oracle VirtualBox BGA PCI Device ID.
pub const VBOX_BGA_DEVICE_ID: u16 = 0xBEEF;

/// VBE DISPI Index I/O port (`outw`).
pub const VBE_DISPI_IOPORT_INDEX: u16 = 0x01CE;
/// VBE DISPI Data I/O port (`inw` / `outw`).
pub const VBE_DISPI_IOPORT_DATA: u16 = 0x01CF;

/// VBE DISPI register indices.
pub const VBE_DISPI_INDEX_ID: u16 = 0x0;
pub const VBE_DISPI_INDEX_XRES: u16 = 0x1;
pub const VBE_DISPI_INDEX_YRES: u16 = 0x2;
pub const VBE_DISPI_INDEX_BPP: u16 = 0x3;
pub const VBE_DISPI_INDEX_ENABLE: u16 = 0x4;
pub const VBE_DISPI_INDEX_BANK: u16 = 0x5;
pub const VBE_DISPI_INDEX_VIRT_WIDTH: u16 = 0x6;
pub const VBE_DISPI_INDEX_VIRT_HEIGHT: u16 = 0x7;
pub const VBE_DISPI_INDEX_X_OFFSET: u16 = 0x8;
pub const VBE_DISPI_INDEX_Y_OFFSET: u16 = 0x9;
pub const VBE_DISPI_INDEX_VIDEO_MEMORY_64K: u16 = 0xA;

/// VBE DISPI version IDs (`0xB0C0..=0xB0C5`).
pub const VBE_DISPI_ID0: u16 = 0xB0C0;
pub const VBE_DISPI_ID1: u16 = 0xB0C1;
pub const VBE_DISPI_ID2: u16 = 0xB0C2;
pub const VBE_DISPI_ID3: u16 = 0xB0C3;
pub const VBE_DISPI_ID4: u16 = 0xB0C4;
pub const VBE_DISPI_ID5: u16 = 0xB0C5;

/// VBE DISPI Enable register flags.
pub const VBE_DISPI_DISABLED: u16 = 0x00;
pub const VBE_DISPI_ENABLED: u16 = 0x01;
pub const VBE_DISPI_GETCAPS: u16 = 0x02;
pub const VBE_DISPI_8BIT_DAC: u16 = 0x20;
pub const VBE_DISPI_LFB_ENABLED: u16 = 0x40;
pub const VBE_DISPI_NOCLEARMEM: u16 = 0x80;

/// Default maximum resolution if `GETCAPS` is unavailable (BGA ID0/ID1).
pub const BGA_DEFAULT_MAX_XRES: u32 = 2560;
pub const BGA_DEFAULT_MAX_YRES: u32 = 1600;

/// Default fallback VRAM size (16 MiB) matching QEMU `-vga std`.
const BGA_DEFAULT_VRAM_BYTES: usize = 16 * 1024 * 1024;
/// Maximum BAR0 framebuffer mapping cap (64 MiB).
const BGA_MAX_FB_MAP_BYTES: usize = 64 * 1024 * 1024;

/// Standard 32bpp live-switchable resolutions for Bochs/QEMU BGA.
pub const BGA_STANDARD_MODES: &[(u32, u32)] = &[
    (800, 600),
    (1024, 768),
    (1280, 720),
    (1280, 800),
    (1440, 900),
    (1920, 1080),
];

// ============================================================================
// Mode Validation & Calculation
// ============================================================================

/// Validated BGA video mode register parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BgaModeParams {
    pub width: u16,
    pub height: u16,
    pub bpp: u16,
    pub virt_width: u16,
    pub virt_height: u16,
    pub pitch_bytes: usize,
    pub frame_bytes: usize,
}

/// Validates and computes Bochs BGA mode register values for `(width, height, bpp)` against
/// hardware VRAM size and maximum resolution caps.
///
/// Bochs BGA requires `width` to be a multiple of 8 pixels (`width % 8 == 0`), at least
/// `320x200`, within `(max_xres, max_yres)`, and fitting within `vram_bytes`.
pub fn calculate_bga_mode(
    width: u32,
    height: u32,
    bpp: u32,
    vram_bytes: u64,
    max_xres: u32,
    max_yres: u32,
) -> Result<BgaModeParams, HalError> {
    if bpp != 32 && bpp != 24 {
        return Err(HalError::NotSupported);
    }
    if width < 320 || height < 200 || (width & 7) != 0 {
        return Err(HalError::InvalidParam);
    }
    if width > max_xres || height > max_yres || width > u16::MAX as u32 || height > u16::MAX as u32
    {
        return Err(HalError::NotSupported);
    }
    let bytes_per_pixel = (bpp / 8) as usize;
    let pitch_bytes = (width as usize)
        .checked_mul(bytes_per_pixel)
        .ok_or(HalError::OutOfBounds)?;
    let frame_bytes = pitch_bytes
        .checked_mul(height as usize)
        .ok_or(HalError::OutOfBounds)?;
    if (frame_bytes as u64) > vram_bytes {
        return Err(HalError::BufferTooSmall);
    }

    Ok(BgaModeParams {
        width: width as u16,
        height: height as u16,
        bpp: bpp as u16,
        virt_width: width as u16,
        virt_height: height as u16,
        pitch_bytes,
        frame_bytes,
    })
}

/// Returns `true` if `id` is a valid Bochs/QEMU BGA DISPI version (`0xB0C0..=0xB0C5`).
#[inline]
pub const fn is_valid_bga_id(id: u16) -> bool {
    id >= VBE_DISPI_ID0 && id <= VBE_DISPI_ID5
}

/// Returns `true` if the PCI device is a Bochs/QEMU (`1234:1111`) or VirtualBox (`80EE:BEEF`) BGA adapter.
#[inline]
pub const fn is_bochs_bga_pci(vendor_id: u16, device_id: u16) -> bool {
    (vendor_id == BOCHS_VENDOR_ID && device_id == BOCHS_BGA_DEVICE_ID)
        || (vendor_id == VBOX_VENDOR_ID && device_id == VBOX_BGA_DEVICE_ID)
}

// ============================================================================
// Hardware / Mock Backend Trait
// ============================================================================

/// Low-level VBE DISPI register & linear framebuffer abstraction for Bochs/QEMU BGA.
pub trait BgaIoBackend: Send {
    fn read_reg(&mut self, index: u16) -> u16;
    fn write_reg(&mut self, index: u16, value: u16);
    fn fb_virt_addr(&self) -> u64;
    fn fb_byte_len(&self) -> usize;
}

/// Bare-metal x86-64 hardware backend talking to `0x01CE`/`0x01CF` and PCI BAR0 LFB.
pub struct HardwareBgaBackend {
    fb_virt: u64,
    fb_len: usize,
}

// Safety: HardwareBgaBackend owns exclusive access to the BGA DISPI ports and LFB.
unsafe impl Send for HardwareBgaBackend {}

impl HardwareBgaBackend {
    /// Constructs a bare-metal BGA backend over an already-mapped BAR0 framebuffer.
    ///
    /// # Safety
    /// `fb_virt` must point to a valid writable framebuffer mapping of at least `fb_len` bytes.
    pub const unsafe fn new(fb_virt: u64, fb_len: usize) -> Self {
        Self { fb_virt, fb_len }
    }
}

impl BgaIoBackend for HardwareBgaBackend {
    #[inline]
    fn read_reg(&mut self, index: u16) -> u16 {
        unsafe {
            io::outw(VBE_DISPI_IOPORT_INDEX, index);
            io::inw(VBE_DISPI_IOPORT_DATA)
        }
    }

    #[inline]
    fn write_reg(&mut self, index: u16, value: u16) {
        unsafe {
            io::outw(VBE_DISPI_IOPORT_INDEX, index);
            io::outw(VBE_DISPI_IOPORT_DATA, value);
        }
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

/// Deterministic in-memory mock Bochs/QEMU BGA adapter for host unit tests.
pub struct MockBgaBackend {
    pub regs: [u16; 16],
    pub max_xres: u16,
    pub max_yres: u16,
    pub max_bpp: u16,
    pub fb: Vec<u32>,
    pub mode_switches: u32,
}

impl MockBgaBackend {
    /// Creates a mock BGA adapter (default `ID5 = 0xB0C5`, 16 MiB VRAM, `2560x1600` caps).
    pub fn new(vram_bytes: usize, max_xres: u16, max_yres: u16) -> Self {
        let mut regs = [0u16; 16];
        regs[VBE_DISPI_INDEX_ID as usize] = VBE_DISPI_ID5;
        regs[VBE_DISPI_INDEX_VIDEO_MEMORY_64K as usize] = (vram_bytes / 65536) as u16;
        Self {
            regs,
            max_xres,
            max_yres,
            max_bpp: 32,
            fb: vec![0u32; (vram_bytes / 4).max(1)],
            mode_switches: 0,
        }
    }
}

impl BgaIoBackend for MockBgaBackend {
    fn read_reg(&mut self, index: u16) -> u16 {
        let getcaps = (self.regs[VBE_DISPI_INDEX_ENABLE as usize] & VBE_DISPI_GETCAPS) != 0;
        if getcaps {
            match index {
                VBE_DISPI_INDEX_XRES => return self.max_xres,
                VBE_DISPI_INDEX_YRES => return self.max_yres,
                VBE_DISPI_INDEX_BPP => return self.max_bpp,
                _ => {}
            }
        }
        self.regs.get(index as usize).copied().unwrap_or(0)
    }

    fn write_reg(&mut self, index: u16, value: u16) {
        if let Some(slot) = self.regs.get_mut(index as usize) {
            if index == VBE_DISPI_INDEX_ENABLE
                && (value & (VBE_DISPI_ENABLED | VBE_DISPI_LFB_ENABLED))
                    == (VBE_DISPI_ENABLED | VBE_DISPI_LFB_ENABLED)
                && (value & VBE_DISPI_GETCAPS) == 0
            {
                self.mode_switches = self.mode_switches.saturating_add(1);
            }
            *slot = value;
        }
    }

    fn fb_virt_addr(&self) -> u64 {
        self.fb.as_ptr() as u64
    }

    fn fb_byte_len(&self) -> usize {
        self.fb.len() * 4
    }
}

// ============================================================================
// Bochs / QEMU BGA DisplayAdapter Implementation
// ============================================================================

/// Native Bochs/QEMU BGA modesetting display adapter (`0x1234:0x1111`).
pub struct BochsBgaDisplay<B: BgaIoBackend = HardwareBgaBackend> {
    backend: B,
    vendor_id: u16,
    device_id: u16,
    bga_id: u16,
    bar0_phys: u64,
    vram_bytes: u64,
    max_xres: u32,
    max_yres: u32,
    pat_wc_enabled: bool,
    fb: FramebufferInfo,
    mode: DisplayMode,
}

impl BochsBgaDisplay<HardwareBgaBackend> {
    /// Probes and initializes a PCI Bochs/QEMU BGA (`1234:1111`) or VirtualBox BGA (`80EE:BEEF`)
    /// display adapter, mapping PCI BAR0 as PAT Write-Combining and enabling live modesetting.
    pub fn probe_pci(
        pci_dev: &PciDevice,
        hhdm_offset: u64,
        preferred_width: u32,
        preferred_height: u32,
    ) -> Result<Self, HalError> {
        if !is_bochs_bga_pci(pci_dev.vendor_id, pci_dev.device_id) {
            return Err(HalError::NoDevice);
        }

        pci_dev.enable_bus_mastering();

        let bar0 = pci_dev
            .bar_address_and_size(0)
            .or_else(|| pci_dev.bar_address(0))
            .ok_or(HalError::NoDevice)?;
        if bar0.kind != PciBarKind::Memory || bar0.address == 0 {
            return Err(HalError::NoDevice);
        }

        // Probe DISPI ID first before mapping VRAM.
        let mut probe_backend = unsafe { HardwareBgaBackend::new(0, 0) };
        let bga_id = probe_backend.read_reg(VBE_DISPI_INDEX_ID);
        if !is_valid_bga_id(bga_id) {
            return Err(HalError::NoDevice);
        }

        let reg_vram_64k = if bga_id >= VBE_DISPI_ID4 {
            probe_backend.read_reg(VBE_DISPI_INDEX_VIDEO_MEMORY_64K) as usize
        } else {
            0
        };
        let reg_vram_bytes = reg_vram_64k.saturating_mul(65536);
        let bar0_bytes = (bar0.size as usize).min(BGA_MAX_FB_MAP_BYTES);

        let fb_map_len = match (bar0_bytes > 0, reg_vram_bytes > 0) {
            (true, true) => bar0_bytes.min(reg_vram_bytes),
            (true, false) => bar0_bytes,
            (false, true) => reg_vram_bytes,
            (false, false) => BGA_DEFAULT_VRAM_BYTES,
        }
        .min(BGA_MAX_FB_MAP_BYTES);

        let (fb_virt, pat_wc_enabled) =
            io::map_framebuffer_wc_or_fallback(bar0.address, fb_map_len, hhdm_offset, 0);
        let backend = unsafe { HardwareBgaBackend::new(fb_virt, fb_map_len) };

        Self::init_with_backend(
            backend,
            pci_dev.vendor_id,
            pci_dev.device_id,
            bar0.address,
            pat_wc_enabled,
            preferred_width,
            preferred_height,
        )
    }
}

impl<B: BgaIoBackend> BochsBgaDisplay<B> {
    /// Initializes a Bochs BGA driver over any [`BgaIoBackend`] (hardware or mock).
    pub fn init_with_backend(
        mut backend: B,
        vendor_id: u16,
        device_id: u16,
        bar0_phys: u64,
        pat_wc_enabled: bool,
        preferred_width: u32,
        preferred_height: u32,
    ) -> Result<Self, HalError> {
        let bga_id = backend.read_reg(VBE_DISPI_INDEX_ID);
        if !is_valid_bga_id(bga_id) {
            return Err(HalError::NoDevice);
        }

        // Query hardware resolution limits via `GETCAPS` when ID >= ID2.
        let (max_xres, max_yres) = if bga_id >= VBE_DISPI_ID2 {
            let prev_enable = backend.read_reg(VBE_DISPI_INDEX_ENABLE);
            backend.write_reg(
                VBE_DISPI_INDEX_ENABLE,
                VBE_DISPI_ENABLED | VBE_DISPI_GETCAPS,
            );
            let cap_x = backend.read_reg(VBE_DISPI_INDEX_XRES) as u32;
            let cap_y = backend.read_reg(VBE_DISPI_INDEX_YRES) as u32;
            backend.write_reg(VBE_DISPI_INDEX_ENABLE, prev_enable);
            (
                if cap_x >= 640 { cap_x } else { BGA_DEFAULT_MAX_XRES },
                if cap_y >= 480 { cap_y } else { BGA_DEFAULT_MAX_YRES },
            )
        } else {
            (BGA_DEFAULT_MAX_XRES, BGA_DEFAULT_MAX_YRES)
        };

        let reg_vram_64k = if bga_id >= VBE_DISPI_ID4 {
            backend.read_reg(VBE_DISPI_INDEX_VIDEO_MEMORY_64K) as u64
        } else {
            0
        };
        let backend_bytes = backend.fb_byte_len() as u64;
        let vram_bytes = if reg_vram_64k > 0 {
            (reg_vram_64k * 65536).min(backend_bytes)
        } else {
            backend_bytes
        };

        if vram_bytes < 640 * 480 * 4 {
            return Err(HalError::BufferTooSmall);
        }

        let mut driver = Self {
            backend,
            vendor_id,
            device_id,
            bga_id,
            bar0_phys,
            vram_bytes,
            max_xres,
            max_yres,
            pat_wc_enabled,
            fb: FramebufferInfo::empty(),
            mode: DisplayMode::default(),
        };

        let (init_w, init_h) = driver.pick_initial_mode(preferred_width, preferred_height)?;
        driver.apply_mode(init_w, init_h)?;

        Ok(driver)
    }

    fn pick_initial_mode(&self, pref_w: u32, pref_h: u32) -> Result<(u32, u32), HalError> {
        if calculate_bga_mode(pref_w, pref_h, 32, self.vram_bytes, self.max_xres, self.max_yres)
            .is_ok()
        {
            return Ok((pref_w, pref_h));
        }
        for &(w, h) in &[(1280, 800), (1024, 768), (800, 600)] {
            if calculate_bga_mode(w, h, 32, self.vram_bytes, self.max_xres, self.max_yres).is_ok() {
                return Ok((w, h));
            }
        }
        Err(HalError::NotSupported)
    }

    fn apply_mode(&mut self, width: u32, height: u32) -> Result<DisplayMode, HalError> {
        let params = calculate_bga_mode(
            width,
            height,
            32,
            self.vram_bytes,
            self.max_xres,
            self.max_yres,
        )?;

        // Canonical Bochs BGA modesetting sequence: disable -> program registers -> enable LFB.
        self.backend
            .write_reg(VBE_DISPI_INDEX_ENABLE, VBE_DISPI_DISABLED);
        self.backend.write_reg(VBE_DISPI_INDEX_XRES, params.width);
        self.backend.write_reg(VBE_DISPI_INDEX_YRES, params.height);
        self.backend.write_reg(VBE_DISPI_INDEX_BPP, params.bpp);
        self.backend
            .write_reg(VBE_DISPI_INDEX_VIRT_WIDTH, params.virt_width);
        self.backend
            .write_reg(VBE_DISPI_INDEX_VIRT_HEIGHT, params.virt_height);
        self.backend.write_reg(VBE_DISPI_INDEX_X_OFFSET, 0);
        self.backend.write_reg(VBE_DISPI_INDEX_Y_OFFSET, 0);
        self.backend.write_reg(
            VBE_DISPI_INDEX_ENABLE,
            VBE_DISPI_ENABLED | VBE_DISPI_LFB_ENABLED,
        );

        let actual_w = self.backend.read_reg(VBE_DISPI_INDEX_XRES) as u32;
        let actual_h = self.backend.read_reg(VBE_DISPI_INDEX_YRES) as u32;
        let actual_bpp = self.backend.read_reg(VBE_DISPI_INDEX_BPP) as u32;
        let actual_virt_w = self.backend.read_reg(VBE_DISPI_INDEX_VIRT_WIDTH) as u32;

        if actual_w == 0 || actual_h == 0 || actual_bpp < 24 {
            return Err(HalError::IoError);
        }
        let stride = actual_virt_w.max(actual_w);
        let frame_bytes = (stride as usize)
            .saturating_mul(actual_h as usize)
            .saturating_mul((actual_bpp / 8) as usize);
        if frame_bytes > self.backend.fb_byte_len() {
            return Err(HalError::BufferTooSmall);
        }

        self.fb = FramebufferInfo {
            phys_addr: self.bar0_phys,
            virt_addr: self.backend.fb_virt_addr(),
            size: self.backend.fb_byte_len(),
            width: actual_w,
            height: actual_h,
            stride,
            bpp: actual_bpp,
            format: PixelFormat::Bgr8888,
        };
        self.mode = DisplayMode::new(actual_w, actual_h, actual_bpp, 60);
        Ok(self.mode)
    }

    /// Returns the detected VBE DISPI version ID (`0xB0C0..=0xB0C5`).
    pub const fn bga_id(&self) -> u16 {
        self.bga_id
    }

    /// Returns the detected maximum supported `(max_xres, max_yres)`.
    pub const fn max_resolution(&self) -> (u32, u32) {
        (self.max_xres, self.max_yres)
    }

    /// Returns a reference to the underlying backend.
    pub fn backend(&self) -> &B {
        &self.backend
    }
}

impl<B: BgaIoBackend> DisplayAdapter for BochsBgaDisplay<B> {
    fn info(&self) -> GpuDeviceInfo {
        let (vendor_name, model_name) = if self.vendor_id == VBOX_VENDOR_ID {
            ("Oracle VirtualBox", "VirtualBox BGA Display Adapter")
        } else {
            ("QEMU / Bochs", "Bochs/QEMU BGA Standard VGA Adapter")
        };

        GpuDeviceInfo {
            vendor_id: self.vendor_id,
            device_id: self.device_id,
            vendor_name: String::from(vendor_name),
            model_name: String::from(model_name),
            architecture: String::from("VBE DISPI BGA"),
            driver_name: String::from("bochs-bga"),
            vram_bytes: self.vram_bytes,
            bar0_phys: self.bar0_phys,
            vram_phys: self.bar0_phys,
            pat_wc_enabled: self.pat_wc_enabled,
            current_mode: self.mode,
            hw_cursor_supported: false,
            dirty_rect_supported: true,
        }
    }

    fn current_mode(&self) -> DisplayMode {
        self.mode
    }

    fn supported_modes(&self) -> Vec<DisplayMode> {
        let mut modes = Vec::new();
        for &(w, h) in BGA_STANDARD_MODES {
            if calculate_bga_mode(w, h, 32, self.vram_bytes, self.max_xres, self.max_yres).is_ok() {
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
        unsafe {
            present_dirty_rect_to_framebuffer(&self.fb, rect, pixels, src_stride)?;
        }
        Ok(())
    }
}
