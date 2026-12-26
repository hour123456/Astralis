//! Native Intel High Definition Audio (`PCI 04:03`) BAR0 MMIO Controller & Codec Driver.
//!
//! Implements the Intel High Definition Audio Specification Rev 1.0a:
//! - Controller discovery (`GCAP` ISS/OSS/BSS/NSDO/64OK, `VMIN`/`VMAJ`) and `GCTL.CRST` reset.
//! - Multi-codec slot discovery via `STATESTS` (up to 15 SDIN codec slots).
//! - Contiguous DMA CORB/RIRB verb ring initialization with safe bounded polling timeouts
//!   and automatic fallback to Immediate Command (`ICOI`/`ICII`/`ICIS`) registers.
//! - Codec vendor/device identification (Realtek ALC892/887/1220/897/662/269, QEMU Intel HDA,
//!   Intel/AMD/NVIDIA HDMI, IDT/Sigmatel, VIA, Conexant, Cirrus Logic, VMware).
//! - Audio Function Group (AFG) widget graph traversal: Output Pin Complex -> Mixer/Selector ->
//!   Audio Output DAC routing, EAPD enable, and hardware amplifier gain/mute control.
//! - 48 kHz 16-bit stereo Output Stream Descriptor (`SDnCTL`/`SDnCBL`/`SDnLVI`/`SDnFMT`/`BDL`)
//!   supporting both synchronous [`AudioDevice`] playback and non-blocking cyclic DMA streaming.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::mem::size_of;
use core::sync::atomic::{fence, Ordering};

use astralis_abi::{AudioDevice, AudioDeviceInfo, HalError};
use drivers_platform::pci::{PciBarKind, PciDevice};

use crate::io;
use crate::synth::{self, SAMPLE_RATE_HZ};

/// PCI Class Code for Multimedia controllers (`0x04`).
pub const PCI_CLASS_MULTIMEDIA: u8 = 0x04;

/// PCI Subclass for Intel High Definition Audio controllers (`0x03`).
pub const PCI_SUBCLASS_HDA: u8 = 0x03;

/// Maximum number of HDA codec address slots on an Azalia link (`0..15`).
pub const MAX_CODEC_SLOTS: usize = 15;

/// Default HDA output stream tag (`1..=15`; `0` is reserved/unused).
pub const DEFAULT_OUTPUT_STREAM_TAG: u8 = 1;

/// Default DMA PCM ring size in 4 KiB pages (16 pages = 64 KiB ≈ 341 ms @ 48 kHz 16-bit stereo).
pub const DEFAULT_DMA_RING_PAGES: usize = 16;

/// Control DMA page size (4 KiB): holds CORB (`0x000`), BDL (`0x400`), and RIRB (`0x800`).
pub const CTRL_PAGE_SIZE: usize = 4096;
/// Byte offset of CORB ring within the 4 KiB control DMA page (128-byte aligned, up to 256 x 4B).
pub const CTRL_CORB_OFFSET: usize = 0x000;
/// Byte offset of BDL table within the 4 KiB control DMA page (128-byte aligned, up to 32 x 16B).
pub const CTRL_BDL_OFFSET: usize = 0x400;
/// Byte offset of RIRB ring within the 4 KiB control DMA page (128-byte aligned, up to 256 x 8B).
pub const CTRL_RIRB_OFFSET: usize = 0x800;

/// Maximum BDL entries that fit in the control page slot (`0x400..0x800` = 1024B / 16B = 64).
pub const MAX_BDL_ENTRIES: usize = 32;

/// Bounded polling iteration limits to prevent hangs on broken/unresponsive hardware.
const RESET_POLL_LIMIT: usize = 50_000;
const DMA_STOP_POLL_LIMIT: usize = 20_000;
const VERB_POLL_LIMIT: usize = 50_000;
const SYNC_PLAY_STALL_LIMIT: usize = 200_000;

/// Intel HD Audio MMIO Register Map (Spec Rev 1.0a Section 3.3).
pub mod regs {
    /// Global Capabilities (`u16`).
    pub const GCAP: usize = 0x00;
    /// Minor Version (`u8`).
    pub const VMIN: usize = 0x02;
    /// Major Version (`u8`).
    pub const VMAJ: usize = 0x03;
    /// Output Payload Capability (`u16`).
    pub const OUTPAY: usize = 0x04;
    /// Input Payload Capability (`u16`).
    pub const INPAY: usize = 0x06;
    /// Global Control (`u32`).
    pub const GCTL: usize = 0x08;
    /// Wake Enable (`u16`).
    pub const WAKEEN: usize = 0x0C;
    /// State Change Status (`u16`, 15 codec slot bits `0..=14`, RW1C).
    pub const STATESTS: usize = 0x0E;
    /// Global Status (`u16`).
    pub const GSTS: usize = 0x10;
    /// Interrupt Control (`u32`).
    pub const INTCTL: usize = 0x20;
    /// Interrupt Status (`u32`).
    pub const INTSTS: usize = 0x24;
    /// Wall Clock Counter (`u32`).
    pub const WALCLK: usize = 0x30;
    /// Stream Synchronization (`u32`).
    pub const SSYNC: usize = 0x38;

    // CORB (Command Output Ring Buffer)
    pub const CORBLBASE: usize = 0x40;
    pub const CORBUBASE: usize = 0x44;
    pub const CORBWP: usize = 0x48;
    pub const CORBRP: usize = 0x4A;
    pub const CORBCTL: usize = 0x4C;
    pub const CORBSTS: usize = 0x4D;
    pub const CORBSIZE: usize = 0x4E;

    // RIRB (Response Input Ring Buffer)
    pub const RIRBLBASE: usize = 0x50;
    pub const RIRBUBASE: usize = 0x54;
    pub const RIRBWP: usize = 0x58;
    pub const RINTCNT: usize = 0x5A;
    pub const RIRBCTL: usize = 0x5C;
    pub const RIRBSTS: usize = 0x5D;
    pub const RIRBSIZE: usize = 0x5E;

    // Immediate Command Interface (optional fallback)
    pub const ICOI: usize = 0x60;
    pub const ICII: usize = 0x64;
    pub const ICIS: usize = 0x68;

    // DMA Position Buffer
    pub const DPLBASE: usize = 0x70;
    pub const DPUBASE: usize = 0x74;

    // Stream Descriptor Array Base and Per-Descriptor Stride
    pub const STREAM_DESC_BASE: usize = 0x80;
    pub const STREAM_DESC_STRIDE: usize = 0x20;

    // Stream Descriptor Relative Offsets
    pub const SD_CTL_LO: usize = 0x00; // u16: SRST, RUN, IOCE, FEIE, DEIE
    pub const SD_CTL_HI: usize = 0x02; // u8: STRIPE, TP, DIR, STRM[3:0]
    pub const SD_STS: usize = 0x03; // u8: BCIS, FIFOE, DESE, FIFORDY
    pub const SD_LPIB: usize = 0x04; // u32: Link Position in Current Buffer
    pub const SD_CBL: usize = 0x08; // u32: Cyclic Buffer Length (bytes)
    pub const SD_LVI: usize = 0x0C; // u16: Last Valid Index (BDL count - 1)
    pub const SD_FIFOD: usize = 0x10; // u16: FIFO Size
    pub const SD_FMT: usize = 0x12; // u16: Stream Format
    pub const SD_BDPL: usize = 0x18; // u32: BDL Pointer Lower Base Address
    pub const SD_BDPU: usize = 0x1C; // u32: BDL Pointer Upper Base Address

    // GCTL bits
    pub const GCTL_CRST: u32 = 1 << 0;
    pub const GCTL_FCNTRL: u32 = 1 << 1;
    pub const GCTL_UNSOL: u32 = 1 << 8;

    // STATESTS mask (15 codec slots)
    pub const STATESTS_MASK: u16 = 0x7FFF;

    // CORB / RIRB control bits
    pub const CORBCTL_CMEIE: u8 = 1 << 0;
    pub const CORBCTL_RUN: u8 = 1 << 1;
    pub const CORBRP_RST: u16 = 1 << 15;
    pub const RIRBCTL_INTCTL: u8 = 1 << 0;
    pub const RIRBCTL_DMAEN: u8 = 1 << 1;
    pub const RIRBCTL_OIC: u8 = 1 << 2;
    pub const RIRBWP_RST: u16 = 1 << 15;
    pub const RIRBSTS_RINTFL: u8 = 1 << 0;
    pub const RIRBSTS_RIRBOIS: u8 = 1 << 2;

    // Immediate Command Status bits
    pub const ICIS_ICB: u16 = 1 << 0;
    pub const ICIS_IRV: u16 = 1 << 1;

    // Stream Descriptor Control bits (SD_CTL_LO u16)
    pub const SD_CTL_SRST: u16 = 1 << 0;
    pub const SD_CTL_RUN: u16 = 1 << 1;
    pub const SD_CTL_IOCE: u16 = 1 << 2;
    pub const SD_CTL_FEIE: u16 = 1 << 3;
    pub const SD_CTL_DEIE: u16 = 1 << 4;

    // Stream Descriptor Control High byte bits (SD_CTL_HI u8, bits 23:16 of SDnCTL)
    pub const SD_CTL_HI_DIR_OUT: u8 = 1 << 3; // bit 19 of SDnCTL (bidirectional -> output)
    pub const SD_CTL_HI_STRM_SHIFT: u8 = 4; // bits 23:20 of SDnCTL

    // Stream Descriptor Status bits (SD_STS u8)
    pub const SD_STS_BCIS: u8 = 1 << 2;
    pub const SD_STS_FIFOE: u8 = 1 << 3;
    pub const SD_STS_DESE: u8 = 1 << 4;
    pub const SD_STS_FIFORDY: u8 = 1 << 5;
    pub const SD_STS_CLEAR_ALL: u8 = SD_STS_BCIS | SD_STS_FIFOE | SD_STS_DESE;
}

/// HDA Codec Verb IDs and Parameter IDs (Spec Rev 1.0a Section 7.3).
pub mod verbs {
    // 12-bit verb IDs (payload in bits 7:0)
    pub const GET_PARAMETER: u16 = 0xF00;
    pub const GET_CONNECTION_SELECT: u16 = 0xF01;
    pub const SET_CONNECTION_SELECT: u16 = 0x701;
    pub const GET_CONNECTION_LIST_ENTRY: u16 = 0xF02;
    pub const SET_POWER_STATE: u16 = 0x705;
    pub const SET_CONVERTER_CONTROL: u16 = 0x706;
    pub const SET_PIN_WIDGET_CONTROL: u16 = 0x707;
    pub const SET_EAPD_BTL: u16 = 0x70C;
    pub const GET_CONFIG_DEFAULT: u16 = 0xF1C;

    // 4-bit verb IDs (payload in bits 15:0)
    pub const SET_STREAM_FORMAT: u8 = 0x2;
    pub const SET_AMP_GAIN_MUTE: u8 = 0x3;

    // GET_PARAMETER IDs
    pub const PARAM_VENDOR_ID: u8 = 0x00;
    pub const PARAM_REVISION_ID: u8 = 0x02;
    pub const PARAM_SUBORDINATE_NODE_COUNT: u8 = 0x04;
    pub const PARAM_FUNCTION_GROUP_TYPE: u8 = 0x05;
    pub const PARAM_AUDIO_WIDGET_CAPS: u8 = 0x09;
    pub const PARAM_PIN_CAPS: u8 = 0x0C;
    pub const PARAM_IN_AMP_CAPS: u8 = 0x0D;
    pub const PARAM_CONN_LIST_LEN: u8 = 0x0E;
    pub const PARAM_OUT_AMP_CAPS: u8 = 0x12;

    // Function Group Types
    pub const FG_TYPE_AUDIO: u8 = 0x01;

    // Audio Widget Types (AWC bits 23:20)
    pub const WIDGET_AUDIO_OUTPUT: u8 = 0x0;
    pub const WIDGET_AUDIO_INPUT: u8 = 0x1;
    pub const WIDGET_AUDIO_MIXER: u8 = 0x2;
    pub const WIDGET_AUDIO_SELECTOR: u8 = 0x3;
    pub const WIDGET_PIN_COMPLEX: u8 = 0x4;

    // Pin Widget Control bits
    pub const PIN_CTL_OUT_EN: u8 = 1 << 6;
    pub const PIN_CTL_HP_EN: u8 = 1 << 7;

    // EAPD/BTL Enable bits
    pub const EAPD_ENABLE: u8 = 1 << 1;
}

/// Decoded Intel HD Audio Global Capabilities (`GCAP`, offset `0x00`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Gcap {
    /// Number of Output Streams Supported (`bits [15:12]`).
    pub oss: u8,
    /// Number of Input Streams Supported (`bits [11:8]`).
    pub iss: u8,
    /// Number of Bidirectional Streams Supported (`bits [7:3]`).
    pub bss: u8,
    /// Number of Serial Data Out Signals (`bits [2:1]`: `0` = 1 SDO, `1` = 2 SDO, `2` = 4 SDO).
    pub nsdo: u8,
    /// 64-bit DMA Addressing Supported (`bit 0`).
    pub addr_64bit: bool,
}

impl Gcap {
    /// Decodes a raw 16-bit `GCAP` register value.
    #[inline]
    pub const fn from_raw(raw: u16) -> Self {
        Self {
            oss: ((raw >> 12) & 0x0F) as u8,
            iss: ((raw >> 8) & 0x0F) as u8,
            bss: ((raw >> 3) & 0x1F) as u8,
            nsdo: ((raw >> 1) & 0x03) as u8,
            addr_64bit: (raw & 1) != 0,
        }
    }

    /// Encodes `Gcap` back into a 16-bit `GCAP` register value.
    #[inline]
    pub const fn to_raw(self) -> u16 {
        (((self.oss & 0x0F) as u16) << 12)
            | (((self.iss & 0x0F) as u16) << 8)
            | (((self.bss & 0x1F) as u16) << 3)
            | (((self.nsdo & 0x03) as u16) << 1)
            | (if self.addr_64bit { 1 } else { 0 })
    }

    /// Total number of stream descriptors exposed by the controller.
    #[inline]
    pub const fn total_streams(self) -> usize {
        (self.iss as usize) + (self.oss as usize) + (self.bss as usize)
    }

    /// Number of SDO signal lines (`1`, `2`, or `4`).
    #[inline]
    pub const fn sdo_count(self) -> u8 {
        match self.nsdo {
            0 => 1,
            1 => 2,
            2 => 4,
            _ => 1,
        }
    }

    /// Returns `(mmio_offset, is_bidirectional)` for the first output-capable stream descriptor.
    ///
    /// Per Intel HDA Spec Section 3.3.35, descriptors are ordered:
    /// `[Input 0..iss]`, `[Output iss..iss+oss]`, `[Bidir iss+oss..iss+oss+bss]`.
    #[inline]
    pub const fn first_output_stream_offset(self) -> Option<(usize, bool)> {
        if self.oss > 0 {
            Some((
                regs::STREAM_DESC_BASE + (self.iss as usize) * regs::STREAM_DESC_STRIDE,
                false,
            ))
        } else if self.bss > 0 {
            Some((
                regs::STREAM_DESC_BASE + (self.iss as usize) * regs::STREAM_DESC_STRIDE,
                true,
            ))
        } else {
            None
        }
    }
}

/// Supported CORB / RIRB ring sizes (Spec Rev 1.0a Sections 3.3.23 & 3.3.31).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum RingSize {
    Entries2 = 0b00,
    Entries16 = 0b01,
    Entries256 = 0b10,
}

impl RingSize {
    /// Selects the largest ring size supported by `CORBSIZE` / `RIRBSIZE` capability bits `[7:4]`.
    pub const fn select_best_from_cap(size_reg: u8) -> Option<Self> {
        let cap = (size_reg >> 4) & 0x0F;
        if (cap & 0x04) != 0 {
            Some(Self::Entries256)
        } else if (cap & 0x02) != 0 {
            Some(Self::Entries16)
        } else if (cap & 0x01) != 0 {
            Some(Self::Entries2)
        } else {
            None
        }
    }

    /// Number of entries in this ring size.
    #[inline]
    pub const fn entry_count(self) -> usize {
        match self {
            Self::Entries2 => 2,
            Self::Entries16 => 16,
            Self::Entries256 => 256,
        }
    }

    /// Encoded 2-bit size selector for `CORBSIZE[1:0]` / `RIRBSIZE[1:0]`.
    #[inline]
    pub const fn size_field(self) -> u8 {
        self as u8
    }
}

/// PCM bit depth field for Intel HDA Stream Format (`SDnFMT[6:4]`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SampleBits {
    Bits8 = 0b000,
    Bits16 = 0b001,
    Bits20 = 0b010,
    Bits24 = 0b011,
    Bits32 = 0b100,
}

impl SampleBits {
    /// Decodes bits `[6:4]` of `SDnFMT`.
    pub const fn from_raw(bits: u8) -> Option<Self> {
        match bits & 0x07 {
            0b000 => Some(Self::Bits8),
            0b001 => Some(Self::Bits16),
            0b010 => Some(Self::Bits20),
            0b011 => Some(Self::Bits24),
            0b100 => Some(Self::Bits32),
            _ => None,
        }
    }

    /// Container width in bytes per sample in DMA memory (HDA containers are 1, 2, or 4 bytes).
    #[inline]
    pub const fn container_bytes(self) -> usize {
        match self {
            Self::Bits8 => 1,
            Self::Bits16 => 2,
            Self::Bits20 | Self::Bits24 | Self::Bits32 => 4,
        }
    }
}

/// Decoded/encoded 16-bit Intel HDA Stream Format (`SDnFMT` & Codec Verb `0x2`).
///
/// Layout (Spec Rev 1.0a Section 3.7.1):
/// - `bit 15`: `non_pcm` (`0` = PCM, `1` = Non-PCM)
/// - `bit 14`: `base_44k1` (`0` = 48 kHz base, `1` = 44.1 kHz base)
/// - `bits 13:11`: `mult` (`0` = x1, `1` = x2, `2` = x3, `3` = x4)
/// - `bits 10:8`: `div` (`0..=7` => divide by `div + 1`)
/// - `bits 6:4`: `bits` ([`SampleBits`])
/// - `bits 3:0`: `channels - 1` (`0..=15` => `1..=16` channels)
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamFormat {
    pub non_pcm: bool,
    pub base_44k1: bool,
    pub mult: u8,
    pub div: u8,
    pub bits: SampleBits,
    pub channels: u8,
}

impl StreamFormat {
    /// Standard 48 kHz, 16-bit signed PCM, 2-channel stereo (`0x0011`).
    #[inline]
    pub const fn pcm_48khz_16bit_stereo() -> Self {
        Self {
            non_pcm: false,
            base_44k1: false,
            mult: 0,
            div: 0,
            bits: SampleBits::Bits16,
            channels: 2,
        }
    }

    /// Constructs a PCM [`StreamFormat`] for common HDA sample rates (`8 kHz .. 192 kHz`).
    pub const fn from_sample_rate(sample_rate_hz: u32, bits: SampleBits, channels: u8) -> Option<Self> {
        if channels == 0 || channels > 16 {
            return None;
        }
        let (base_44k1, mult, div) = match sample_rate_hz {
            8_000 => (false, 0, 5),   // 48000 / 6
            11_025 => (true, 0, 3),   // 44100 / 4
            16_000 => (false, 0, 2),  // 48000 / 3
            22_050 => (true, 0, 1),   // 44100 / 2
            24_000 => (false, 0, 1),  // 48000 / 2
            32_000 => (false, 1, 2),  // 48000 * 2 / 3
            44_100 => (true, 0, 0),   // 44100
            48_000 => (false, 0, 0),  // 48000
            88_200 => (true, 1, 0),   // 44100 * 2
            96_000 => (false, 1, 0),  // 48000 * 2
            144_000 => (false, 2, 0), // 48000 * 3
            176_400 => (true, 3, 0),  // 44100 * 4
            192_000 => (false, 3, 0), // 48000 * 4
            _ => return None,
        };
        Some(Self {
            non_pcm: false,
            base_44k1,
            mult,
            div,
            bits,
            channels,
        })
    }

    /// Encodes into the 16-bit HDA `SDnFMT` register value.
    #[inline]
    pub const fn to_raw(self) -> u16 {
        let ch_field = self.channels.saturating_sub(1) & 0x0F;
        ((if self.non_pcm { 1u16 } else { 0u16 }) << 15)
            | ((if self.base_44k1 { 1u16 } else { 0u16 }) << 14)
            | (((self.mult & 0x07) as u16) << 11)
            | (((self.div & 0x07) as u16) << 8)
            | (((self.bits as u8 & 0x07) as u16) << 4)
            | (ch_field as u16)
    }

    /// Decodes a 16-bit HDA `SDnFMT` register value.
    pub const fn from_raw(raw: u16) -> Option<Self> {
        let Some(bits) = SampleBits::from_raw(((raw >> 4) & 0x07) as u8) else {
            return None;
        };
        let mult = ((raw >> 11) & 0x07) as u8;
        if mult > 3 {
            return None;
        }
        Some(Self {
            non_pcm: (raw & (1 << 15)) != 0,
            base_44k1: (raw & (1 << 14)) != 0,
            mult,
            div: ((raw >> 8) & 0x07) as u8,
            bits,
            channels: ((raw & 0x0F) as u8) + 1,
        })
    }

    /// Effective sample rate in Hz (`base * (mult + 1) / (div + 1)`).
    #[inline]
    pub const fn sample_rate_hz(self) -> u32 {
        let base = if self.base_44k1 { 44_100 } else { 48_000 };
        base * ((self.mult as u32) + 1) / ((self.div as u32) + 1)
    }

    /// Bytes per interleaved audio frame (`container_bytes * channels`).
    #[inline]
    pub const fn frame_bytes(self) -> usize {
        self.bits.container_bytes() * (self.channels as usize)
    }
}

/// 16-byte Intel HDA Buffer Descriptor List (BDL) entry (Spec Rev 1.0a Section 3.6.3).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct BdlEntry {
    /// 64-bit physical address of the DMA audio buffer (must be 128-byte aligned).
    pub addr: u64,
    /// Length of this buffer in bytes.
    pub length: u32,
    /// Bit 0 = Interrupt on Completion (`IOC`), bits `31:1` reserved (`0`).
    pub ioc: u32,
}

const _: () = {
    assert!(size_of::<BdlEntry>() == 16);
};

/// 8-byte RIRB response entry written by the controller DMA engine.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RirbEntry {
    /// 32-bit codec verb response payload.
    pub response: u32,
    /// Bits `3:0` = codec address (`CAD`), bit 4 = Unsolicited Response flag (`UNSOL`).
    pub response_ex: u32,
}

const _: () = {
    assert!(size_of::<RirbEntry>() == 8);
};

/// Decoded HDA Output Amplifier Capabilities (`GET_PARAMETER(0x12)`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct OutputAmpCaps {
    /// Step index representing 0 dB gain (`bits [6:0]`).
    pub offset: u8,
    /// Maximum gain step (`bits [14:8]`; `0` means fixed gain / no programmable steps).
    pub num_steps: u8,
    /// Size of each gain step in units of 0.25 dB (`(bits[22:16] + 1) * 0.25 dB`).
    pub step_size_quarter_db: u8,
    /// `true` if bit 31 indicates hardware mute support.
    pub mute_capable: bool,
}

impl OutputAmpCaps {
    #[inline]
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            offset: (raw & 0x7F) as u8,
            num_steps: ((raw >> 8) & 0x7F) as u8,
            step_size_quarter_db: (((raw >> 16) & 0x7F) as u8).saturating_add(1),
            mute_capable: (raw & (1 << 31)) != 0,
        }
    }

    /// Maps a `0..=100` volume percentage into the codec amplifier step `0..=num_steps`.
    #[inline]
    pub const fn volume_to_gain_step(self, percent: u8) -> u8 {
        if self.num_steps == 0 {
            return 0;
        }
        let pct = if percent > 100 { 100 } else { percent } as u32;
        ((pct * (self.num_steps as u32) + 50) / 100) as u8
    }
}

/// Decoded Pin Configuration Default (`GET_CONFIG_DEFAULT = 0xF1C`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PinConfigDefault {
    /// Port connectivity (`bits [31:30]`: `0` = jack, `1` = no physical connection, `2` = fixed, `3` = both).
    pub connectivity: u8,
    /// Default device (`bits [23:20]`: `0` = Line Out, `1` = Speaker, `2` = HP Out, `4` = SPDIF Out, `5` = Digital Out).
    pub default_device: u8,
    /// Default association (`bits [7:4]`).
    pub association: u8,
    /// Sequence number within association (`bits [3:0]`).
    pub sequence: u8,
}

impl PinConfigDefault {
    #[inline]
    pub const fn from_raw(raw: u32) -> Self {
        Self {
            connectivity: ((raw >> 30) & 0x03) as u8,
            default_device: ((raw >> 20) & 0x0F) as u8,
            association: ((raw >> 4) & 0x0F) as u8,
            sequence: (raw & 0x0F) as u8,
        }
    }

    /// Preference score for choosing the primary analog/headphone/speaker output pin.
    pub const fn output_priority(self) -> u8 {
        if self.connectivity == 0b01 {
            // Explicitly marked "No physical connection" by BIOS/UEFI pin config.
            return 1;
        }
        match self.default_device {
            0x0 => 100, // Line Out
            0x1 => 95,  // Built-in Speaker
            0x2 => 90,  // Headphone Out
            0x4 | 0x5 => 40, // SPDIF / Digital Out
            _ => 20,
        }
    }
}

/// Encodes a 12-bit HDA codec verb (`(cad << 28) | (nid << 20) | (verb << 8) | param`).
#[inline]
pub const fn encode_verb_12(codec_addr: u8, nid: u8, verb: u16, param: u8) -> u32 {
    (((codec_addr & 0x0F) as u32) << 28)
        | ((nid as u32) << 20)
        | (((verb & 0x0FFF) as u32) << 8)
        | (param as u32)
}

/// Encodes a 4-bit HDA codec verb with 16-bit payload (`(cad << 28) | (nid << 20) | (verb << 16) | payload`).
#[inline]
pub const fn encode_verb_4(codec_addr: u8, nid: u8, verb: u8, payload: u16) -> u32 {
    (((codec_addr & 0x0F) as u32) << 28)
        | ((nid as u32) << 20)
        | (((verb & 0x0F) as u32) << 16)
        | (payload as u32)
}

/// Builds a `SET_AMP_GAIN_MUTE` (`0x3`) verb for an output or input amplifier.
#[allow(clippy::too_many_arguments)]
#[inline]
pub const fn encode_set_amp_gain_mute(
    codec_addr: u8,
    nid: u8,
    set_output: bool,
    set_input: bool,
    set_left: bool,
    set_right: bool,
    input_index: u8,
    mute: bool,
    gain: u8,
) -> u32 {
    let payload: u16 = ((if set_output { 1u16 } else { 0 }) << 15)
        | ((if set_input { 1u16 } else { 0 }) << 14)
        | ((if set_left { 1u16 } else { 0 }) << 13)
        | ((if set_right { 1u16 } else { 0 }) << 12)
        | (((input_index & 0x0F) as u16) << 8)
        | ((if mute { 1u16 } else { 0 }) << 7)
        | ((gain & 0x7F) as u16);
    encode_verb_4(codec_addr, nid, verbs::SET_AMP_GAIN_MUTE, payload)
}

/// Identifies a discovered HDA codec by its 16-bit Vendor ID and 16-bit Device ID.
pub fn identify_codec(vendor_id: u16, device_id: u16) -> String {
    let exact: Option<&'static str> = match vendor_id {
        // Realtek Semiconductor (0x10EC)
        0x10EC => match device_id {
            0x0233 | 0x0235 | 0x0236 => Some("Realtek ALC233/236 HD Audio Codec"),
            0x0255 | 0x0256 => Some("Realtek ALC255/256 HD Audio Codec"),
            0x0262 => Some("Realtek ALC262 HD Audio Codec"),
            0x0269 => Some("Realtek ALC269 HD Audio Codec"),
            0x0272 => Some("Realtek ALC272 HD Audio Codec"),
            0x0282 | 0x0283 => Some("Realtek ALC282/283 HD Audio Codec"),
            0x0295 => Some("Realtek ALC295 HD Audio Codec"),
            0x0662 => Some("Realtek ALC662 HD Audio Codec"),
            0x0883 => Some("Realtek ALC883 HD Audio Codec"),
            0x0887 => Some("Realtek ALC887 HD Audio Codec"),
            0x0888 => Some("Realtek ALC888 HD Audio Codec"),
            0x0889 => Some("Realtek ALC889 HD Audio Codec"),
            0x0892 => Some("Realtek ALC892 HD Audio Codec"),
            0x0897 => Some("Realtek ALC897 HD Audio Codec"),
            0x0900 => Some("Realtek ALC1150 HD Audio Codec"),
            0x0B00 | 0x088B => Some("Realtek ALC1200 HD Audio Codec"),
            0x1168 | 0x1220 => Some("Realtek ALC1220 HD Audio Codec"),
            0x4080 => Some("Realtek ALC4080 HD Audio Codec"),
            _ => None,
        },
        // QEMU Virtual Intel HDA Codecs (0x1AF4)
        0x1AF4 => match device_id {
            0x0011 => Some("QEMU Intel HDA Output Codec"),
            0x0012 => Some("QEMU Intel HDA Duplex Codec (v1)"),
            0x0021 => Some("QEMU Intel HDA Micro Codec"),
            0x0022 => Some("QEMU Intel HDA Duplex Codec"),
            _ => Some("QEMU Virtual HDA Codec"),
        },
        // Intel DisplayPort / HDMI Codecs (0x8086)
        0x8086 => match device_id {
            0x2805..=0x281F => Some("Intel DisplayPort / HDMI HD Audio Codec"),
            _ => Some("Intel HD Audio Codec"),
        },
        // VIA Technologies (0x1106)
        0x1106 => match device_id {
            0x0397 => Some("VIA VT1708B HD Audio Codec"),
            0x0441 => Some("VIA VT2020/2021 HD Audio Codec"),
            0x4397 => Some("VIA VT1708S HD Audio Codec"),
            _ => None,
        },
        // IDT / SigmaTel (0x111D / 0x8384)
        0x111D | 0x8384 => Some("IDT / SigmaTel HD Audio Codec"),
        // Conexant (0x14F1)
        0x14F1 => Some("Conexant HD Audio Codec"),
        // Cirrus Logic (0x1013)
        0x1013 => Some("Cirrus Logic CS42xx HD Audio Codec"),
        // Analog Devices (0x11D4)
        0x11D4 => Some("Analog Devices AD198x HD Audio Codec"),
        // NVIDIA HDMI/DP (0x10DE)
        0x10DE => Some("NVIDIA HDMI/DP HD Audio Codec"),
        // AMD / ATI HDMI/DP (0x1002)
        0x1002 => Some("AMD Radeon HDMI/DP HD Audio Codec"),
        // Creative Labs (0x1102)
        0x1102 => Some("Creative Sound Blaster HDA Codec"),
        // VMware Virtual HDA Codec (0x15AD)
        0x15AD => Some("VMware Virtual HD Audio Codec"),
        _ => None,
    };

    if let Some(name) = exact {
        return String::from(name);
    }

    let vendor = match vendor_id {
        0x10EC => "Realtek",
        0x8086 => "Intel",
        0x1AF4 => "QEMU",
        0x1002 => "AMD/ATI",
        0x10DE => "NVIDIA",
        0x1106 => "VIA",
        0x11D4 => "Analog Devices",
        0x14F1 => "Conexant",
        0x15AD => "VMware",
        _ => "Generic",
    };
    format!("{} HDA Codec [{:04X}:{:04X}]", vendor, vendor_id, device_id)
}

/// Discovered HDA audio codec metadata and resolved playback widget path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CodecInfo {
    /// Codec address on the HDA link (`0..15`).
    pub codec_addr: u8,
    pub vendor_id: u16,
    pub device_id: u16,
    pub revision_id: u32,
    pub name: String,
    /// Audio Function Group Node ID (if present).
    pub afg_nid: Option<u8>,
    /// Selected Audio Output DAC Node ID (if resolved).
    pub dac_nid: Option<u8>,
    /// Selected Output Pin Complex Node ID (if resolved).
    pub pin_nid: Option<u8>,
    /// Optional intermediate Mixer/Selector Node ID between DAC and Pin.
    pub mixer_nid: Option<u8>,
    /// Output amplifier capabilities on the DAC (or AFG default).
    pub dac_amp_caps: OutputAmpCaps,
    /// Output amplifier capabilities on the Output Pin.
    pub pin_amp_caps: OutputAmpCaps,
}

/// Active verb transport method used by [`HdaController`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerbTransport {
    /// Standard DMA CORB / RIRB ring buffers.
    CorbRirb,
    /// Immediate Command Interface (`ICOI`/`ICII`/`ICIS`) fallback.
    Immediate,
}

/// MMIO register access trait for [`HdaController`], enabling deterministic host unit tests.
pub trait HdaMmio: Send {
    fn read_u8(&self, offset: usize) -> u8;
    fn read_u16(&self, offset: usize) -> u16;
    fn read_u32(&self, offset: usize) -> u32;
    fn write_u8(&mut self, offset: usize, value: u8);
    fn write_u16(&mut self, offset: usize, value: u16);
    fn write_u32(&mut self, offset: usize, value: u32);
}

/// Real HHDM-mapped MMIO register accessor for PCI BAR0.
#[derive(Debug, Clone, Copy)]
pub struct PhysHdaMmio {
    virt_base: u64,
    bar_size: usize,
}

impl PhysHdaMmio {
    /// Creates an MMIO accessor for mapped virtual address `virt_base` spanning `bar_size` bytes.
    ///
    /// # Safety
    /// Caller must ensure `[virt_base, virt_base + bar_size)` is mapped Uncacheable MMIO.
    pub const unsafe fn new(virt_base: u64, bar_size: usize) -> Self {
        Self {
            virt_base,
            bar_size,
        }
    }

    #[inline]
    pub const fn virt_base(&self) -> u64 {
        self.virt_base
    }
}

impl HdaMmio for PhysHdaMmio {
    #[inline]
    fn read_u8(&self, offset: usize) -> u8 {
        if offset >= self.bar_size {
            return 0xFF;
        }
        unsafe { io::mmio_read_u8(self.virt_base.wrapping_add(offset as u64)) }
    }

    #[inline]
    fn read_u16(&self, offset: usize) -> u16 {
        if offset + 2 > self.bar_size {
            return 0xFFFF;
        }
        unsafe { io::mmio_read_u16(self.virt_base.wrapping_add(offset as u64)) }
    }

    #[inline]
    fn read_u32(&self, offset: usize) -> u32 {
        if offset + 4 > self.bar_size {
            return 0xFFFF_FFFF;
        }
        unsafe { io::mmio_read_u32(self.virt_base.wrapping_add(offset as u64)) }
    }

    #[inline]
    fn write_u8(&mut self, offset: usize, value: u8) {
        if offset < self.bar_size {
            unsafe { io::mmio_write_u8(self.virt_base.wrapping_add(offset as u64), value) };
        }
    }

    #[inline]
    fn write_u16(&mut self, offset: usize, value: u16) {
        if offset + 2 <= self.bar_size {
            unsafe { io::mmio_write_u16(self.virt_base.wrapping_add(offset as u64), value) };
        }
    }

    #[inline]
    fn write_u32(&mut self, offset: usize, value: u32) {
        if offset + 4 <= self.bar_size {
            unsafe { io::mmio_write_u32(self.virt_base.wrapping_add(offset as u64), value) };
        }
    }
}

/// Contiguous DMA memory region descriptor (backed either by `kernel_mm` frames or test RAM).
#[derive(Debug)]
pub struct DmaRegion {
    pub phys: u64,
    pub virt: u64,
    pub size: usize,
    page_count: usize,
    owned_by_frame_alloc: bool,
}

impl DmaRegion {
    /// Allocates `page_count` zeroed contiguous 4 KiB physical frames via `kernel_mm`.
    pub fn alloc_kernel_frames(
        page_count: usize,
        hhdm_offset: u64,
        allow_64bit: bool,
    ) -> Option<Self> {
        if page_count == 0 {
            return None;
        }
        let phys = if allow_64bit {
            kernel_mm::alloc_contiguous(page_count, 1)?
        } else {
            kernel_mm::alloc_contiguous_below(page_count, 1, 0x1_0000_0000)?
        };
        let virt = hhdm_offset.wrapping_add(phys);
        let size = page_count * kernel_mm::PAGE_SIZE;
        Some(Self {
            phys,
            virt,
            size,
            page_count,
            owned_by_frame_alloc: true,
        })
    }

    /// Wraps a caller-managed 128-byte-aligned DMA region (used by host unit tests).
    ///
    /// # Safety
    /// Caller must ensure `[virt, virt + size)` remains valid and exclusively accessible for
    /// the lifetime of the [`HdaController`].
    pub unsafe fn from_external(phys: u64, virt: u64, size: usize) -> Self {
        Self {
            phys,
            virt,
            size,
            page_count: size / 4096,
            owned_by_frame_alloc: false,
        }
    }

    #[inline]
    fn read_u32(&self, offset: usize) -> u32 {
        debug_assert!(offset + 4 <= self.size);
        unsafe { core::ptr::read_volatile((self.virt + offset as u64) as *const u32) }
    }

    #[inline]
    fn write_u32(&mut self, offset: usize, val: u32) {
        debug_assert!(offset + 4 <= self.size);
        unsafe { core::ptr::write_volatile((self.virt + offset as u64) as *mut u32, val) };
    }

    #[inline]
    fn write_u64(&mut self, offset: usize, val: u64) {
        debug_assert!(offset + 8 <= self.size);
        unsafe { core::ptr::write_volatile((self.virt + offset as u64) as *mut u64, val) };
    }

    #[inline]
    fn write_i16(&mut self, byte_offset: usize, sample: i16) {
        debug_assert!(byte_offset + 2 <= self.size);
        unsafe { core::ptr::write_volatile((self.virt + byte_offset as u64) as *mut i16, sample) };
    }

    fn zero_all(&mut self) {
        if self.virt != 0 && self.size > 0 {
            unsafe {
                core::ptr::write_bytes(self.virt as *mut u8, 0, self.size);
            }
        }
    }
}

impl Drop for DmaRegion {
    fn drop(&mut self) {
        if self.owned_by_frame_alloc && self.page_count > 0 {
            let _ = kernel_mm::free_contiguous(self.phys, self.page_count);
        }
    }
}

/// Optional pair of DMA regions (`control` = 4 KiB CORB/BDL/RIRB, `pcm_ring` = >= 8 KiB PCM).
pub struct HdaDmaBuffers {
    pub ctrl: DmaRegion,
    pub pcm_ring: DmaRegion,
}

/// Returns `true` if `dev` is an Intel HD Audio PCI controller (`class 0x04, subclass 0x03`).
#[inline]
pub const fn is_hda_pci_device(dev: &PciDevice) -> bool {
    dev.class_code == PCI_CLASS_MULTIMEDIA && dev.subclass == PCI_SUBCLASS_HDA
}

/// Native Intel High Definition Audio (`04:03`) controller driver.
pub struct HdaController<M: HdaMmio = PhysHdaMmio> {
    mmio: M,
    controller_name: String,
    pci_vendor_id: u16,
    pci_device_id: u16,
    gcap: Gcap,
    version_major: u8,
    version_minor: u8,
    statests_mask: u16,
    transport: VerbTransport,
    ctrl_dma: Option<DmaRegion>,
    pcm_dma: Option<DmaRegion>,
    corb_entries: usize,
    corb_wp: usize,
    rirb_entries: usize,
    rirb_rp: usize,
    codecs: Vec<CodecInfo>,
    active_codec_index: Option<usize>,
    output_sd_offset: Option<usize>,
    output_sd_is_bidir: bool,
    output_stream_tag: u8,
    output_format: StreamFormat,
    bdl_entry_count: usize,
    ring_bytes: usize,
    dma_write_pos: usize,
    last_lpib: usize,
    stream_running: bool,
    volume_percent: u8,
    muted: bool,
}

// Safety: `HdaController` owns its MMIO accessor and DMA regions exclusively under `&mut self`.
unsafe impl<M: HdaMmio> Send for HdaController<M> {}

impl HdaController<PhysHdaMmio> {
    /// Probes and initializes an Intel HD Audio controller from a discovered [`PciDevice`].
    ///
    /// Maps PCI BAR0 MMIO via `kernel_mm::map_mmio` (falling back to `hhdm_offset + bar0`),
    /// enables PCI Bus Mastering, applies the Intel TCSEL TC0 DMA coherency fix, allocates
    /// contiguous DMA frames when available, resets the controller, enumerates codecs, and
    /// arms a 48 kHz 16-bit stereo output stream.
    pub fn probe_pci(dev: &PciDevice, hhdm_offset: u64) -> Result<Self, HalError> {
        if !is_hda_pci_device(dev) {
            return Err(HalError::NoDevice);
        }

        let bar0 = dev.bar_address(0).ok_or(HalError::NoDevice)?;
        if bar0.kind != PciBarKind::Memory || bar0.address == 0 {
            return Err(HalError::NoDevice);
        }

        // Enable Memory Space & Bus Mastering so CORB/RIRB/BDL DMA works.
        dev.enable_bus_mastering();

        // Intel HDA PCH/ICH quirk: force TCSEL (PCI offset 0x44 bits [2:0]) to TC0
        // so DMA audio streams stay cache-coherent and glitch-free.
        if dev.vendor_id == 0x8086 {
            let tcsel = dev.read_u8(0x44);
            if (tcsel & 0x07) != 0 {
                dev.write_u8(0x44, tcsel & !0x07);
            }
        }

        let bar_size = 0x4000usize; // Standard HDA BAR0 register space is 16 KiB
        let virt_base = match kernel_mm::map_mmio(bar0.address, bar_size) {
            Ok(v) => v,
            Err(_) => hhdm_offset.wrapping_add(bar0.address),
        };
        if virt_base == 0 {
            return Err(HalError::IoError);
        }

        let mmio = unsafe { PhysHdaMmio::new(virt_base, bar_size) };
        let gcap_preview = Gcap::from_raw(mmio.read_u16(regs::GCAP));
        let dma = Self::allocate_kernel_dma(hhdm_offset, gcap_preview.addr_64bit);

        Self::init_with_mmio(
            mmio,
            dev.description(),
            dev.vendor_id,
            dev.device_id,
            dma,
        )
    }

    fn allocate_kernel_dma(hhdm_offset: u64, allow_64bit: bool) -> Option<HdaDmaBuffers> {
        let ctrl = DmaRegion::alloc_kernel_frames(1, hhdm_offset, allow_64bit)?;
        // Try 16 pages (64 KiB), fall back to 4 pages (16 KiB), then 2 pages (8 KiB).
        let pcm_ring = DmaRegion::alloc_kernel_frames(DEFAULT_DMA_RING_PAGES, hhdm_offset, allow_64bit)
            .or_else(|| DmaRegion::alloc_kernel_frames(4, hhdm_offset, allow_64bit))
            .or_else(|| DmaRegion::alloc_kernel_frames(2, hhdm_offset, allow_64bit))?;
        Some(HdaDmaBuffers { ctrl, pcm_ring })
    }
}

impl<M: HdaMmio> HdaController<M> {
    /// Initializes an HDA controller over any [`HdaMmio`] backend (hardware BAR0 or mock MMIO).
    pub fn init_with_mmio(
        mmio: M,
        controller_name: String,
        pci_vendor_id: u16,
        pci_device_id: u16,
        dma: Option<HdaDmaBuffers>,
    ) -> Result<Self, HalError> {
        let gcap_raw = mmio.read_u16(regs::GCAP);
        if gcap_raw == 0xFFFF {
            return Err(HalError::NoDevice);
        }
        let gcap = Gcap::from_raw(gcap_raw);
        let version_minor = mmio.read_u8(regs::VMIN);
        let version_major = mmio.read_u8(regs::VMAJ);
        let (output_sd_offset, output_sd_is_bidir) = match gcap.first_output_stream_offset() {
            Some((off, bidir)) => (Some(off), bidir),
            None => (None, false),
        };

        let (ctrl_dma, pcm_dma) = match dma {
            Some(bufs) => (Some(bufs.ctrl), Some(bufs.pcm_ring)),
            None => (None, None),
        };

        let mut ctrl = Self {
            mmio,
            controller_name,
            pci_vendor_id,
            pci_device_id,
            gcap,
            version_major,
            version_minor,
            statests_mask: 0,
            transport: VerbTransport::Immediate,
            ctrl_dma,
            pcm_dma,
            corb_entries: 0,
            corb_wp: 0,
            rirb_entries: 0,
            rirb_rp: 0,
            codecs: Vec::new(),
            active_codec_index: None,
            output_sd_offset,
            output_sd_is_bidir,
            output_stream_tag: DEFAULT_OUTPUT_STREAM_TAG,
            output_format: StreamFormat::pcm_48khz_16bit_stereo(),
            bdl_entry_count: 0,
            ring_bytes: 0,
            dma_write_pos: 0,
            last_lpib: 0,
            stream_running: false,
            volume_percent: 80,
            muted: false,
        };

        // 1. Reset controller via GCTL.CRST and discover codecs via STATESTS.
        ctrl.reset_controller()?;

        // 2. Disable controller interrupts & DMA position buffer (we poll SDnLPIB safely).
        ctrl.mmio.write_u32(regs::INTCTL, 0);
        ctrl.mmio.write_u32(regs::DPLBASE, 0);
        ctrl.mmio.write_u32(regs::DPUBASE, 0);

        // 3. Initialize CORB / RIRB rings if DMA control page is available.
        if ctrl.init_corb_rirb().is_ok() {
            ctrl.transport = VerbTransport::CorbRirb;
        } else {
            ctrl.transport = VerbTransport::Immediate;
        }

        // 4. Enumerate all active codec slots reported by STATESTS (0..15).
        ctrl.enumerate_codecs();

        // 5. Configure output stream descriptor and BDL if DMA PCM buffer is available.
        let _ = ctrl.setup_output_stream();

        Ok(ctrl)
    }

    /// Returns the decoded `GCAP` register capabilities.
    #[inline]
    pub const fn capabilities(&self) -> Gcap {
        self.gcap
    }

    /// Returns the HDA specification version `(major, minor)`.
    #[inline]
    pub const fn hda_version(&self) -> (u8, u8) {
        (self.version_major, self.version_minor)
    }

    /// Returns the 15-bit `STATESTS` mask captured immediately after controller reset.
    #[inline]
    pub const fn statests_mask(&self) -> u16 {
        self.statests_mask
    }

    /// Returns the active verb transport mechanism (`CorbRirb` or `Immediate`).
    #[inline]
    pub const fn verb_transport(&self) -> VerbTransport {
        self.transport
    }

    /// Returns all codecs discovered across slots `0..15`.
    #[inline]
    pub fn codecs(&self) -> &[CodecInfo] {
        &self.codecs
    }

    /// Returns the currently active output codec (if any).
    #[inline]
    pub fn active_codec(&self) -> Option<&CodecInfo> {
        self.active_codec_index.and_then(|i| self.codecs.get(i))
    }

    /// Returns `true` if at least one active audio codec was detected on the link.
    #[inline]
    pub fn has_codec(&self) -> bool {
        !self.codecs.is_empty()
    }

    /// Returns the configured output stream descriptor MMIO offset (if present).
    #[inline]
    pub const fn output_stream_offset(&self) -> Option<usize> {
        self.output_sd_offset
    }

    /// Returns the active output [`StreamFormat`].
    #[inline]
    pub const fn output_format(&self) -> StreamFormat {
        self.output_format
    }

    /// Returns the number of configured BDL entries (`0` if DMA ring not available).
    #[inline]
    pub const fn bdl_entry_count(&self) -> usize {
        self.bdl_entry_count
    }

    /// Returns the total cyclic DMA ring size in bytes.
    #[inline]
    pub const fn ring_bytes(&self) -> usize {
        self.ring_bytes
    }

    /// Returns `true` if the output DMA stream is currently running (`SDnCTL.RUN`).
    #[inline]
    pub const fn is_stream_running(&self) -> bool {
        self.stream_running
    }

    /// Returns a reference to the underlying MMIO accessor (useful for host unit tests).
    #[inline]
    pub const fn mmio(&self) -> &M {
        &self.mmio
    }

    /// Returns a mutable reference to the underlying MMIO accessor.
    #[inline]
    pub fn mmio_mut(&mut self) -> &mut M {
        &mut self.mmio
    }

    /// Resets the HDA controller via `GCTL.CRST`, waits for codec link sync, and captures `STATESTS`.
    fn reset_controller(&mut self) -> Result<(), HalError> {
        // Stop any previously active CORB/RIRB DMA before reset.
        self.mmio.write_u8(regs::CORBCTL, 0);
        self.mmio.write_u8(regs::RIRBCTL, 0);

        // Clear any stale STATESTS bits before entering reset.
        self.mmio.write_u16(regs::STATESTS, regs::STATESTS_MASK);

        // Assert controller reset (CRST = 0).
        let gctl = self.mmio.read_u32(regs::GCTL);
        self.mmio.write_u32(regs::GCTL, gctl & !regs::GCTL_CRST);

        let mut entered = false;
        for _ in 0..RESET_POLL_LIMIT {
            if (self.mmio.read_u32(regs::GCTL) & regs::GCTL_CRST) == 0 {
                entered = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !entered {
            return Err(HalError::Timeout);
        }

        // Hold controller in reset briefly (>= 100 µs per Intel HDA spec).
        io::delay_us(150);

        // De-assert controller reset (CRST = 1).
        let gctl2 = self.mmio.read_u32(regs::GCTL);
        self.mmio.write_u32(regs::GCTL, gctl2 | regs::GCTL_CRST);

        let mut exited = false;
        for _ in 0..RESET_POLL_LIMIT {
            if (self.mmio.read_u32(regs::GCTL) & regs::GCTL_CRST) != 0 {
                exited = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !exited {
            return Err(HalError::Timeout);
        }

        // Spec Section 4.3 requires >= 521 µs after CRST=1 for codecs to complete
        // initialization and assert their STATESTS presence bits.
        io::delay_us(1_000);

        let mask = self.mmio.read_u16(regs::STATESTS) & regs::STATESTS_MASK;
        self.statests_mask = mask;
        // Acknowledge RW1C bits in STATESTS.
        if mask != 0 {
            self.mmio.write_u16(regs::STATESTS, mask);
        }
        Ok(())
    }

    /// Initializes DMA CORB and RIRB verb rings in the 4 KiB control page.
    fn init_corb_rirb(&mut self) -> Result<(), HalError> {
        let Some(ref mut ctrl) = self.ctrl_dma else {
            return Err(HalError::NotInitialized);
        };
        if ctrl.size < CTRL_PAGE_SIZE {
            return Err(HalError::BufferTooSmall);
        }
        ctrl.zero_all();
        let corb_phys = ctrl.phys + (CTRL_CORB_OFFSET as u64);
        let rirb_phys = ctrl.phys + (CTRL_RIRB_OFFSET as u64);

        // --- Stop CORB & RIRB DMA ---
        self.mmio.write_u8(regs::CORBCTL, 0);
        self.mmio.write_u8(regs::RIRBCTL, 0);

        let mut stopped = false;
        for _ in 0..DMA_STOP_POLL_LIMIT {
            let c_run = (self.mmio.read_u8(regs::CORBCTL) & regs::CORBCTL_RUN) == 0;
            let r_run = (self.mmio.read_u8(regs::RIRBCTL) & regs::RIRBCTL_DMAEN) == 0;
            if c_run && r_run {
                stopped = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !stopped {
            return Err(HalError::Timeout);
        }

        // --- Configure CORB ---
        let corb_size_reg = self.mmio.read_u8(regs::CORBSIZE);
        let corb_ring_size =
            RingSize::select_best_from_cap(corb_size_reg).ok_or(HalError::NotSupported)?;
        self.corb_entries = corb_ring_size.entry_count();
        self.mmio
            .write_u8(regs::CORBSIZE, (corb_size_reg & 0xFC) | corb_ring_size.size_field());

        self.mmio.write_u32(regs::CORBLBASE, corb_phys as u32);
        self.mmio
            .write_u32(regs::CORBUBASE, (corb_phys >> 32) as u32);

        // Reset CORB Read Pointer (`CORBRP.CORBRPRST` 1 -> 0 handshake).
        self.mmio.write_u16(regs::CORBRP, regs::CORBRP_RST);
        for _ in 0..1_000 {
            if (self.mmio.read_u16(regs::CORBRP) & regs::CORBRP_RST) != 0 {
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        self.mmio.write_u16(regs::CORBRP, 0);
        let mut rp_cleared = false;
        for _ in 0..DMA_STOP_POLL_LIMIT {
            if (self.mmio.read_u16(regs::CORBRP) & regs::CORBRP_RST) == 0 {
                rp_cleared = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !rp_cleared {
            return Err(HalError::Timeout);
        }

        self.corb_wp = 0;
        self.mmio.write_u16(regs::CORBWP, 0);
        self.mmio.write_u8(regs::CORBSTS, 0x01); // Clear CMEI

        // --- Configure RIRB ---
        let rirb_size_reg = self.mmio.read_u8(regs::RIRBSIZE);
        let rirb_ring_size =
            RingSize::select_best_from_cap(rirb_size_reg).ok_or(HalError::NotSupported)?;
        self.rirb_entries = rirb_ring_size.entry_count();
        self.mmio
            .write_u8(regs::RIRBSIZE, (rirb_size_reg & 0xFC) | rirb_ring_size.size_field());

        self.mmio.write_u32(regs::RIRBLBASE, rirb_phys as u32);
        self.mmio
            .write_u32(regs::RIRBUBASE, (rirb_phys >> 32) as u32);

        // Reset RIRB Write Pointer.
        self.mmio.write_u16(regs::RIRBWP, regs::RIRBWP_RST);
        self.rirb_rp = 0;
        self.mmio.write_u16(regs::RINTCNT, 1);
        self.mmio
            .write_u8(regs::RIRBSTS, regs::RIRBSTS_RINTFL | regs::RIRBSTS_RIRBOIS);

        // --- Start CORB & RIRB DMA engines ---
        fence(Ordering::SeqCst);
        self.mmio.write_u8(regs::CORBCTL, regs::CORBCTL_RUN);
        self.mmio.write_u8(regs::RIRBCTL, regs::RIRBCTL_DMAEN);

        let mut started = false;
        for _ in 0..DMA_STOP_POLL_LIMIT {
            let c_on = (self.mmio.read_u8(regs::CORBCTL) & regs::CORBCTL_RUN) != 0;
            let r_on = (self.mmio.read_u8(regs::RIRBCTL) & regs::RIRBCTL_DMAEN) != 0;
            if c_on && r_on {
                started = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !started {
            self.mmio.write_u8(regs::CORBCTL, 0);
            self.mmio.write_u8(regs::RIRBCTL, 0);
            return Err(HalError::Timeout);
        }

        Ok(())
    }

    /// Sends a 32-bit HDA verb over the active verb transport (CORB/RIRB or Immediate Command)
    /// and returns the 32-bit solicited codec response.
    pub fn send_verb(&mut self, verb: u32) -> Result<u32, HalError> {
        match self.transport {
            VerbTransport::CorbRirb => self.send_verb_corb_rirb(verb),
            VerbTransport::Immediate => self.send_verb_immediate(verb),
        }
    }

    fn send_verb_corb_rirb(&mut self, verb: u32) -> Result<u32, HalError> {
        if self.corb_entries == 0 || self.rirb_entries == 0 {
            return Err(HalError::NotInitialized);
        }
        let target_cad = (verb >> 28) & 0x0F;
        let next_wp = (self.corb_wp + 1) % self.corb_entries;
        {
            let ctrl = self.ctrl_dma.as_mut().ok_or(HalError::NotInitialized)?;
            ctrl.write_u32(CTRL_CORB_OFFSET + next_wp * 4, verb);
        }
        fence(Ordering::SeqCst);
        self.corb_wp = next_wp;
        self.mmio.write_u16(regs::CORBWP, next_wp as u16);

        for _ in 0..VERB_POLL_LIMIT {
            let hw_wp = ((self.mmio.read_u16(regs::RIRBWP) & 0xFF) as usize) % self.rirb_entries;
            while self.rirb_rp != hw_wp {
                self.rirb_rp = (self.rirb_rp + 1) % self.rirb_entries;
                fence(Ordering::SeqCst);
                let (resp, resp_ex) = {
                    let ctrl = self.ctrl_dma.as_ref().ok_or(HalError::NotInitialized)?;
                    let entry_off = CTRL_RIRB_OFFSET + self.rirb_rp * 8;
                    (ctrl.read_u32(entry_off), ctrl.read_u32(entry_off + 4))
                };
                // Clear status latch if raised.
                let rsts = self.mmio.read_u8(regs::RIRBSTS);
                if (rsts & (regs::RIRBSTS_RINTFL | regs::RIRBSTS_RIRBOIS)) != 0 {
                    self.mmio.write_u8(regs::RIRBSTS, rsts);
                }
                // Skip unsolicited responses (bit 4 of response_ex).
                if (resp_ex & (1 << 4)) != 0 {
                    continue;
                }
                // Accept solicited response matching target codec (or if hardware left resp_ex 0).
                if (resp_ex & 0x0F) == target_cad || resp_ex == 0 {
                    return Ok(resp);
                }
            }
            io::delay_us(2);
            io::cpu_pause();
        }

        Err(HalError::Timeout)
    }

    fn send_verb_immediate(&mut self, verb: u32) -> Result<u32, HalError> {
        let mut ready = false;
        for _ in 0..VERB_POLL_LIMIT {
            if (self.mmio.read_u16(regs::ICIS) & regs::ICIS_ICB) == 0 {
                ready = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !ready {
            return Err(HalError::Timeout);
        }

        // Clear stale Immediate Result Valid bit (RW1C).
        self.mmio.write_u16(regs::ICIS, regs::ICIS_IRV);
        self.mmio.write_u32(regs::ICOI, verb);
        self.mmio.write_u16(regs::ICIS, regs::ICIS_ICB);

        for _ in 0..VERB_POLL_LIMIT {
            let status = self.mmio.read_u16(regs::ICIS);
            if (status & regs::ICIS_ICB) == 0 && (status & regs::ICIS_IRV) != 0 {
                let resp = self.mmio.read_u32(regs::ICII);
                self.mmio.write_u16(regs::ICIS, regs::ICIS_IRV);
                return Ok(resp);
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        Err(HalError::Timeout)
    }

    /// Queries a codec node parameter via `GET_PARAMETER (0xF00)`.
    #[inline]
    fn get_param(&mut self, cad: u8, nid: u8, param: u8) -> Result<u32, HalError> {
        self.send_verb(encode_verb_12(cad, nid, verbs::GET_PARAMETER, param))
    }

    /// Enumerates all codecs reported in `STATESTS` (slots `0..15`) and configures the best
    /// Audio Function Group output path (Pin Complex -> optional Mixer/Selector -> DAC).
    fn enumerate_codecs(&mut self) {
        self.codecs.clear();
        self.active_codec_index = None;

        for cad in 0..(MAX_CODEC_SLOTS as u8) {
            if (self.statests_mask & (1u16 << cad)) == 0 {
                continue;
            }
            let Ok(vid_did) = self.get_param(cad, 0, verbs::PARAM_VENDOR_ID) else {
                continue;
            };
            let vendor_id = ((vid_did >> 16) & 0xFFFF) as u16;
            let device_id = (vid_did & 0xFFFF) as u16;
            if vendor_id == 0x0000 || vendor_id == 0xFFFF {
                continue;
            }
            let revision_id = self.get_param(cad, 0, verbs::PARAM_REVISION_ID).unwrap_or(0);
            let name = identify_codec(vendor_id, device_id);

            let mut info = CodecInfo {
                codec_addr: cad,
                vendor_id,
                device_id,
                revision_id,
                name,
                afg_nid: None,
                dac_nid: None,
                pin_nid: None,
                mixer_nid: None,
                dac_amp_caps: OutputAmpCaps::default(),
                pin_amp_caps: OutputAmpCaps::default(),
            };

            self.discover_and_configure_codec(&mut info);

            let idx = self.codecs.len();
            let is_playable = info.dac_nid.is_some();
            self.codecs.push(info);
            if self.active_codec_index.is_none() || (is_playable && !self.active_codec_is_playable())
            {
                self.active_codec_index = Some(idx);
            }
        }

        // Apply initial volume & mute settings to the selected codec.
        let _ = self.apply_codec_volume();
    }

    fn active_codec_is_playable(&self) -> bool {
        self.active_codec()
            .map(|c| c.dac_nid.is_some())
            .unwrap_or(false)
    }

    fn discover_and_configure_codec(&mut self, info: &mut CodecInfo) {
        let cad = info.codec_addr;
        let Ok(root_nodes) = self.get_param(cad, 0, verbs::PARAM_SUBORDINATE_NODE_COUNT) else {
            return;
        };
        let fg_start = ((root_nodes >> 16) & 0xFF) as u8;
        let fg_count = (root_nodes & 0xFF) as u8;

        // Locate the Audio Function Group (type == 0x01).
        let mut afg_nid = None;
        for offset in 0..fg_count {
            let nid = fg_start.wrapping_add(offset);
            if let Ok(fg_type) = self.get_param(cad, nid, verbs::PARAM_FUNCTION_GROUP_TYPE) {
                if (fg_type & 0xFF) as u8 == verbs::FG_TYPE_AUDIO {
                    afg_nid = Some(nid);
                    break;
                }
            }
        }
        let Some(afg) = afg_nid else {
            return;
        };
        info.afg_nid = Some(afg);

        // Power on the Audio Function Group to D0.
        let _ = self.send_verb(encode_verb_12(cad, afg, verbs::SET_POWER_STATE, 0x00));
        let afg_out_amp = self
            .get_param(cad, afg, verbs::PARAM_OUT_AMP_CAPS)
            .map(OutputAmpCaps::from_raw)
            .unwrap_or_default();
        let afg_in_amp = self
            .get_param(cad, afg, verbs::PARAM_IN_AMP_CAPS)
            .map(OutputAmpCaps::from_raw)
            .unwrap_or_default();

        let Ok(widgets) = self.get_param(cad, afg, verbs::PARAM_SUBORDINATE_NODE_COUNT) else {
            return;
        };
        let w_start = ((widgets >> 16) & 0xFF) as u8;
        let w_count = (widgets & 0xFF) as u8;

        let mut dacs: Vec<(u8, u32)> = Vec::new();
        let mut mixers: Vec<(u8, u8, u32)> = Vec::new(); // (nid, widget_type, awc)
        let mut output_pins: Vec<(u8, u8, u32, u32, PinConfigDefault)> = Vec::new();
        let mut best_pin: Option<(u8, u8, u32, u32)> = None; // (nid, priority, awc, pin_caps)

        for offset in 0..w_count {
            let nid = w_start.wrapping_add(offset);
            let Ok(awc) = self.get_param(cad, nid, verbs::PARAM_AUDIO_WIDGET_CAPS) else {
                continue;
            };
            let wtype = ((awc >> 20) & 0x0F) as u8;
            match wtype {
                verbs::WIDGET_AUDIO_OUTPUT => {
                    dacs.push((nid, awc));
                }
                verbs::WIDGET_AUDIO_MIXER | verbs::WIDGET_AUDIO_SELECTOR => {
                    mixers.push((nid, wtype, awc));
                }
                verbs::WIDGET_PIN_COMPLEX => {
                    let pin_caps = self.get_param(cad, nid, verbs::PARAM_PIN_CAPS).unwrap_or(0);
                    // Bit 4 = Output Capable.
                    if (pin_caps & (1 << 4)) != 0 {
                        let cfg_raw = self
                            .send_verb(encode_verb_12(cad, nid, verbs::GET_CONFIG_DEFAULT, 0))
                            .unwrap_or(0);
                        let pin_cfg = PinConfigDefault::from_raw(cfg_raw);
                        let prio = pin_cfg.output_priority();
                        output_pins.push((nid, prio, awc, pin_caps, pin_cfg));
                        let replace = match best_pin {
                            None => true,
                            Some((_, best_prio, _, _)) => prio > best_prio,
                        };
                        if replace {
                            best_pin = Some((nid, prio, awc, pin_caps));
                        }
                    }
                }
                _ => {}
            }
        }

        // Resolve DAC and optional Mixer/Selector from the best Output Pin's connection list.
        let mut chosen_dac: Option<(u8, u32)> = None;
        let mut chosen_mixer: Option<(u8, u8, u32, u8)> = None; // (mixer_nid, wtype, awc, select_idx)

        if let Some((pin_nid, _, pin_awc, pin_caps)) = best_pin {
            info.pin_nid = Some(pin_nid);

            let pin_conns = self.read_connection_list(cad, pin_nid);
            'search: for (pin_conn_idx, &target) in pin_conns.iter().enumerate() {
                if let Some(&dac) = dacs.iter().find(|&&(nid, _)| nid == target) {
                    chosen_dac = Some(dac);
                    if pin_conns.len() > 1 {
                        let _ = self.send_verb(encode_verb_12(
                            cad,
                            pin_nid,
                            verbs::SET_CONNECTION_SELECT,
                            pin_conn_idx as u8,
                        ));
                    }
                    break 'search;
                }
                if let Some(&(mx_nid, mx_type, mx_awc)) =
                    mixers.iter().find(|&&(nid, _, _)| nid == target)
                {
                    let mx_conns = self.read_connection_list(cad, mx_nid);
                    for (mx_idx, &mx_target) in mx_conns.iter().enumerate() {
                        if let Some(&dac) = dacs.iter().find(|&&(nid, _)| nid == mx_target) {
                            chosen_dac = Some(dac);
                            chosen_mixer = Some((mx_nid, mx_type, mx_awc, mx_idx as u8));
                            if pin_conns.len() > 1 {
                                let _ = self.send_verb(encode_verb_12(
                                    cad,
                                    pin_nid,
                                    verbs::SET_CONNECTION_SELECT,
                                    pin_conn_idx as u8,
                                ));
                            }
                            break 'search;
                        }
                    }
                }
            }

            // Power on, enable, and unmute the primary Output Pin Complex.
            info.pin_amp_caps =
                self.enable_output_pin(cad, pin_nid, pin_awc, pin_caps, afg_out_amp);
        }

        // Fall back to first DAC if pin didn't list connections explicitly.
        if chosen_dac.is_none() {
            chosen_dac = dacs.first().copied();
        }

        // Enable secondary connected analog output pins (e.g. front-panel headphones alongside
        // rear line-out on Realtek ALC desktop codecs) that share the chosen DAC or Mixer path.
        let primary_pin = info.pin_nid;
        let path_target_a = chosen_mixer.map(|(nid, _, _, _)| nid);
        let path_target_b = chosen_dac.map(|(nid, _)| nid);
        for &(p_nid, _, p_awc, p_caps, p_cfg) in &output_pins {
            if Some(p_nid) == primary_pin || p_cfg.connectivity == 0b01 {
                continue;
            }
            if !matches!(p_cfg.default_device, 0x0 | 0x1 | 0x2) {
                continue;
            }
            let conns = self.read_connection_list(cad, p_nid);
            if let Some(conn_idx) = conns
                .iter()
                .position(|&t| Some(t) == path_target_a || Some(t) == path_target_b)
            {
                if conns.len() > 1 {
                    let _ = self.send_verb(encode_verb_12(
                        cad,
                        p_nid,
                        verbs::SET_CONNECTION_SELECT,
                        conn_idx as u8,
                    ));
                }
                let _ = self.enable_output_pin(cad, p_nid, p_awc, p_caps, afg_out_amp);
            }
        }

        // Configure intermediate Mixer / Selector at 0 dB unity gain if present in the path.
        if let Some((mx_nid, mx_type, mx_awc, mx_idx)) = chosen_mixer {
            info.mixer_nid = Some(mx_nid);
            let _ = self.send_verb(encode_verb_12(cad, mx_nid, verbs::SET_POWER_STATE, 0x00));
            if mx_type == verbs::WIDGET_AUDIO_SELECTOR {
                let _ = self.send_verb(encode_verb_12(
                    cad,
                    mx_nid,
                    verbs::SET_CONNECTION_SELECT,
                    mx_idx,
                ));
            }
            if (mx_awc & (1 << 2)) != 0 {
                let mx_out_amp = self.resolve_amp_caps(
                    cad,
                    mx_nid,
                    mx_awc,
                    verbs::PARAM_OUT_AMP_CAPS,
                    afg_out_amp,
                );
                let unity = mx_out_amp.offset.min(mx_out_amp.num_steps);
                let _ = self.send_verb(encode_set_amp_gain_mute(
                    cad, mx_nid, true, false, true, true, 0, false, unity,
                ));
            }
            if (mx_awc & (1 << 1)) != 0 {
                let mx_in_amp = self.resolve_amp_caps(
                    cad,
                    mx_nid,
                    mx_awc,
                    verbs::PARAM_IN_AMP_CAPS,
                    afg_in_amp,
                );
                let unity = mx_in_amp.offset.min(mx_in_amp.num_steps);
                let _ = self.send_verb(encode_set_amp_gain_mute(
                    cad, mx_nid, false, true, true, true, mx_idx, false, unity,
                ));
            }
        }

        // Configure selected Audio Output DAC.
        if let Some((dac_nid, dac_awc)) = chosen_dac {
            info.dac_nid = Some(dac_nid);
            let _ = self.send_verb(encode_verb_12(cad, dac_nid, verbs::SET_POWER_STATE, 0x00));

            // Bind DAC to stream tag (`DEFAULT_OUTPUT_STREAM_TAG`), channel 0.
            let conv_ctl = (self.output_stream_tag << 4) | 0;
            let _ = self.send_verb(encode_verb_12(
                cad,
                dac_nid,
                verbs::SET_CONVERTER_CONTROL,
                conv_ctl,
            ));

            // Configure DAC converter stream format (48 kHz 16-bit stereo = 0x0011).
            let _ = self.send_verb(encode_verb_4(
                cad,
                dac_nid,
                verbs::SET_STREAM_FORMAT,
                self.output_format.to_raw(),
            ));

            // Read DAC output amplifier capabilities (honoring AmpParamOverride bit 3).
            info.dac_amp_caps = if (dac_awc & (1 << 2)) != 0 {
                self.resolve_amp_caps(cad, dac_nid, dac_awc, verbs::PARAM_OUT_AMP_CAPS, afg_out_amp)
            } else {
                OutputAmpCaps::default()
            };
        }
    }

    /// Resolves amplifier capabilities for a widget, honoring `AWC.AmpParamOverride` (bit 3).
    fn resolve_amp_caps(
        &mut self,
        cad: u8,
        nid: u8,
        awc: u32,
        param: u8,
        afg_default: OutputAmpCaps,
    ) -> OutputAmpCaps {
        let override_bit = (awc & (1 << 3)) != 0;
        let raw = self.get_param(cad, nid, param).unwrap_or(0);
        if raw != 0 && (override_bit || afg_default == OutputAmpCaps::default()) {
            OutputAmpCaps::from_raw(raw)
        } else if !override_bit && afg_default != OutputAmpCaps::default() {
            afg_default
        } else if raw != 0 {
            OutputAmpCaps::from_raw(raw)
        } else {
            afg_default
        }
    }

    /// Powers on, enables output/headphone drive + EAPD, and unmutes an Output Pin Complex.
    fn enable_output_pin(
        &mut self,
        cad: u8,
        pin_nid: u8,
        pin_awc: u32,
        pin_caps: u32,
        afg_out_amp: OutputAmpCaps,
    ) -> OutputAmpCaps {
        let _ = self.send_verb(encode_verb_12(cad, pin_nid, verbs::SET_POWER_STATE, 0x00));
        let mut pin_ctl = verbs::PIN_CTL_OUT_EN;
        if (pin_caps & (1 << 3)) != 0 {
            pin_ctl |= verbs::PIN_CTL_HP_EN;
        }
        let _ = self.send_verb(encode_verb_12(
            cad,
            pin_nid,
            verbs::SET_PIN_WIDGET_CONTROL,
            pin_ctl,
        ));
        if (pin_caps & (1 << 16)) != 0 {
            let _ = self.send_verb(encode_verb_12(
                cad,
                pin_nid,
                verbs::SET_EAPD_BTL,
                verbs::EAPD_ENABLE,
            ));
        }

        if (pin_awc & (1 << 2)) != 0 {
            let pin_amp = self.resolve_amp_caps(
                cad,
                pin_nid,
                pin_awc,
                verbs::PARAM_OUT_AMP_CAPS,
                afg_out_amp,
            );
            let unity = pin_amp.offset.min(pin_amp.num_steps);
            let _ = self.send_verb(encode_set_amp_gain_mute(
                cad, pin_nid, true, false, true, true, 0, false, unity,
            ));
            pin_amp
        } else {
            OutputAmpCaps::default()
        }
    }

    /// Reads the widget connection list for `(cad, nid)` (supports short-form 8-bit entries).
    fn read_connection_list(&mut self, cad: u8, nid: u8) -> Vec<u8> {
        let mut out = Vec::new();
        let Ok(len_reg) = self.get_param(cad, nid, verbs::PARAM_CONN_LIST_LEN) else {
            return out;
        };
        let long_form = (len_reg & 0x80) != 0;
        let count = (len_reg & 0x7F) as usize;
        if count == 0 || long_form {
            return out;
        }

        let mut idx = 0usize;
        while idx < count {
            let Ok(word) = self.send_verb(encode_verb_12(
                cad,
                nid,
                verbs::GET_CONNECTION_LIST_ENTRY,
                idx as u8,
            )) else {
                break;
            };
            for byte_i in 0..4 {
                if idx + byte_i >= count {
                    break;
                }
                let entry = ((word >> (byte_i * 8)) & 0xFF) as u8;
                // Bit 7 indicates a range `prev..=entry&0x7F`.
                if (entry & 0x80) != 0 {
                    if let Some(&prev) = out.last() {
                        let end = entry & 0x7F;
                        for r in (prev.saturating_add(1))..=end {
                            out.push(r);
                        }
                    }
                } else if entry != 0 {
                    out.push(entry);
                }
            }
            idx += 4;
        }
        out
    }

    /// Programs hardware DAC & Pin amplifier gain/mute registers on the active codec.
    fn apply_codec_volume(&mut self) -> Result<(), HalError> {
        let Some(codec) = self.active_codec().cloned() else {
            return Ok(());
        };
        let muted = self.muted || self.volume_percent == 0;

        if let Some(dac_nid) = codec.dac_nid {
            if codec.dac_amp_caps.num_steps > 0 || codec.dac_amp_caps.mute_capable {
                let gain = codec.dac_amp_caps.volume_to_gain_step(self.volume_percent);
                let _ = self.send_verb(encode_set_amp_gain_mute(
                    codec.codec_addr,
                    dac_nid,
                    true,
                    false,
                    true,
                    true,
                    0,
                    muted,
                    gain,
                ));
            }
        }
        if let Some(pin_nid) = codec.pin_nid {
            if codec.pin_amp_caps.num_steps > 0 || codec.pin_amp_caps.mute_capable {
                let gain = if codec.dac_amp_caps.num_steps > 0 {
                    // Avoid double attenuation when DAC already controls gain: keep pin at 0 dB.
                    codec.pin_amp_caps.offset.min(codec.pin_amp_caps.num_steps)
                } else {
                    codec.pin_amp_caps.volume_to_gain_step(self.volume_percent)
                };
                let _ = self.send_verb(encode_set_amp_gain_mute(
                    codec.codec_addr,
                    pin_nid,
                    true,
                    false,
                    true,
                    true,
                    0,
                    muted,
                    gain,
                ));
            }
        }
        Ok(())
    }

    /// Returns `true` if software PCM volume scaling should be applied (when no hardware amp steps exist).
    #[inline]
    fn needs_software_volume_scaling(&self) -> bool {
        match self.active_codec() {
            Some(c) => c.dac_amp_caps.num_steps == 0 && c.pin_amp_caps.num_steps == 0,
            None => true,
        }
    }

    /// Configures the Output Stream Descriptor (`SDnCTL`/`SDnCBL`/`SDnLVI`/`SDnFMT`/`SDnBDPL/U`)
    /// and populates the Buffer Descriptor List (BDL) across the contiguous PCM DMA ring.
    pub fn setup_output_stream(&mut self) -> Result<(), HalError> {
        let sd = self.output_sd_offset.ok_or(HalError::NotSupported)?;
        if self.ctrl_dma.is_none() || self.pcm_dma.is_none() {
            return Err(HalError::NotInitialized);
        }

        // Stop & reset stream descriptor before programming BDL/CBL/FMT.
        self.reset_output_stream()?;

        let (bdl_phys, bdl_count, total_ring_bytes) = {
            let pcm = self.pcm_dma.as_mut().ok_or(HalError::NotInitialized)?;
            pcm.zero_all();

            // Intel HDA spec requires at least 2 BDL entries (`LVI >= 1`).
            let chunk_size: usize = if pcm.size >= 8192 { 4096 } else { pcm.size / 2 };
            if chunk_size < 128 || (chunk_size & 0x7F) != 0 {
                return Err(HalError::BufferTooSmall);
            }
            let count = (pcm.size / chunk_size).min(MAX_BDL_ENTRIES);
            if count < 2 {
                return Err(HalError::BufferTooSmall);
            }
            let total = count * chunk_size;
            let pcm_phys = pcm.phys;

            let ctrl = self.ctrl_dma.as_mut().ok_or(HalError::NotInitialized)?;
            for i in 0..count {
                let entry_off = CTRL_BDL_OFFSET + i * size_of::<BdlEntry>();
                let buf_phys = pcm_phys + (i * chunk_size) as u64;
                let ioc = if i + 1 == count { 1u32 } else { 0u32 };
                ctrl.write_u64(entry_off, buf_phys);
                ctrl.write_u32(entry_off + 8, chunk_size as u32);
                ctrl.write_u32(entry_off + 12, ioc);
            }
            fence(Ordering::SeqCst);
            (ctrl.phys + (CTRL_BDL_OFFSET as u64), count, total)
        };

        self.bdl_entry_count = bdl_count;
        self.ring_bytes = total_ring_bytes;
        self.dma_write_pos = 0;
        self.last_lpib = 0;

        // Program SDnCTL high byte: stream tag (bits 23:20) + DIR=1 if bidirectional stream.
        let mut ctl_hi = (self.output_stream_tag & 0x0F) << regs::SD_CTL_HI_STRM_SHIFT;
        if self.output_sd_is_bidir {
            ctl_hi |= regs::SD_CTL_HI_DIR_OUT;
        }
        self.mmio.write_u8(sd + regs::SD_CTL_HI, ctl_hi);

        // Clear any pending status flags.
        self.mmio.write_u8(sd + regs::SD_STS, regs::SD_STS_CLEAR_ALL);

        // Program Cyclic Buffer Length, Last Valid Index, Stream Format, and BDL Pointer.
        self.mmio.write_u32(sd + regs::SD_CBL, total_ring_bytes as u32);
        self.mmio.write_u16(sd + regs::SD_LVI, (bdl_count - 1) as u16);
        self.mmio
            .write_u16(sd + regs::SD_FMT, self.output_format.to_raw());
        self.mmio.write_u32(sd + regs::SD_BDPL, bdl_phys as u32);
        self.mmio
            .write_u32(sd + regs::SD_BDPU, (bdl_phys >> 32) as u32);

        Ok(())
    }

    /// Stops and performs the `SDnCTL.SRST` 1 -> 0 stream reset handshake.
    fn reset_output_stream(&mut self) -> Result<(), HalError> {
        let sd = self.output_sd_offset.ok_or(HalError::NotSupported)?;

        // Ensure stream RUN bit is clear first.
        self.stop_stream();

        // Enter stream reset (`SRST = 1`).
        let ctl = self.mmio.read_u16(sd + regs::SD_CTL_LO);
        self.mmio
            .write_u16(sd + regs::SD_CTL_LO, ctl | regs::SD_CTL_SRST);

        let mut entered = false;
        for _ in 0..DMA_STOP_POLL_LIMIT {
            if (self.mmio.read_u16(sd + regs::SD_CTL_LO) & regs::SD_CTL_SRST) != 0 {
                entered = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !entered {
            return Err(HalError::Timeout);
        }

        // Exit stream reset (`SRST = 0`).
        let ctl2 = self.mmio.read_u16(sd + regs::SD_CTL_LO);
        self.mmio
            .write_u16(sd + regs::SD_CTL_LO, ctl2 & !regs::SD_CTL_SRST);

        let mut exited = false;
        for _ in 0..DMA_STOP_POLL_LIMIT {
            if (self.mmio.read_u16(sd + regs::SD_CTL_LO) & regs::SD_CTL_SRST) == 0 {
                exited = true;
                break;
            }
            io::delay_us(2);
            io::cpu_pause();
        }
        if !exited {
            return Err(HalError::Timeout);
        }

        self.mmio.write_u8(sd + regs::SD_STS, regs::SD_STS_CLEAR_ALL);
        Ok(())
    }

    /// Stops the active output DMA stream cleanly (`SDnCTL.RUN = 0`).
    pub fn stop_stream(&mut self) {
        if let Some(sd) = self.output_sd_offset {
            let ctl = self.mmio.read_u16(sd + regs::SD_CTL_LO);
            if (ctl & regs::SD_CTL_RUN) != 0 {
                self.mmio
                    .write_u16(sd + regs::SD_CTL_LO, ctl & !regs::SD_CTL_RUN);
                for _ in 0..DMA_STOP_POLL_LIMIT {
                    if (self.mmio.read_u16(sd + regs::SD_CTL_LO) & regs::SD_CTL_RUN) == 0 {
                        break;
                    }
                    io::delay_us(2);
                    io::cpu_pause();
                }
            }
            self.mmio.write_u8(sd + regs::SD_STS, regs::SD_STS_CLEAR_ALL);
        }
        self.stream_running = false;
    }

    /// Starts non-blocking DMA playback of 48 kHz 16-bit interleaved stereo `samples`.
    ///
    /// Pre-fills the cyclic DMA ring buffer, sets `SDnCTL.RUN`, and returns immediately with
    /// the number of `i16` samples already copied into DMA memory.
    pub fn start_stream_async(&mut self, samples: &[i16]) -> Result<usize, HalError> {
        let sd = self.output_sd_offset.ok_or(HalError::NotSupported)?;
        if self.ring_bytes == 0 || self.pcm_dma.is_none() {
            return Err(HalError::NotInitialized);
        }

        // Re-arm stream cleanly at LPIB = 0.
        self.setup_output_stream()?;

        let ring_samples = self.ring_bytes / 2;
        let to_copy = samples.len().min(ring_samples);
        let sw_scale = self.needs_software_volume_scaling();
        let vol = self.volume_percent;
        let muted = self.muted;

        {
            let pcm = self.pcm_dma.as_mut().ok_or(HalError::NotInitialized)?;
            for (i, &raw) in samples[..to_copy].iter().enumerate() {
                let s = if muted {
                    0
                } else if sw_scale {
                    synth::scale_sample_i16(raw, vol, false)
                } else {
                    raw
                };
                pcm.write_i16(i * 2, s);
            }
            // Zero remainder of ring if clip fits inside one ring pass.
            for i in to_copy..ring_samples {
                pcm.write_i16(i * 2, 0);
            }
        }
        fence(Ordering::SeqCst);

        self.dma_write_pos = 0;
        self.last_lpib = 0;

        let ctl = self.mmio.read_u16(sd + regs::SD_CTL_LO);
        self.mmio
            .write_u16(sd + regs::SD_CTL_LO, ctl | regs::SD_CTL_RUN);
        self.stream_running = true;

        Ok(to_copy)
    }

    /// Advances non-blocking DMA playback by refilling consumed DMA ring slots based on `SDnLPIB`.
    ///
    /// Returns `(samples_consumed_from_remaining, still_playing)`.
    pub fn poll_stream_async(
        &mut self,
        remaining_samples: &[i16],
        tail_silence_bytes: &mut usize,
    ) -> (usize, bool) {
        if !self.stream_running {
            return (0, false);
        }
        let Some(sd) = self.output_sd_offset else {
            self.stop_stream();
            return (0, false);
        };
        if self.ring_bytes == 0 || self.pcm_dma.is_none() {
            self.stop_stream();
            return (0, false);
        }

        // Clear any latched IOC/FIFO status bits so hardware stays clean.
        let sts = self.mmio.read_u8(sd + regs::SD_STS);
        if (sts & regs::SD_STS_CLEAR_ALL) != 0 {
            self.mmio.write_u8(sd + regs::SD_STS, sts & regs::SD_STS_CLEAR_ALL);
        }

        let lpib = (self.mmio.read_u32(sd + regs::SD_LPIB) as usize) % self.ring_bytes;
        // Align consumed bytes to 4-byte stereo i16 frame boundary.
        let raw_delta = (lpib + self.ring_bytes - self.last_lpib) % self.ring_bytes;
        let consumed_bytes = raw_delta & !3;
        if consumed_bytes == 0 {
            return (0, true);
        }
        self.last_lpib = (self.last_lpib + consumed_bytes) % self.ring_bytes;

        let sw_scale = self.needs_software_volume_scaling();
        let vol = self.volume_percent;
        let muted = self.muted;
        let mut samples_fed = 0usize;

        {
            let pcm = match self.pcm_dma.as_mut() {
                Some(p) => p,
                None => {
                    self.stop_stream();
                    return (0, false);
                }
            };
            let mut bytes_left = consumed_bytes;
            while bytes_left >= 2 {
                let sample = if samples_fed < remaining_samples.len() {
                    let raw = remaining_samples[samples_fed];
                    samples_fed += 1;
                    if muted {
                        0
                    } else if sw_scale {
                        synth::scale_sample_i16(raw, vol, false)
                    } else {
                        raw
                    }
                } else {
                    *tail_silence_bytes = tail_silence_bytes.saturating_sub(2);
                    0
                };
                pcm.write_i16(self.dma_write_pos, sample);
                self.dma_write_pos = (self.dma_write_pos + 2) % self.ring_bytes;
                bytes_left -= 2;
            }
        }
        fence(Ordering::SeqCst);

        if samples_fed >= remaining_samples.len() && *tail_silence_bytes == 0 {
            self.stop_stream();
            (samples_fed, false)
        } else {
            (samples_fed, true)
        }
    }
}

impl<M: HdaMmio> Drop for HdaController<M> {
    fn drop(&mut self) {
        self.stop_stream();
        // Halt CORB/RIRB DMA before `DmaRegion` frees backing frames.
        self.mmio.write_u8(regs::CORBCTL, 0);
        self.mmio.write_u8(regs::RIRBCTL, 0);
    }
}

/// Converts arbitrary 1- or 2-channel `i16` PCM at `sample_rate_hz` into 48 kHz interleaved stereo.
pub fn normalize_to_48k_stereo(samples: &[i16], sample_rate_hz: u32, channels: u8) -> Vec<i16> {
    if samples.is_empty() || sample_rate_hz == 0 || (channels != 1 && channels != 2) {
        return Vec::new();
    }
    let ch = channels as usize;
    let in_frames = samples.len() / ch;
    if in_frames == 0 {
        return Vec::new();
    }

    // Fast path: already 48 kHz stereo.
    if sample_rate_hz == SAMPLE_RATE_HZ && channels == 2 {
        return samples[..in_frames * 2].to_vec();
    }

    // Fast path: 48 kHz mono -> stereo duplicate.
    if sample_rate_hz == SAMPLE_RATE_HZ && channels == 1 {
        let mut out = Vec::with_capacity(in_frames * 2);
        for &s in &samples[..in_frames] {
            out.push(s);
            out.push(s);
        }
        return out;
    }

    // Fixed-point linear resampler to 48 kHz stereo (zero floating point).
    let out_frames = ((in_frames as u64) * (SAMPLE_RATE_HZ as u64) / (sample_rate_hz as u64))
        .max(1) as usize;
    let mut out = Vec::with_capacity(out_frames * 2);
    let step_q16 = (((sample_rate_hz as u64) << 16) / (SAMPLE_RATE_HZ as u64)).max(1);
    let mut pos_q16: u64 = 0;

    for _ in 0..out_frames {
        let idx0 = ((pos_q16 >> 16) as usize).min(in_frames - 1);
        let idx1 = (idx0 + 1).min(in_frames - 1);
        let frac = (pos_q16 & 0xFFFF) as i32;

        let (l0, r0) = if ch == 2 {
            (samples[idx0 * 2] as i32, samples[idx0 * 2 + 1] as i32)
        } else {
            let m = samples[idx0] as i32;
            (m, m)
        };
        let (l1, r1) = if ch == 2 {
            (samples[idx1 * 2] as i32, samples[idx1 * 2 + 1] as i32)
        } else {
            let m = samples[idx1] as i32;
            (m, m)
        };

        let l = (l0 + (((l1 - l0) * frac) >> 16)).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        let r = (r0 + (((r1 - r0) * frac) >> 16)).clamp(i16::MIN as i32, i16::MAX as i32) as i16;
        out.push(l);
        out.push(r);
        pos_q16 = pos_q16.saturating_add(step_q16);
    }
    out
}

impl<M: HdaMmio> AudioDevice for HdaController<M> {
    fn info(&self) -> AudioDeviceInfo {
        let (codec_name, vendor_id, device_id) = match self.active_codec() {
            Some(c) => (c.name.clone(), c.vendor_id, c.device_id),
            None => (
                String::from("No HDA Codec Attached"),
                self.pci_vendor_id,
                self.pci_device_id,
            ),
        };
        AudioDeviceInfo {
            name: self.controller_name.clone(),
            codec_name,
            vendor_id,
            device_id,
            sample_rate_hz: self.output_format.sample_rate_hz(),
            channels: self.output_format.channels,
            muted: self.muted,
            volume_percent: self.volume_percent,
        }
    }

    fn play_pcm_i16(
        &mut self,
        samples: &[i16],
        sample_rate_hz: u32,
        channels: u8,
    ) -> Result<(), HalError> {
        if channels == 0 || channels > 2 || sample_rate_hz == 0 {
            return Err(HalError::InvalidParam);
        }
        if samples.is_empty() {
            return Ok(());
        }
        if self.ring_bytes == 0 || self.pcm_dma.is_none() {
            return Err(HalError::NotInitialized);
        }

        let stereo_48k = normalize_to_48k_stereo(samples, sample_rate_hz, channels);
        let mut cursor = self.start_stream_async(&stereo_48k)?;
        let mut tail_bytes = (stereo_48k.len() * 2).min(self.ring_bytes);
        let mut stall_polls = 0usize;

        while self.stream_running {
            let before_lpib = self.last_lpib;
            let (fed, still_playing) =
                self.poll_stream_async(&stereo_48k[cursor..], &mut tail_bytes);
            cursor += fed;
            if !still_playing {
                break;
            }
            if self.last_lpib != before_lpib {
                stall_polls = 0;
            } else {
                stall_polls += 1;
                if stall_polls >= SYNC_PLAY_STALL_LIMIT {
                    self.stop_stream();
                    break;
                }
            }
            io::delay_us(50);
            io::cpu_pause();
        }
        Ok(())
    }

    fn play_tone(&mut self, freq_hz: u32, duration_ms: u32) -> Result<(), HalError> {
        if duration_ms == 0 || freq_hz == 0 {
            return Ok(());
        }
        let pcm = synth::synthesize_tone(freq_hz, duration_ms);
        self.play_pcm_i16(&pcm, SAMPLE_RATE_HZ, synth::CHANNELS)
    }

    fn set_volume(&mut self, percent: u8) -> Result<(), HalError> {
        self.volume_percent = percent.min(100);
        self.apply_codec_volume()
    }

    fn set_muted(&mut self, muted: bool) -> Result<(), HalError> {
        self.muted = muted;
        self.apply_codec_volume()
    }
}
