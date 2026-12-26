//! Native PCIe GPU Hardware Discovery, Architecture Classification, Telemetry Decoders,
//! and unified [`GpuManager`] orchestration.
//!
//! Covers:
//! - **NVIDIA (`0x10DE`)**: GTX 600 / Kepler (`0x0FC0..=0x11FF`) through Maxwell, Pascal, Volta,
//!   Turing, Ampere, Ada Lovelace, and Blackwell (RTX 50), plus BAR0 `NV_PMC_BOOT_0` (`0x000000`)
//!   architecture decoder and BAR1 VRAM aperture telemetry.
//! - **AMD Radeon (`0x1002`)**: HD 7000 / GCN 1 (Tahiti/Pitcairn/Cape Verde) through GCN 2–5
//!   (Rx 200/300/400/500/Vega) and RDNA 1–4 (RX 5000/6000/7000/9000), plus BAR0/BAR2 aperture
//!   and `MM_CONFIG_MEMSIZE` (`0x5428`) VRAM telemetry decoder.
//! - **Intel (`0x8086`)**: HD Graphics 2000/3000 (Sandy Bridge `0x0102..=0x0126`) through
//!   HD 4000–630, UHD, Iris Xe, Arc Alchemist, and Arc Battlemage, plus BAR0/BAR2 & GGC telemetry.
//! - **Virtual / Paravirtual**: VMware SVGA II (`15AD:0405`), Bochs/QEMU BGA (`1234:1111`),
//!   VirtualBox BGA (`80EE:BEEF`), and VirtIO GPU (`1AF4:1050`).

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use astralis_abi::{
    BootInfo, DirtyRect, DisplayAdapter, DisplayMode, FramebufferInfo, GpuDeviceInfo, HalError,
};
use drivers_platform::pci::{PciBar, PciBarKind, PciDevice};

use crate::bochs_bga::{
    is_bochs_bga_pci, BochsBgaDisplay, BOCHS_BGA_DEVICE_ID, BOCHS_VENDOR_ID, VBOX_BGA_DEVICE_ID,
    VBOX_VENDOR_ID,
};
use crate::gop_vbe::GopVbeDisplay;
use crate::vmware_svga::{VmwareSvgaDisplay, VMWARE_SVGA2_DEVICE_ID, VMWARE_VENDOR_ID};

// ============================================================================
// PCI Vendor / Class Constants & MMIO Telemetry Offsets
// ============================================================================

/// PCI Base Class Code for Display Controllers (VGA `0x00`, XGA `0x01`, 3D `0x02`, Other `0x80`).
pub const PCI_CLASS_DISPLAY: u8 = 0x03;

pub const PCI_VENDOR_NVIDIA: u16 = 0x10DE;
pub const PCI_VENDOR_AMD: u16 = 0x1002;
pub const PCI_VENDOR_INTEL: u16 = 0x8086;
pub const PCI_VENDOR_VIRTIO: u16 = 0x1AF4;
pub const PCI_DEVICE_VIRTIO_GPU: u16 = 0x1050;

/// NVIDIA BAR0 `NV_PMC_BOOT_0` register offset (`0x000000`): silicon chipset & stepping ID.
pub const NV_PMC_BOOT_0_OFFSET: u64 = 0x0000_0000;
/// NVIDIA BAR0 `NV_PMC_BOOT_42` register offset (`0x000A00`): extended architecture ID (Ampere+).
pub const NV_PMC_BOOT_42_OFFSET: u64 = 0x0000_0A00;

/// AMD Radeon MMIO `MM_CONFIG_MEMSIZE` byte offset (`0x5428`, dword `0x150A`): VRAM size in MiB.
pub const AMD_MM_CONFIG_MEMSIZE_OFFSET: u64 = 0x0000_5428;

/// Maximum plausible single-GPU VRAM reported by `MM_CONFIG_MEMSIZE` (256 GiB = 262,144 MiB).
const MAX_PLAUSIBLE_VRAM_MIB: u32 = 262_144;

// ============================================================================
// Vendor Architecture Enums
// ============================================================================

/// NVIDIA GPU microarchitecture generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvidiaArch {
    Legacy,
    Kepler,
    Maxwell,
    Pascal,
    Volta,
    Turing,
    Ampere,
    AdaLovelace,
    Blackwell,
    Unknown,
}

impl NvidiaArch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "Legacy (Pre-Kepler)",
            Self::Kepler => "Kepler (GTX 600/700)",
            Self::Maxwell => "Maxwell (GTX 750/900)",
            Self::Pascal => "Pascal (GTX 10)",
            Self::Volta => "Volta",
            Self::Turing => "Turing (GTX 16 / RTX 20)",
            Self::Ampere => "Ampere (RTX 30)",
            Self::AdaLovelace => "Ada Lovelace (RTX 40)",
            Self::Blackwell => "Blackwell (RTX 50)",
            Self::Unknown => "NVIDIA PCIe GPU",
        }
    }

    /// Returns `true` if this GPU meets Astralis's GTX 600 / Kepler baseline or newer.
    pub const fn meets_baseline(self) -> bool {
        matches!(
            self,
            Self::Kepler
                | Self::Maxwell
                | Self::Pascal
                | Self::Volta
                | Self::Turing
                | Self::Ampere
                | Self::AdaLovelace
                | Self::Blackwell
        )
    }
}

/// AMD Radeon GPU microarchitecture generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AmdArch {
    Legacy,
    Gcn1,
    Gcn2,
    Gcn3,
    Gcn4,
    Gcn5,
    Rdna1,
    Rdna2,
    Rdna3,
    Rdna4,
    Unknown,
}

impl AmdArch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "TeraScale (Legacy)",
            Self::Gcn1 => "GCN 1.0 (HD 7000 / Southern Islands)",
            Self::Gcn2 => "GCN 2.0 (Rx 200/300 / Sea Islands)",
            Self::Gcn3 => "GCN 3.0 (Rx 300/Fury / Volcanic Islands)",
            Self::Gcn4 => "GCN 4.0 (RX 400/500 / Polaris)",
            Self::Gcn5 => "GCN 5.0 (RX Vega)",
            Self::Rdna1 => "RDNA 1 (RX 5000)",
            Self::Rdna2 => "RDNA 2 (RX 6000)",
            Self::Rdna3 => "RDNA 3 (RX 7000)",
            Self::Rdna4 => "RDNA 4 (RX 9000)",
            Self::Unknown => "AMD Radeon PCIe GPU",
        }
    }

    /// Returns `true` if this GPU meets Astralis's HD 7000 / GCN 1 baseline or newer.
    pub const fn meets_baseline(self) -> bool {
        matches!(
            self,
            Self::Gcn1
                | Self::Gcn2
                | Self::Gcn3
                | Self::Gcn4
                | Self::Gcn5
                | Self::Rdna1
                | Self::Rdna2
                | Self::Rdna3
                | Self::Rdna4
        )
    }
}

/// Intel integrated and discrete Arc GPU microarchitecture generation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IntelGpuArch {
    Legacy,
    SandyBridge,
    IvyBridge,
    Haswell,
    Broadwell,
    Skylake,
    KabyCoffeeLake,
    IceLake,
    IrisXe,
    ArcAlchemist,
    ArcBattlemage,
    Unknown,
}

impl IntelGpuArch {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Legacy => "Intel Legacy Graphics",
            Self::SandyBridge => "Gen6 Sandy Bridge (HD 2000/3000)",
            Self::IvyBridge => "Gen7 Ivy Bridge (HD 2500/4000)",
            Self::Haswell => "Gen7.5 Haswell (HD 4200-5200)",
            Self::Broadwell => "Gen8 Broadwell (HD 5300-6200)",
            Self::Skylake => "Gen9 Skylake (HD 510-580)",
            Self::KabyCoffeeLake => "Gen9.5 Kaby/Coffee Lake (HD/UHD 610-630)",
            Self::IceLake => "Gen11 Ice Lake (Iris Plus / UHD)",
            Self::IrisXe => "Gen12 Xe-LP (UHD 730-770 / Iris Xe)",
            Self::ArcAlchemist => "Xe-HPG Arc Alchemist",
            Self::ArcBattlemage => "Xe2-HPG Arc Battlemage",
            Self::Unknown => "Intel Graphics",
        }
    }

    /// Returns `true` if this GPU meets Astralis's Sandy Bridge (HD 2000/3000) baseline or newer.
    pub const fn meets_baseline(self) -> bool {
        matches!(
            self,
            Self::SandyBridge
                | Self::IvyBridge
                | Self::Haswell
                | Self::Broadwell
                | Self::Skylake
                | Self::KabyCoffeeLake
                | Self::IceLake
                | Self::IrisXe
                | Self::ArcAlchemist
                | Self::ArcBattlemage
        )
    }
}

/// Unified vendor-agnostic GPU classification result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GpuClassification {
    pub vendor_name: &'static str,
    pub model_name: String,
    pub architecture: String,
    pub driver_hint: &'static str,
    pub meets_baseline: bool,
}

// ============================================================================
// NVIDIA Classifier & BAR0 `NV_PMC_BOOT_0` Decoder
// ============================================================================

/// Decoded NVIDIA BAR0 `NV_PMC_BOOT_0` (`0x000000`) silicon identification telemetry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NvidiaBoot0Info {
    pub raw: u32,
    /// 9-bit chipset identifier (`(boot0 >> 20) & 0x1FF`, e.g. `0x0E4` = GK104, `0x192` = AD102).
    pub chipset: u16,
    /// Architecture family (`(boot0 >> 24) & 0x1F`).
    pub arch_family: u8,
    /// Implementation code within architecture (`(boot0 >> 20) & 0x0F`).
    pub impl_id: u8,
    /// Silicon major stepping (`(boot0 >> 4) & 0x0F`).
    pub rev_major: u8,
    /// Silicon minor stepping (`boot0 & 0x0F`).
    pub rev_minor: u8,
    pub architecture: NvidiaArch,
    pub chip_code: &'static str,
}

const fn classify_nvidia_chipset(chipset: u16) -> (NvidiaArch, &'static str) {
    match chipset {
        0x0E4 => (NvidiaArch::Kepler, "GK104"),
        0x0E6 => (NvidiaArch::Kepler, "GK106"),
        0x0E7 => (NvidiaArch::Kepler, "GK107"),
        0x0F0 | 0x0F1 => (NvidiaArch::Kepler, "GK110"),
        0x106 | 0x108 => (NvidiaArch::Kepler, "GK208"),
        0x0E0..=0x10F => (NvidiaArch::Kepler, "GK1xx/GK2xx"),

        0x117 => (NvidiaArch::Maxwell, "GM107"),
        0x118 => (NvidiaArch::Maxwell, "GM108"),
        0x120 => (NvidiaArch::Maxwell, "GM200"),
        0x124 => (NvidiaArch::Maxwell, "GM204"),
        0x126 => (NvidiaArch::Maxwell, "GM206"),
        0x110..=0x12F => (NvidiaArch::Maxwell, "GMxxx"),

        0x130 => (NvidiaArch::Pascal, "GP100"),
        0x132 => (NvidiaArch::Pascal, "GP102"),
        0x134 => (NvidiaArch::Pascal, "GP104"),
        0x136 => (NvidiaArch::Pascal, "GP106"),
        0x137 => (NvidiaArch::Pascal, "GP107"),
        0x138 => (NvidiaArch::Pascal, "GP108"),
        0x130..=0x13F => (NvidiaArch::Pascal, "GP1xx"),

        0x140..=0x14F => (NvidiaArch::Volta, "GV100"),

        0x162 => (NvidiaArch::Turing, "TU102"),
        0x164 => (NvidiaArch::Turing, "TU104"),
        0x166 => (NvidiaArch::Turing, "TU106"),
        0x167 => (NvidiaArch::Turing, "TU117"),
        0x168 => (NvidiaArch::Turing, "TU116"),
        0x160..=0x16F => (NvidiaArch::Turing, "TU1xx"),

        0x170 => (NvidiaArch::Ampere, "GA100"),
        0x172 => (NvidiaArch::Ampere, "GA102"),
        0x173 => (NvidiaArch::Ampere, "GA103"),
        0x174 => (NvidiaArch::Ampere, "GA104"),
        0x176 => (NvidiaArch::Ampere, "GA106"),
        0x177 => (NvidiaArch::Ampere, "GA107"),
        0x170..=0x17F => (NvidiaArch::Ampere, "GA1xx"),

        0x192 => (NvidiaArch::AdaLovelace, "AD102"),
        0x193 => (NvidiaArch::AdaLovelace, "AD103"),
        0x194 => (NvidiaArch::AdaLovelace, "AD104"),
        0x196 => (NvidiaArch::AdaLovelace, "AD106"),
        0x197 => (NvidiaArch::AdaLovelace, "AD107"),
        0x190..=0x19F => (NvidiaArch::AdaLovelace, "AD1xx"),

        0x1B0 => (NvidiaArch::Blackwell, "GB100"),
        0x1B2 => (NvidiaArch::Blackwell, "GB202"),
        0x1B3 => (NvidiaArch::Blackwell, "GB203"),
        0x1B5 => (NvidiaArch::Blackwell, "GB205"),
        0x1B6 => (NvidiaArch::Blackwell, "GB206"),
        0x1B7 => (NvidiaArch::Blackwell, "GB207"),
        0x1B0..=0x1BF => (NvidiaArch::Blackwell, "GB2xx"),

        0x0C0..=0x0DF => (NvidiaArch::Legacy, "GF1xx (Fermi)"),
        0x050..=0x0BF => (NvidiaArch::Legacy, "G8x/GT2xx (Tesla)"),
        _ => (NvidiaArch::Unknown, "Unknown"),
    }
}

/// Decodes NVIDIA's BAR0 `NV_PMC_BOOT_0` (`0x000000`) register into architecture & chip code.
///
/// Rejects invalid bus reads (`0x0000_0000` and `0xFFFF_FFFF`).
pub fn decode_nv_pmc_boot0(boot0: u32) -> Option<NvidiaBoot0Info> {
    if boot0 == 0 || boot0 == 0xFFFF_FFFF {
        return None;
    }

    let chipset = ((boot0 >> 20) & 0x1FF) as u16;
    let arch_family = ((boot0 >> 24) & 0x1F) as u8;
    let impl_id = ((boot0 >> 20) & 0x0F) as u8;
    let rev_major = ((boot0 >> 4) & 0x0F) as u8;
    let rev_minor = (boot0 & 0x0F) as u8;
    let (architecture, chip_code) = classify_nvidia_chipset(chipset);

    Some(NvidiaBoot0Info {
        raw: boot0,
        chipset,
        arch_family,
        impl_id,
        rev_major,
        rev_minor,
        architecture,
        chip_code,
    })
}

/// Decodes NVIDIA's BAR0 `NV_PMC_BOOT_42` (`0x000A00`) extended architecture register used on
/// Ampere, Ada Lovelace, and Blackwell GPUs where `NV_PMC_BOOT_0` may report chipset `0`.
pub fn decode_nv_pmc_boot42(boot42: u32) -> Option<NvidiaBoot0Info> {
    if boot42 == 0 || boot42 == 0xFFFF_FFFF {
        return None;
    }

    let chipset = ((boot42 >> 20) & 0x1FF) as u16;
    let arch_family = ((boot42 >> 24) & 0x1F) as u8;
    let impl_id = ((boot42 >> 20) & 0x0F) as u8;
    let rev_major = ((boot42 >> 16) & 0x0F) as u8;
    let rev_minor = ((boot42 >> 12) & 0x0F) as u8;
    let (architecture, chip_code) = classify_nvidia_chipset(chipset);

    Some(NvidiaBoot0Info {
        raw: boot42,
        chipset,
        arch_family,
        impl_id,
        rev_major,
        rev_minor,
        architecture,
        chip_code,
    })
}

/// Classifies an NVIDIA PCI Device ID (`0x10DE:device_id`) into its [`NvidiaArch`] generation.
pub const fn classify_nvidia_arch(device_id: u16) -> NvidiaArch {
    match device_id {
        // Kepler: GTX 600 / GTX 700 (GK107, GK110, GK104, GK106, GK208)
        0x0FC0..=0x11FF | 0x1280..=0x12BF => NvidiaArch::Kepler,
        // Maxwell: GTX 750/750 Ti (GM107/108), GTX 900 (GM200/204/206)
        0x1340..=0x143F | 0x1610..=0x166F | 0x17C0..=0x17FF => NvidiaArch::Maxwell,
        // Pascal: GTX 10-Series (GP100/102/104/106/107/108)
        0x15F0..=0x15FF | 0x1B00..=0x1D7F => NvidiaArch::Pascal,
        // Volta: GV100 (TITAN V / V100)
        0x1D80..=0x1DFF => NvidiaArch::Volta,
        // Turing: RTX 20-Series / GTX 16-Series (TU102/104/106/116/117)
        0x1E00..=0x1FFF | 0x2180..=0x21FF => NvidiaArch::Turing,
        // Ampere: RTX 30-Series (GA100/102/103/104/106/107)
        0x2080..=0x20FF | 0x2200..=0x22FF | 0x2400..=0x25FF => NvidiaArch::Ampere,
        // Ada Lovelace: RTX 40-Series (AD102/103/104/106/107)
        0x2680..=0x28FF => NvidiaArch::AdaLovelace,
        // Blackwell: RTX 50-Series (GB100/202/203/205/206/207)
        0x2900..=0x29FF | 0x2B00..=0x2FFF => NvidiaArch::Blackwell,
        // Pre-Kepler Fermi/Tesla
        0x0190..=0x0FBF => NvidiaArch::Legacy,
        _ => NvidiaArch::Unknown,
    }
}

/// Returns the human-readable NVIDIA GeForce/RTX model name for `device_id`.
pub fn nvidia_model_name(device_id: u16) -> String {
    let exact: Option<&'static str> = match device_id {
        // Kepler (GTX 600 / 700)
        0x0FC1 => Some("NVIDIA GeForce GT 640 (GK107)"),
        0x0FC6 => Some("NVIDIA GeForce GTX 650 (GK107)"),
        0x0FD1 | 0x0FD2 => Some("NVIDIA GeForce GT 650M/640M (GK107)"),
        0x0FD4 => Some("NVIDIA GeForce GTX 660M (GK107)"),
        0x1004 => Some("NVIDIA GeForce GTX 780 (GK110)"),
        0x1005 => Some("NVIDIA GeForce GTX TITAN (GK110)"),
        0x100A => Some("NVIDIA GeForce GTX 780 Ti (GK110B)"),
        0x100C => Some("NVIDIA GeForce GTX TITAN Black (GK110B)"),
        0x1180 => Some("NVIDIA GeForce GTX 680 (GK104)"),
        0x1183 => Some("NVIDIA GeForce GTX 660 Ti (GK104)"),
        0x1184 => Some("NVIDIA GeForce GTX 770 (GK104)"),
        0x1187 => Some("NVIDIA GeForce GTX 760 (GK104)"),
        0x1188 => Some("NVIDIA GeForce GTX 690 (GK104)"),
        0x1189 => Some("NVIDIA GeForce GTX 670 (GK104)"),
        0x11C0 => Some("NVIDIA GeForce GTX 660 (GK106)"),
        0x11C2 => Some("NVIDIA GeForce GTX 650 Ti Boost (GK106)"),
        0x11C6 => Some("NVIDIA GeForce GTX 650 Ti (GK106)"),
        0x1287 => Some("NVIDIA GeForce GT 730 (GK208)"),
        0x128B => Some("NVIDIA GeForce GT 710 (GK208)"),

        // Maxwell (GTX 750 / 900)
        0x1380 => Some("NVIDIA GeForce GTX 750 Ti (GM107)"),
        0x1381 => Some("NVIDIA GeForce GTX 750 (GM107)"),
        0x13C0 => Some("NVIDIA GeForce GTX 980 (GM204)"),
        0x13C2 => Some("NVIDIA GeForce GTX 970 (GM204)"),
        0x1401 => Some("NVIDIA GeForce GTX 960 (GM206)"),
        0x1402 => Some("NVIDIA GeForce GTX 950 (GM206)"),
        0x17C2 => Some("NVIDIA GeForce GTX TITAN X (GM200)"),
        0x17C8 => Some("NVIDIA GeForce GTX 980 Ti (GM200)"),

        // Pascal (GTX 10)
        0x1B00 => Some("NVIDIA TITAN X Pascal (GP102)"),
        0x1B02 => Some("NVIDIA TITAN Xp (GP102)"),
        0x1B06 => Some("NVIDIA GeForce GTX 1080 Ti (GP102)"),
        0x1B80 => Some("NVIDIA GeForce GTX 1080 (GP104)"),
        0x1B81 => Some("NVIDIA GeForce GTX 1070 (GP104)"),
        0x1B82 => Some("NVIDIA GeForce GTX 1070 Ti (GP104)"),
        0x1C02 | 0x1C03 => Some("NVIDIA GeForce GTX 1060 (GP106)"),
        0x1C81 => Some("NVIDIA GeForce GTX 1050 (GP107)"),
        0x1C82 => Some("NVIDIA GeForce GTX 1050 Ti (GP107)"),
        0x1D01 => Some("NVIDIA GeForce GT 1030 (GP108)"),

        // Volta
        0x1D81 => Some("NVIDIA TITAN V (GV100)"),

        // Turing (GTX 16 / RTX 20)
        0x1E04 | 0x1E07 => Some("NVIDIA GeForce RTX 2080 Ti (TU102)"),
        0x1E81 => Some("NVIDIA GeForce RTX 2080 SUPER (TU104)"),
        0x1E82 | 0x1E87 => Some("NVIDIA GeForce RTX 2080 (TU104)"),
        0x1E84 => Some("NVIDIA GeForce RTX 2070 SUPER (TU104)"),
        0x1F02 | 0x1F07 => Some("NVIDIA GeForce RTX 2070 (TU106)"),
        0x1F06 => Some("NVIDIA GeForce RTX 2060 SUPER (TU106)"),
        0x1F08 => Some("NVIDIA GeForce RTX 2060 (TU106)"),
        0x1F82 => Some("NVIDIA GeForce GTX 1650 (TU117)"),
        0x2182 => Some("NVIDIA GeForce GTX 1660 Ti (TU116)"),
        0x2184 => Some("NVIDIA GeForce GTX 1660 (TU116)"),
        0x21C4 => Some("NVIDIA GeForce GTX 1660 SUPER (TU116)"),

        // Ampere (RTX 30)
        0x2203 => Some("NVIDIA GeForce RTX 3090 Ti (GA102)"),
        0x2204 => Some("NVIDIA GeForce RTX 3090 (GA102)"),
        0x2206 | 0x2216 => Some("NVIDIA GeForce RTX 3080 (GA102)"),
        0x2208 => Some("NVIDIA GeForce RTX 3080 Ti (GA102)"),
        0x2482 => Some("NVIDIA GeForce RTX 3070 Ti (GA104)"),
        0x2484 | 0x2488 => Some("NVIDIA GeForce RTX 3070 (GA104)"),
        0x2486 | 0x2489 => Some("NVIDIA GeForce RTX 3060 Ti (GA104)"),
        0x2503 | 0x2504 => Some("NVIDIA GeForce RTX 3060 (GA106)"),
        0x2507 | 0x2582 => Some("NVIDIA GeForce RTX 3050 (GA106/107)"),

        // Ada Lovelace (RTX 40)
        0x2684 => Some("NVIDIA GeForce RTX 4090 (AD102)"),
        0x2685 => Some("NVIDIA GeForce RTX 4090 D (AD102)"),
        0x2702 => Some("NVIDIA GeForce RTX 4080 SUPER (AD103)"),
        0x2704 => Some("NVIDIA GeForce RTX 4080 (AD103)"),
        0x2705 => Some("NVIDIA GeForce RTX 4070 Ti SUPER (AD103)"),
        0x2782 => Some("NVIDIA GeForce RTX 4070 Ti (AD104)"),
        0x2783 => Some("NVIDIA GeForce RTX 4070 SUPER (AD104)"),
        0x2786 => Some("NVIDIA GeForce RTX 4070 (AD104)"),
        0x2803 | 0x2805 => Some("NVIDIA GeForce RTX 4060 Ti (AD106)"),
        0x2860 => Some("NVIDIA GeForce RTX 4070 Laptop GPU (AD106)"),
        0x2882 => Some("NVIDIA GeForce RTX 4060 (AD107)"),

        // Blackwell (RTX 50)
        0x2B85 => Some("NVIDIA GeForce RTX 5090 (GB202)"),
        0x2C02 => Some("NVIDIA GeForce RTX 5080 (GB203)"),
        0x2C05 => Some("NVIDIA GeForce RTX 5070 Ti (GB203)"),
        0x2F04 => Some("NVIDIA GeForce RTX 5070 (GB205)"),
        0x2D04 => Some("NVIDIA GeForce RTX 5060 Ti (GB206)"),
        0x2D05 => Some("NVIDIA GeForce RTX 5060 (GB206)"),
        _ => None,
    };

    if let Some(name) = exact {
        String::from(name)
    } else {
        let arch = classify_nvidia_arch(device_id);
        format!("NVIDIA GeForce {} [{:04X}]", arch.as_str(), device_id)
    }
}

// ============================================================================
// AMD Radeon Classifier & `MM_CONFIG_MEMSIZE` Telemetry Decoder
// ============================================================================

/// Decodes AMD's `MM_CONFIG_MEMSIZE` MMIO register (`0x5428`), which reports total GPU VRAM
/// capacity in MiB, into exact VRAM bytes.
///
/// Rejects invalid bus reads (`0`, `0xFFFF_FFFF`, or implausibly large values `> 256 GiB`).
pub const fn decode_amd_config_memsize(raw_reg: u32) -> Option<u64> {
    if raw_reg == 0 || raw_reg == 0xFFFF_FFFF || raw_reg > MAX_PLAUSIBLE_VRAM_MIB {
        return None;
    }
    Some((raw_reg as u64) * 1024 * 1024)
}

/// Classifies an AMD Radeon PCI Device ID (`0x1002:device_id`) into its [`AmdArch`] generation.
pub const fn classify_amd_arch(device_id: u16) -> AmdArch {
    match device_id {
        // GCN 1.0: HD 7000 Southern Islands (Tahiti, Pitcairn, Cape Verde, Oland, Hainan)
        0x6780..=0x679F | 0x6800..=0x683F | 0x6600..=0x663F | 0x6660..=0x666F => AmdArch::Gcn1,
        // GCN 2.0: Sea Islands (Hawaii R9 290/390, Bonaire R7 260X/360, Kaveri/Kabini)
        0x67A0..=0x67BF | 0x6640..=0x665F | 0x1304..=0x131F | 0x9830..=0x985F => AmdArch::Gcn2,
        // GCN 3.0: Volcanic Islands (Tonga R9 285/380, Fiji R9 Fury, Carrizo/Stoney)
        0x6920..=0x693F | 0x7300..=0x730F | 0x9870..=0x98E4 => AmdArch::Gcn3,
        // GCN 4.0: Polaris (Ellesmere RX 470/480/570/580/590, Baffin RX 460/560, Lexa RX 550)
        0x67C0..=0x67FF | 0x6980..=0x699F => AmdArch::Gcn4,
        // GCN 5.0: Vega (Vega 10, Vega 20 Radeon VII, Ryzen Vega APUs)
        0x6860..=0x687F
        | 0x66A0..=0x66AF
        | 0x15D8
        | 0x15DD
        | 0x1636
        | 0x1638
        | 0x164C => AmdArch::Gcn5,
        // RDNA 1: RX 5000 (Navi 10/12/14)
        0x7310..=0x731F | 0x7340..=0x734F | 0x7360..=0x736F => AmdArch::Rdna1,
        // RDNA 2: RX 6000 (Navi 21/22/23/24) & Ryzen 6000/7000 iGPU
        0x73A0..=0x73FF | 0x7420..=0x743F | 0x164D | 0x164E | 0x1681 => AmdArch::Rdna2,
        // RDNA 3: RX 7000 (Navi 31/32/33) & Ryzen 7040/8000/AI 300 iGPU
        0x7440..=0x749F | 0x15BF | 0x15C8 | 0x150E => AmdArch::Rdna3,
        // RDNA 4: RX 9000 (Navi 44/48)
        0x7550..=0x759F => AmdArch::Rdna4,
        // Pre-HD 7000 TeraScale (HD 5000/6000)
        0x6700..=0x677F | 0x6880..=0x68FF => AmdArch::Legacy,
        _ => AmdArch::Unknown,
    }
}

/// Returns the human-readable AMD Radeon model name for `device_id`.
pub fn amd_model_name(device_id: u16) -> String {
    let exact: Option<&'static str> = match device_id {
        // GCN 1.0 (HD 7000)
        0x6798 => Some("AMD Radeon HD 7970 / R9 280X (Tahiti)"),
        0x679A => Some("AMD Radeon HD 7950 / R9 280 (Tahiti)"),
        0x679E => Some("AMD Radeon HD 7870 XT (Tahiti LE)"),
        0x6810 => Some("AMD Radeon R9 270X / 370X (Pitcairn)"),
        0x6811 => Some("AMD Radeon R9 270 / R7 370 (Pitcairn)"),
        0x6818 => Some("AMD Radeon HD 7870 GHz Edition (Pitcairn)"),
        0x6819 => Some("AMD Radeon HD 7850 (Pitcairn)"),
        0x683D => Some("AMD Radeon HD 7770 GHz Edition (Cape Verde)"),
        0x683F => Some("AMD Radeon HD 7750 (Cape Verde)"),

        // GCN 2.0 (Rx 200/300)
        0x6658 => Some("AMD Radeon R7 260X (Bonaire)"),
        0x665F => Some("AMD Radeon R7 360 (Bonaire)"),
        0x67B0 => Some("AMD Radeon R9 290X / 390X (Hawaii)"),
        0x67B1 => Some("AMD Radeon R9 290 / 390 (Hawaii)"),

        // GCN 3.0 (Volcanic Islands)
        0x6938 => Some("AMD Radeon R9 380X (Tonga)"),
        0x6939 => Some("AMD Radeon R9 285 / 380 (Tonga)"),
        0x7300 => Some("AMD Radeon R9 Fury / Fury X / Nano (Fiji)"),

        // GCN 4.0 (Polaris RX 400/500)
        0x67DF => Some("AMD Radeon RX 470/480/570/580/590 (Polaris 10/20)"),
        0x67EF => Some("AMD Radeon RX 460/560 (Polaris 11)"),
        0x67FF => Some("AMD Radeon RX 560 (Polaris 21)"),
        0x699F => Some("AMD Radeon RX 550 (Polaris 12)"),

        // GCN 5.0 (Vega)
        0x687F => Some("AMD Radeon RX Vega 56 / Vega 64 (Vega 10)"),
        0x66AF => Some("AMD Radeon VII (Vega 20)"),

        // RDNA 1 (RX 5000)
        0x731F => Some("AMD Radeon RX 5600 XT / 5700 / 5700 XT (Navi 10)"),
        0x7340 => Some("AMD Radeon RX 5500 / 5500 XT (Navi 14)"),

        // RDNA 2 (RX 6000)
        0x73BF => Some("AMD Radeon RX 6800 / 6800 XT / 6900 XT (Navi 21)"),
        0x73DF => Some("AMD Radeon RX 6700 XT / 6750 XT (Navi 22)"),
        0x73FF => Some("AMD Radeon RX 6600 / 6600 XT / 6650 XT (Navi 23)"),
        0x743F => Some("AMD Radeon RX 6400 / 6500 XT (Navi 24)"),

        // RDNA 3 (RX 7000)
        0x744C => Some("AMD Radeon RX 7900 XT / 7900 XTX (Navi 31)"),
        0x747E => Some("AMD Radeon RX 7700 XT / 7800 XT (Navi 32)"),
        0x7480 => Some("AMD Radeon RX 7600 / 7600 XT (Navi 33)"),

        // RDNA 4 (RX 9000)
        0x7550 => Some("AMD Radeon RX 9070 / 9070 XT (Navi 48)"),
        0x7590 => Some("AMD Radeon RX 9060 XT (Navi 44)"),
        _ => None,
    };

    if let Some(name) = exact {
        String::from(name)
    } else {
        let arch = classify_amd_arch(device_id);
        format!("AMD Radeon {} [{:04X}]", arch.as_str(), device_id)
    }
}

// ============================================================================
// Intel Graphics Classifier (HD 2000/3000 -> UHD -> Iris Xe -> Arc Battlemage)
// ============================================================================

/// Classifies an Intel Display PCI Device ID (`0x8086:device_id`) into its [`IntelGpuArch`].
pub const fn classify_intel_arch(device_id: u16) -> IntelGpuArch {
    match device_id {
        // Gen6 Sandy Bridge (HD Graphics 2000/3000)
        0x0102 | 0x0106 | 0x010A | 0x0112 | 0x0116 | 0x0122 | 0x0126 => IntelGpuArch::SandyBridge,
        // Gen7 Ivy Bridge (HD Graphics 2500/4000)
        0x0152 | 0x0156 | 0x015A | 0x0162 | 0x0166 | 0x016A => IntelGpuArch::IvyBridge,
        // Gen7.5 Haswell (HD 4200/4400/4600/5000, Iris 5100/Pro 5200)
        0x0402..=0x042E | 0x0A02..=0x0A2E | 0x0D02..=0x0D2E => IntelGpuArch::Haswell,
        // Gen8 Broadwell (HD 5300/5500/5600/6000, Iris 6100)
        0x1602..=0x163E => IntelGpuArch::Broadwell,
        // Gen9 Skylake (HD 510/520/530/540/550)
        0x1902..=0x193D => IntelGpuArch::Skylake,
        // Gen9.5 Kaby Lake / Coffee Lake / Comet Lake / Gemini Lake (HD/UHD 610-630)
        0x5902..=0x593B
        | 0x3E90..=0x3EA9
        | 0x9B21..=0x9BCA
        | 0x87C0..=0x87CA
        | 0x3184..=0x3185 => IntelGpuArch::KabyCoffeeLake,
        // Gen11 Ice Lake / Elkhart / Jasper Lake
        0x8A50..=0x8A71 | 0x4541..=0x4571 | 0x4E51..=0x4E71 => IntelGpuArch::IceLake,
        // Gen12 Xe-LP: Tiger Lake / Rocket Lake / Alder Lake / Raptor Lake (UHD 730-770, Iris Xe)
        0x9A40..=0x9A7F
        | 0x4C80..=0x4C9A
        | 0x4680..=0x46D4
        | 0xA780..=0xA7AB
        | 0x4905..=0x4908 => IntelGpuArch::IrisXe,
        // Xe-HPG / Xe-LPG: Arc Alchemist (A310/A380/A580/A750/A770, Meteor Lake Arc)
        0x5690..=0x56C1 | 0x7D40..=0x7D67 | 0x7DD5 => IntelGpuArch::ArcAlchemist,
        // Xe2-HPG / Xe2-LPG: Arc Battlemage (B570/B580, Lunar Lake Arc 130V/140V)
        0xE202..=0xE216 | 0x6420..=0x64B0 => IntelGpuArch::ArcBattlemage,
        // Pre-Sandy Bridge (Ironlake / GMA)
        0x0042 | 0x0046 | 0x2A02..=0x2E42 => IntelGpuArch::Legacy,
        _ => IntelGpuArch::Unknown,
    }
}

/// Returns the human-readable Intel Graphics / Arc model name for `device_id`.
pub fn intel_model_name(device_id: u16) -> String {
    let exact: Option<&'static str> = match device_id {
        0x0102 | 0x0106 | 0x010A => Some("Intel HD Graphics 2000 (Sandy Bridge)"),
        0x0112 | 0x0116 | 0x0122 | 0x0126 => Some("Intel HD Graphics 3000 (Sandy Bridge)"),
        0x0152 | 0x0156 | 0x015A => Some("Intel HD Graphics 2500 (Ivy Bridge)"),
        0x0162 | 0x0166 | 0x016A => Some("Intel HD Graphics 4000 (Ivy Bridge)"),
        0x0412 => Some("Intel HD Graphics 4600 (Haswell)"),
        0x0A16 => Some("Intel HD Graphics 4400 (Haswell)"),
        0x1616 => Some("Intel HD Graphics 5500 (Broadwell)"),
        0x1912 => Some("Intel HD Graphics 530 (Skylake)"),
        0x1916 => Some("Intel HD Graphics 520 (Skylake)"),
        0x5912 => Some("Intel HD Graphics 630 (Kaby Lake)"),
        0x5916 => Some("Intel HD Graphics 620 (Kaby Lake)"),
        0x3E92 | 0x3E9B => Some("Intel UHD Graphics 630 (Coffee Lake)"),
        0x9BC5 | 0x9BC8 => Some("Intel UHD Graphics 630 (Comet Lake)"),
        0x8A52 => Some("Intel Iris Plus Graphics G7 (Ice Lake)"),
        0x9A49 => Some("Intel Iris Xe Graphics (Tiger Lake)"),
        0x4C8A => Some("Intel UHD Graphics 750 (Rocket Lake)"),
        0x4680 | 0xA780 => Some("Intel UHD Graphics 770 (Alder/Raptor Lake)"),
        0x4682 | 0xA782 => Some("Intel UHD Graphics 730 (Alder/Raptor Lake)"),
        0x56A0 => Some("Intel Arc A770 Graphics (Alchemist)"),
        0x56A1 => Some("Intel Arc A750 Graphics (Alchemist)"),
        0x56A2 => Some("Intel Arc A580 Graphics (Alchemist)"),
        0x56A5 => Some("Intel Arc A380 Graphics (Alchemist)"),
        0x56A6 => Some("Intel Arc A310 Graphics (Alchemist)"),
        0x7D55 => Some("Intel Arc Graphics (Meteor Lake)"),
        0xE20B => Some("Intel Arc B580 Graphics (Battlemage)"),
        0xE20C => Some("Intel Arc B570 Graphics (Battlemage)"),
        0x64A0 => Some("Intel Arc 140V Graphics (Lunar Lake)"),
        _ => None,
    };

    if let Some(name) = exact {
        String::from(name)
    } else {
        let arch = classify_intel_arch(device_id);
        format!("Intel {} [{:04X}]", arch.as_str(), device_id)
    }
}

/// Decodes Intel GMCH Graphics Control (`GGC`, PCI config offset `0x50`) pre-allocated stolen
/// memory size (bytes) for Gen6 Sandy Bridge through Gen9+.
pub const fn decode_intel_ggc_stolen_bytes(ggc: u16, gen9_plus: bool) -> u64 {
    if gen9_plus {
        let gms = ((ggc >> 8) & 0xFF) as u64;
        if gms <= 0x10 {
            gms * 32 * 1024 * 1024
        } else if gms >= 0xF0 && gms <= 0xFE {
            (gms - 0xEF) * 4 * 1024 * 1024
        } else {
            0
        }
    } else {
        let gms = ((ggc >> 3) & 0x1F) as u64;
        if gms <= 0x10 {
            gms * 32 * 1024 * 1024
        } else {
            0
        }
    }
}

// ============================================================================
// Unified Vendor Classifier & PCI GPU Inspection
// ============================================================================

/// Classifies any PCI display controller `(vendor_id, device_id)` across NVIDIA, AMD, Intel,
/// VMware, Bochs/QEMU, VirtualBox, and VirtIO.
pub fn classify_pci_gpu(vendor_id: u16, device_id: u16) -> GpuClassification {
    match vendor_id {
        PCI_VENDOR_NVIDIA => {
            let arch = classify_nvidia_arch(device_id);
            GpuClassification {
                vendor_name: "NVIDIA Corporation",
                model_name: nvidia_model_name(device_id),
                architecture: String::from(arch.as_str()),
                driver_hint: "nvidia-pcie",
                meets_baseline: arch.meets_baseline(),
            }
        }
        PCI_VENDOR_AMD => {
            let arch = classify_amd_arch(device_id);
            GpuClassification {
                vendor_name: "AMD / ATI",
                model_name: amd_model_name(device_id),
                architecture: String::from(arch.as_str()),
                driver_hint: "amd-radeon-pcie",
                meets_baseline: arch.meets_baseline(),
            }
        }
        PCI_VENDOR_INTEL => {
            let arch = classify_intel_arch(device_id);
            GpuClassification {
                vendor_name: "Intel Corporation",
                model_name: intel_model_name(device_id),
                architecture: String::from(arch.as_str()),
                driver_hint: "intel-graphics-pcie",
                meets_baseline: arch.meets_baseline(),
            }
        }
        VMWARE_VENDOR_ID if device_id == VMWARE_SVGA2_DEVICE_ID => GpuClassification {
            vendor_name: "VMware Inc.",
            model_name: String::from("VMware SVGA II 2D/FIFO Adapter"),
            architecture: String::from("SVGA II (2D FIFO)"),
            driver_hint: "vmware-svga2",
            meets_baseline: true,
        },
        BOCHS_VENDOR_ID if device_id == BOCHS_BGA_DEVICE_ID => GpuClassification {
            vendor_name: "QEMU / Bochs",
            model_name: String::from("Bochs/QEMU BGA Standard VGA Adapter"),
            architecture: String::from("VBE DISPI BGA"),
            driver_hint: "bochs-bga",
            meets_baseline: true,
        },
        VBOX_VENDOR_ID if device_id == VBOX_BGA_DEVICE_ID => GpuClassification {
            vendor_name: "Oracle VirtualBox",
            model_name: String::from("VirtualBox BGA Display Adapter"),
            architecture: String::from("VBE DISPI BGA"),
            driver_hint: "bochs-bga",
            meets_baseline: true,
        },
        PCI_VENDOR_VIRTIO if device_id == PCI_DEVICE_VIRTIO_GPU => GpuClassification {
            vendor_name: "Red Hat / VirtIO",
            model_name: String::from("VirtIO Paravirtual GPU"),
            architecture: String::from("VirtIO-GPU"),
            driver_hint: "virtio-gpu",
            meets_baseline: true,
        },
        _ => GpuClassification {
            vendor_name: drivers_platform::pci::vendor_name(vendor_id),
            model_name: format!(
                "{} Display Adapter [{:04X}:{:04X}]",
                drivers_platform::pci::vendor_name(vendor_id),
                vendor_id,
                device_id
            ),
            architecture: String::from("Generic PCIe Display"),
            driver_hint: "astralis-gop",
            meets_baseline: true,
        },
    }
}

/// Safely probes an MMIO telemetry dword on bare-metal `x86_64-unknown-none`.
///
/// On host tests (`target_os != "none"`), returns `None` so synthetic physical BAR addresses
/// are never dereferenced.
#[cfg(all(target_arch = "x86_64", target_os = "none"))]
fn safe_read_bar_mmio_u32(bar_phys: u64, bar_size: u64, offset: u64, hhdm_offset: u64) -> Option<u32> {
    if bar_phys == 0 || (bar_size != 0 && offset.saturating_add(4) > bar_size) {
        return None;
    }
    let page_phys = (bar_phys.wrapping_add(offset)) & !0xFFF;
    let page_off = (bar_phys.wrapping_add(offset)) & 0xFFF;
    let page_virt = crate::io::map_mmio_uc_or_fallback(page_phys, 4096, hhdm_offset);
    let val = unsafe { crate::io::mmio_read_u32(page_virt.wrapping_add(page_off)) };
    if val == 0 || val == 0xFFFF_FFFF {
        None
    } else {
        Some(val)
    }
}

#[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
fn safe_read_bar_mmio_u32(
    _bar_phys: u64,
    _bar_size: u64,
    _offset: u64,
    _hhdm_offset: u64,
) -> Option<u32> {
    None
}

/// Inspects a single PCI display device (`class_code == 0x03`), decoding BAR apertures and
/// vendor telemetry (`NV_PMC_BOOT_0` on NVIDIA, `MM_CONFIG_MEMSIZE` on AMD, `GMADR`/`GGC` on Intel).
pub fn inspect_pci_gpu(dev: &PciDevice, hhdm_offset: u64) -> GpuDeviceInfo {
    let class = classify_pci_gpu(dev.vendor_id, dev.device_id);
    let bars = dev.all_bars();

    let bar_at = |idx: u8| -> Option<PciBar> { bars.iter().copied().find(|b| b.index == idx) };

    let mut bar0_phys = bar_at(0).map(|b| b.address).unwrap_or(0);
    let mut vram_phys = 0u64;
    let mut vram_bytes = 0u64;
    let mut architecture = class.architecture;

    match dev.vendor_id {
        PCI_VENDOR_NVIDIA => {
            // NVIDIA layout: BAR0 = 16 MiB MMIO registers, BAR1 = 64-bit prefetchable VRAM aperture.
            if let Some(b0) = bar_at(0).filter(|b| b.kind == PciBarKind::Memory) {
                bar0_phys = b0.address;
                let boot_info = safe_read_bar_mmio_u32(
                    b0.address,
                    b0.size,
                    NV_PMC_BOOT_0_OFFSET,
                    hhdm_offset,
                )
                .and_then(decode_nv_pmc_boot0)
                .filter(|b| b.architecture != NvidiaArch::Unknown)
                .or_else(|| {
                    safe_read_bar_mmio_u32(
                        b0.address,
                        b0.size,
                        NV_PMC_BOOT_42_OFFSET,
                        hhdm_offset,
                    )
                    .and_then(decode_nv_pmc_boot42)
                    .filter(|b| b.architecture != NvidiaArch::Unknown)
                });
                if let Some(boot) = boot_info {
                    architecture = format!(
                        "{} ({} rev {}.{})",
                        boot.architecture.as_str(),
                        boot.chip_code,
                        boot.rev_major,
                        boot.rev_minor
                    );
                }
            }
            if let Some(b1) = bar_at(1)
                .filter(|b| b.kind == PciBarKind::Memory)
                .or_else(|| bars.iter().copied().find(|b| b.kind == PciBarKind::Memory && b.prefetchable))
            {
                vram_phys = b1.address;
                vram_bytes = b1.size;
            }
        }

        PCI_VENDOR_AMD => {
            // AMD Radeon layout: BAR0 = prefetchable VRAM LFB, BAR2 = Doorbell (or GCN1 MMIO),
            // BAR5 = Register MMIO (GCN2+/RDNA).
            if let Some(b0) = bar_at(0).filter(|b| b.kind == PciBarKind::Memory) {
                bar0_phys = b0.address;
                vram_phys = b0.address;
                vram_bytes = b0.size;
            }
            // Locate non-prefetchable MMIO BAR (prefer BAR5 on GCN2+/RDNA, fallback BAR2 on GCN1).
            let mmio_bar = bar_at(5)
                .filter(|b| b.kind == PciBarKind::Memory && !b.prefetchable)
                .or_else(|| {
                    bar_at(2).filter(|b| b.kind == PciBarKind::Memory && !b.prefetchable)
                });
            if let Some(mmio) = mmio_bar {
                if let Some(raw_mem) = safe_read_bar_mmio_u32(
                    mmio.address,
                    mmio.size,
                    AMD_MM_CONFIG_MEMSIZE_OFFSET,
                    hhdm_offset,
                ) {
                    if let Some(reported_vram) = decode_amd_config_memsize(raw_mem) {
                        vram_bytes = reported_vram.max(vram_bytes);
                    }
                }
            }
        }

        PCI_VENDOR_INTEL => {
            // Intel layout: BAR0 = GTTMMADR (MMIO), BAR2 = GMADR (prefetchable aperture).
            if let Some(b0) = bar_at(0).filter(|b| b.kind == PciBarKind::Memory) {
                bar0_phys = b0.address;
            }
            if let Some(b2) = bar_at(2)
                .filter(|b| b.kind == PciBarKind::Memory)
                .or_else(|| bars.iter().copied().find(|b| b.kind == PciBarKind::Memory && b.prefetchable))
            {
                vram_phys = b2.address;
                vram_bytes = b2.size;
            }
            let ggc = dev.read_u16(0x50);
            if ggc != 0xFFFF && ggc != 0 {
                let arch = classify_intel_arch(dev.device_id);
                let gen9_plus = !matches!(
                    arch,
                    IntelGpuArch::Legacy
                        | IntelGpuArch::SandyBridge
                        | IntelGpuArch::IvyBridge
                        | IntelGpuArch::Haswell
                        | IntelGpuArch::Broadwell
                );
                let stolen = decode_intel_ggc_stolen_bytes(ggc, gen9_plus);
                if stolen > 0 && vram_bytes == 0 {
                    vram_bytes = stolen;
                }
            }
        }

        VMWARE_VENDOR_ID if dev.device_id == VMWARE_SVGA2_DEVICE_ID => {
            if let Some(b1) = bar_at(1).filter(|b| b.kind == PciBarKind::Memory) {
                vram_phys = b1.address;
                vram_bytes = b1.size;
            }
        }

        _ => {
            if let Some(fb_bar) = bars
                .iter()
                .copied()
                .find(|b| b.kind == PciBarKind::Memory && b.prefetchable)
                .or_else(|| bars.iter().copied().find(|b| b.kind == PciBarKind::Memory))
            {
                vram_phys = fb_bar.address;
                vram_bytes = fb_bar.size;
            }
        }
    }

    GpuDeviceInfo {
        vendor_id: dev.vendor_id,
        device_id: dev.device_id,
        vendor_name: String::from(class.vendor_name),
        model_name: class.model_name,
        architecture,
        driver_name: String::from(class.driver_hint),
        vram_bytes,
        bar0_phys,
        vram_phys,
        pat_wc_enabled: false,
        current_mode: DisplayMode::default(),
        hw_cursor_supported: false,
        dirty_rect_supported: false,
    }
}

// ============================================================================
// Unified GpuManager (Tiered Discovery & Active DisplayAdapter Orchestration)
// ============================================================================

/// Central Astralis GPU manager owning the active [`DisplayAdapter`] and complete
/// [`GpuDeviceInfo`] inventory for all discovered GPUs (for Device Manager & System Info).
pub struct GpuManager {
    active_adapter: Option<Box<dyn DisplayAdapter>>,
    devices: Vec<GpuDeviceInfo>,
    active_index: Option<usize>,
}

impl GpuManager {
    /// Discovers all PCIe/PCI GPUs, populates complete [`GpuDeviceInfo`] metadata for every
    /// detected display controller, and selects the best active [`DisplayAdapter`] using
    /// Astralis's tiered priority order:
    ///
    /// 1. **VMware SVGA II (`0x15AD:0x0405`)** — native 2D FIFO + dynamic modesetting + HW cursor.
    /// 2. **Bochs / QEMU BGA (`0x1234:0x1111` / `0x80EE:0xBEEF`)** — live resolution switching.
    /// 3. **UEFI GOP / Legacy BIOS VBE (`GopVbeDisplay`)** — universal PAT WC framebuffer
    ///    covering NVIDIA GTX 600–RTX 50, AMD HD 7000–RX 9000, Intel HD 2000–Arc Battlemage.
    pub fn probe_all(boot_info: &BootInfo, pci_devices: &[PciDevice], hhdm_offset: u64) -> Self {
        let preferred_w = if boot_info.framebuffer.width >= 640 {
            boot_info.framebuffer.width
        } else {
            1280
        };
        let preferred_h = if boot_info.framebuffer.height >= 480 {
            boot_info.framebuffer.height
        } else {
            800
        };

        // 1. Discover and classify ALL PCI display controllers (class 0x03).
        let mut pci_gpus: Vec<(&PciDevice, GpuDeviceInfo)> = Vec::new();
        for dev in pci_devices {
            if dev.class_code == PCI_CLASS_DISPLAY {
                let info = inspect_pci_gpu(dev, hhdm_offset);
                pci_gpus.push((dev, info));
            }
        }

        let mut devices: Vec<GpuDeviceInfo> = pci_gpus.iter().map(|(_, info)| info.clone()).collect();
        let mut active_adapter: Option<Box<dyn DisplayAdapter>> = None;
        let mut active_index: Option<usize> = None;

        // 2. Tier 1: VMware SVGA II (15AD:0405)
        for (idx, (dev, _)) in pci_gpus.iter().enumerate() {
            if dev.vendor_id == VMWARE_VENDOR_ID && dev.device_id == VMWARE_SVGA2_DEVICE_ID {
                if let Ok(svga) =
                    VmwareSvgaDisplay::probe_pci(dev, hhdm_offset, preferred_w, preferred_h)
                {
                    devices[idx] = svga.info();
                    active_adapter = Some(Box::new(svga));
                    active_index = Some(idx);
                    break;
                }
            }
        }

        // 3. Tier 2: Bochs / QEMU BGA (1234:1111) or VirtualBox BGA (80EE:BEEF)
        if active_adapter.is_none() {
            for (idx, (dev, _)) in pci_gpus.iter().enumerate() {
                if is_bochs_bga_pci(dev.vendor_id, dev.device_id) {
                    if let Ok(bga) =
                        BochsBgaDisplay::probe_pci(dev, hhdm_offset, preferred_w, preferred_h)
                    {
                        devices[idx] = bga.info();
                        active_adapter = Some(Box::new(bga));
                        active_index = Some(idx);
                        break;
                    }
                }
            }
        }

        // 4. Tier 3: Universal UEFI GOP / Legacy BIOS VBE Linear Framebuffer (+ PAT WC)
        if active_adapter.is_none() {
            if let Ok(mut gop) = GopVbeDisplay::from_boot_info(boot_info, hhdm_offset) {
                if let Some(primary_idx) = select_primary_pci_gpu(&devices) {
                    gop.attach_pci_metadata(&devices[primary_idx]);
                    let gop_info = gop.info();
                    devices[primary_idx].current_mode = gop_info.current_mode;
                    devices[primary_idx].pat_wc_enabled = gop_info.pat_wc_enabled;
                    devices[primary_idx].dirty_rect_supported = gop_info.dirty_rect_supported;
                    if devices[primary_idx].vram_phys == 0 {
                        devices[primary_idx].vram_phys = gop_info.vram_phys;
                    }
                    if devices[primary_idx].vram_bytes == 0 {
                        devices[primary_idx].vram_bytes = gop_info.vram_bytes;
                    }
                    devices[primary_idx].driver_name = format!(
                        "{} ({})",
                        gop_info.driver_name, devices[primary_idx].driver_name
                    );
                    active_index = Some(primary_idx);
                } else {
                    devices.push(gop.info());
                    active_index = Some(devices.len() - 1);
                }
                active_adapter = Some(Box::new(gop));
            }
        }

        Self {
            active_adapter,
            devices,
            active_index,
        }
    }

    /// Constructs a [`GpuManager`] directly around an explicit active [`DisplayAdapter`] and
    /// optional additional detected GPU descriptors (useful for testing or custom bring-up).
    pub fn from_adapter(
        adapter: Box<dyn DisplayAdapter>,
        mut extra_devices: Vec<GpuDeviceInfo>,
    ) -> Self {
        let mut devices = Vec::with_capacity(1 + extra_devices.len());
        devices.push(adapter.info());
        devices.append(&mut extra_devices);
        Self {
            active_adapter: Some(adapter),
            devices,
            active_index: Some(0),
        }
    }

    /// Returns `true` if a usable active display adapter is initialized.
    pub fn has_display(&self) -> bool {
        self.active_adapter.is_some()
    }

    /// Returns the index into [`Self::devices`] of the active display controller.
    pub const fn active_index(&self) -> Option<usize> {
        self.active_index
    }

    /// Returns a slice of all detected GPU devices (for Device Manager & System Info).
    pub fn devices(&self) -> &[GpuDeviceInfo] {
        &self.devices
    }

    /// Returns a cloned `Vec<GpuDeviceInfo>` ready to assign to `HardwareInventory::gpus`.
    pub fn devices_cloned(&self) -> Vec<GpuDeviceInfo> {
        self.devices.clone()
    }

    /// Returns a shared reference to the active [`DisplayAdapter`].
    pub fn active_adapter(&self) -> Option<&dyn DisplayAdapter> {
        self.active_adapter.as_deref()
    }

    /// Returns a mutable reference to the active [`DisplayAdapter`].
    pub fn active_adapter_mut(&mut self) -> Option<&mut (dyn DisplayAdapter + 'static)> {
        self.active_adapter.as_deref_mut()
    }

    /// Returns live [`GpuDeviceInfo`] for the active display adapter.
    pub fn active_info(&self) -> Option<GpuDeviceInfo> {
        if let Some(idx) = self.active_index {
            self.devices.get(idx).cloned()
        } else {
            self.active_adapter.as_ref().map(|a| a.info())
        }
    }

    /// Returns the active [`FramebufferInfo`].
    pub fn framebuffer_info(&self) -> Option<FramebufferInfo> {
        self.active_adapter.as_ref().map(|a| a.framebuffer_info())
    }

    /// Returns the active [`DisplayMode`].
    pub fn current_mode(&self) -> Option<DisplayMode> {
        self.active_adapter.as_ref().map(|a| a.current_mode())
    }

    /// Returns all supported [`DisplayMode`]s of the active adapter.
    pub fn supported_modes(&self) -> Vec<DisplayMode> {
        self.active_adapter
            .as_ref()
            .map(|a| a.supported_modes())
            .unwrap_or_default()
    }

    /// Changes display resolution on the active adapter and synchronizes inventory metadata.
    pub fn set_mode(&mut self, width: u32, height: u32) -> Result<DisplayMode, HalError> {
        let adapter = self
            .active_adapter
            .as_deref_mut()
            .ok_or(HalError::NoDevice)?;
        let mode = adapter.set_mode(width, height)?;
        if let Some(idx) = self.active_index {
            if let Some(dev) = self.devices.get_mut(idx) {
                dev.current_mode = mode;
            }
        }
        Ok(mode)
    }

    /// Presents a dirty rectangle through the active display adapter.
    pub fn present_rect(
        &mut self,
        rect: DirtyRect,
        pixels: &[u32],
        src_stride: usize,
    ) -> Result<(), HalError> {
        let adapter = self
            .active_adapter
            .as_deref_mut()
            .ok_or(HalError::NoDevice)?;
        adapter.present_rect(rect, pixels, src_stride)
    }

    /// Presents the full screen surface through the active display adapter.
    pub fn present_full(&mut self, pixels: &[u32], src_stride: usize) -> Result<(), HalError> {
        let adapter = self
            .active_adapter
            .as_deref_mut()
            .ok_or(HalError::NoDevice)?;
        adapter.present_full(pixels, src_stride)
    }

    /// Updates hardware cursor position and visibility on the active adapter.
    pub fn set_cursor_pos(&mut self, x: i32, y: i32, visible: bool) -> Result<(), HalError> {
        let adapter = self
            .active_adapter
            .as_deref_mut()
            .ok_or(HalError::NoDevice)?;
        adapter.set_cursor_pos(x, y, visible)
    }
}

/// Selects the best primary PCI GPU index for GOP/VBE attachment (preferring discrete
/// NVIDIA/AMD/Intel Arc over secondary adapters, otherwise index 0).
fn select_primary_pci_gpu(devices: &[GpuDeviceInfo]) -> Option<usize> {
    if devices.is_empty() {
        return None;
    }
    if let Some(idx) = devices
        .iter()
        .position(|d| matches!(d.vendor_id, PCI_VENDOR_NVIDIA | PCI_VENDOR_AMD))
    {
        return Some(idx);
    }
    if let Some(idx) = devices.iter().position(|d| d.vendor_id == PCI_VENDOR_INTEL) {
        return Some(idx);
    }
    Some(0)
}
