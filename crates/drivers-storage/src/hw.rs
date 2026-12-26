//! Internal hardware I/O, DMA buffer management, and shared ATA/NVMe identification decoders.
//!
//! Privileged x86 port I/O instructions are compiled only for bare-metal `x86_64-unknown-none`
//! so host `cargo test` runs cleanly in Ring 3 without faulting.

use alloc::string::String;
use core::sync::atomic::{fence, Ordering};

use astralis_abi::HalError;
use kernel_mm::frame::{self, PAGE_SIZE};

/// Standard 512-byte HDD/SSD logical sector size.
pub const SECTOR_SIZE_512: usize = 512;
/// Standard 2048-byte CD/DVD/ISO-9660 optical sector size.
pub const SECTOR_SIZE_2048: usize = 2048;

/// Reads a single byte from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port for reading.
#[inline]
pub unsafe fn inb(port: u16) -> u8 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::inb(port)
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = port;
        0xFF
    }
}

/// Writes a single byte to x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid hardware I/O port for writing.
#[inline]
pub unsafe fn outb(port: u16, value: u8) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::outb(port, value);
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (port, value);
    }
}

/// Reads a 16-bit little-endian word from x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid 16-bit hardware I/O port.
#[inline]
pub unsafe fn inw(port: u16) -> u16 {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::inw(port)
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = port;
        0xFFFF
    }
}

/// Writes a 16-bit little-endian word to x86 I/O port `port`.
///
/// # Safety
/// Caller must ensure `port` is a valid 16-bit hardware I/O port.
#[inline]
pub unsafe fn outw(port: u16, value: u16) {
    #[cfg(all(target_arch = "x86_64", target_os = "none"))]
    {
        kernel_arch::port::outw(port, value);
    }
    #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
    {
        let _ = (port, value);
    }
}

/// Emits a full sequential-consistency hardware memory barrier for DMA descriptor visibility.
#[inline]
pub fn dma_fence() {
    fence(Ordering::SeqCst);
}

/// Volatile 32-bit MMIO read.
///
/// # Safety
/// `virt_addr` must point to a valid, mapped, 4-byte-aligned MMIO register.
#[inline]
pub unsafe fn mmio_read_u32(virt_addr: u64) -> u32 {
    core::ptr::read_volatile(virt_addr as *const u32)
}

/// Volatile 32-bit MMIO write.
///
/// # Safety
/// `virt_addr` must point to a valid, mapped, 4-byte-aligned MMIO register.
#[inline]
pub unsafe fn mmio_write_u32(virt_addr: u64, value: u32) {
    core::ptr::write_volatile(virt_addr as *mut u32, value);
}

/// Volatile 64-bit MMIO read.
///
/// # Safety
/// `virt_addr` must point to a valid, mapped, 8-byte-aligned MMIO register.
#[inline]
pub unsafe fn mmio_read_u64(virt_addr: u64) -> u64 {
    core::ptr::read_volatile(virt_addr as *const u64)
}

/// Volatile 64-bit MMIO write.
///
/// # Safety
/// `virt_addr` must point to a valid, mapped, 8-byte-aligned MMIO register.
#[inline]
pub unsafe fn mmio_write_u64(virt_addr: u64, value: u64) {
    core::ptr::write_volatile(virt_addr as *mut u64, value);
}

/// Maps a physical MMIO BAR region as Strongly Uncacheable (`UC`) via `kernel-mm` when the
/// global kernel page table is active, falling back cleanly to `hhdm_offset + phys`.
pub fn map_mmio_region(phys: u64, len: usize, hhdm_offset: u64) -> u64 {
    let map_len = len.max(PAGE_SIZE);
    kernel_mm::map_mmio(phys, map_len).unwrap_or_else(|_| hhdm_offset.wrapping_add(phys))
}

/// RAII wrapper around physically contiguous, zeroed 4 KiB-aligned DMA memory allocated from
/// `kernel_mm::frame`. Automatically returns its frames on `Drop`.
pub struct DmaBuffer {
    phys: u64,
    virt: u64,
    page_count: usize,
    byte_len: usize,
}

// Safety: `DmaBuffer` uniquely owns its physical DMA frames and exposes mutable access only via `&mut self`.
unsafe impl Send for DmaBuffer {}

impl DmaBuffer {
    /// Allocates `page_count` contiguous zeroed 4 KiB DMA frames aligned to `align_pages` frames.
    ///
    /// When `require_32bit` is `true`, guarantees all physical bytes lie strictly below 4 GiB
    /// (`0x1_0000_0000`) for 32-bit-only HBA DMA engines.
    pub fn alloc(
        page_count: usize,
        align_pages: usize,
        hhdm_offset: u64,
        require_32bit: bool,
    ) -> Result<Self, HalError> {
        if page_count == 0 {
            return Err(HalError::InvalidParam);
        }
        let phys = if require_32bit {
            frame::alloc_contiguous_below(page_count, align_pages, 0x1_0000_0000)
        } else {
            frame::alloc_contiguous(page_count, align_pages)
        }
        .ok_or(HalError::IoError)?;

        let byte_len = page_count
            .checked_mul(PAGE_SIZE)
            .ok_or(HalError::InvalidParam)?;
        let virt = hhdm_offset.wrapping_add(phys);

        // Defensively zero even if allocator ran in a mode without HHDM zeroing.
        unsafe {
            core::ptr::write_bytes(virt as *mut u8, 0, byte_len);
        }

        Ok(Self {
            phys,
            virt,
            page_count,
            byte_len,
        })
    }

    #[inline]
    pub const fn phys(&self) -> u64 {
        self.phys
    }

    #[inline]
    pub const fn virt(&self) -> u64 {
        self.virt
    }

    #[inline]
    pub const fn byte_len(&self) -> usize {
        self.byte_len
    }

    /// Returns a byte slice view into this DMA buffer.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        // Safety: buffer uniquely owns `byte_len` mapped bytes at `self.virt`.
        unsafe { core::slice::from_raw_parts(self.virt as *const u8, self.byte_len) }
    }

    /// Returns a mutable byte slice view into this DMA buffer.
    #[inline]
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // Safety: `&mut self` guarantees exclusive access to `byte_len` bytes at `self.virt`.
        unsafe { core::slice::from_raw_parts_mut(self.virt as *mut u8, self.byte_len) }
    }

    /// Zeroes the entire DMA buffer.
    #[inline]
    pub fn zero(&mut self) {
        unsafe {
            core::ptr::write_bytes(self.virt as *mut u8, 0, self.byte_len);
        }
    }
}

impl Drop for DmaBuffer {
    fn drop(&mut self) {
        if self.page_count > 0 && self.phys != 0 {
            let _ = frame::free_contiguous(self.phys, self.page_count);
        }
    }
}

// ============================================================================
// Shared ATA / ATAPI IDENTIFY (0xEC / 0xA1) & NVMe ASCII Decoders
// ============================================================================

/// Decoded metadata from a 512-byte (256-word) ATA `IDENTIFY DEVICE (0xEC)` or
/// `IDENTIFY PACKET DEVICE (0xA1)` response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AtaIdentifyData {
    pub model: String,
    pub serial: String,
    pub firmware: String,
    pub is_atapi: bool,
    pub removable: bool,
    pub supports_lba48: bool,
    pub total_sectors: u64,
    pub logical_sector_size: u32,
    pub is_ssd: bool,
    pub nominal_rpm: u16,
    /// Highest supported SATA generation advertised in Word 76 (`0` = unknown/PATA, `1..=3` = Gen1..3).
    pub max_sata_gen: u8,
}

/// Decodes a byte-swapped ATA IDENTIFY ASCII field (`words`), stripping control bytes and
/// leading/trailing whitespace.
///
/// Per the ATA/ATAPI specification, each 16-bit word holds the first character in bits `15:8`
/// and the second character in bits `7:0`.
pub fn decode_ata_string(words: &[u16]) -> String {
    let mut raw = alloc::vec::Vec::with_capacity(words.len() * 2);
    for &w in words {
        let hi = ((w >> 8) & 0xFF) as u8;
        let lo = (w & 0xFF) as u8;
        raw.push(sanitize_ascii_byte(hi));
        raw.push(sanitize_ascii_byte(lo));
    }
    trim_ascii_string(&raw)
}

/// Decodes an unswapped space-padded ASCII field (used by NVMe Identify Controller).
pub fn decode_padded_ascii(bytes: &[u8]) -> String {
    let mut raw = alloc::vec::Vec::with_capacity(bytes.len());
    for &b in bytes {
        raw.push(sanitize_ascii_byte(b));
    }
    trim_ascii_string(&raw)
}

#[inline]
fn sanitize_ascii_byte(b: u8) -> u8 {
    if (0x20..=0x7E).contains(&b) {
        b
    } else {
        b' '
    }
}

fn trim_ascii_string(bytes: &[u8]) -> String {
    let start = bytes.iter().position(|&b| b != b' ').unwrap_or(bytes.len());
    let end = bytes
        .iter()
        .rposition(|&b| b != b' ')
        .map(|i| i + 1)
        .unwrap_or(start);
    let mut out = String::with_capacity(end.saturating_sub(start));
    for &b in &bytes[start..end] {
        out.push(b as char);
    }
    out
}

/// Parses a 256-word (`512`-byte) ATA/ATAPI IDENTIFY payload into [`AtaIdentifyData`].
pub fn parse_ata_identify_words(words: &[u16; 256]) -> AtaIdentifyData {
    let config_word = words[0];
    // Bit 15 == 1 indicates ATAPI protocol device (unless CFA 0x848A).
    let is_atapi = (config_word & (1 << 15)) != 0 && config_word != 0x848A;
    let removable = (config_word & (1 << 7)) != 0 || is_atapi;

    let serial = decode_ata_string(&words[10..20]);
    let firmware = decode_ata_string(&words[23..27]);
    let model = decode_ata_string(&words[27..47]);

    let lba28_sectors = (words[60] as u64) | ((words[61] as u64) << 16);
    let supports_lba48 = (words[83] & (1 << 10)) != 0;
    let lba48_sectors = (words[100] as u64)
        | ((words[101] as u64) << 16)
        | ((words[102] as u64) << 32)
        | ((words[103] as u64) << 48);

    let total_sectors = if is_atapi {
        0
    } else if supports_lba48 && lba48_sectors > 0 {
        lba48_sectors
    } else {
        lba28_sectors
    };

    // Word 106: Physical / Logical sector size descriptor.
    let logical_sector_size = if is_atapi {
        SECTOR_SIZE_2048 as u32
    } else if (words[106] & 0xC000) == 0x4000 && (words[106] & (1 << 12)) != 0 {
        let words_per_sector = (words[117] as u32) | ((words[118] as u32) << 16);
        let bytes = words_per_sector.saturating_mul(2);
        if bytes >= 512 && bytes.is_power_of_two() && bytes <= 65536 {
            bytes
        } else {
            SECTOR_SIZE_512 as u32
        }
    } else {
        SECTOR_SIZE_512 as u32
    };

    // Word 217: Nominal Media Rotation Rate (1 == non-rotating solid-state drive).
    let nominal_rpm = words[217];
    let is_ssd = !is_atapi && nominal_rpm == 1;

    // Word 76: SATA capabilities (bit 3 = Gen3 6Gb/s, bit 2 = Gen2 3Gb/s, bit 1 = Gen1 1.5Gb/s).
    let sata_cap = words[76];
    let max_sata_gen = if sata_cap == 0 || sata_cap == 0xFFFF {
        0
    } else if (sata_cap & (1 << 3)) != 0 {
        3
    } else if (sata_cap & (1 << 2)) != 0 {
        2
    } else if (sata_cap & (1 << 1)) != 0 {
        1
    } else {
        0
    };

    AtaIdentifyData {
        model,
        serial,
        firmware,
        is_atapi,
        removable,
        supports_lba48,
        total_sectors,
        logical_sector_size,
        is_ssd,
        nominal_rpm,
        max_sata_gen,
    }
}

/// Parses a raw 512-byte little-endian ATA/ATAPI IDENTIFY buffer into [`AtaIdentifyData`].
pub fn parse_ata_identify_bytes(bytes: &[u8; 512]) -> AtaIdentifyData {
    let mut words = [0u16; 256];
    for (i, chunk) in bytes.chunks_exact(2).enumerate() {
        words[i] = u16::from_le_bytes([chunk[0], chunk[1]]);
    }
    parse_ata_identify_words(&words)
}
