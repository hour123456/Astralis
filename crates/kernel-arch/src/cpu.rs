//! x86-64 CPUID topology & feature discovery, Sandy Bridge / AMD FX+ baseline verification,
//! SIMD/AVX/SMEP/NX/FSGSBASE activation, Page Attribute Table (PAT) Write-Combining setup,
//! safe thermal/frequency MSR telemetry, and low-level CPU intrinsics.

use alloc::string::String;
use astralis_abi::CpuInfo;
use core::fmt;

// ============================================================================
// Model-Specific Register (MSR) Addresses & Control Register Bits
// ============================================================================

/// Page Attribute Table MSR (`IA32_PAT`).
pub const IA32_PAT_MSR: u32 = 0x0000_0277;
/// Extended Feature Enable Register MSR (`IA32_EFER`).
pub const IA32_EFER_MSR: u32 = 0xC000_0080;
/// Current P-State / Performance Status MSR (`IA32_PERF_STATUS`).
pub const IA32_PERF_STATUS_MSR: u32 = 0x0000_0198;
/// Core Digital Thermal Sensor Status MSR (`IA32_THERM_STATUS`).
pub const IA32_THERM_STATUS_MSR: u32 = 0x0000_019C;
/// Intel TjMax Temperature Target MSR (`MSR_TEMPERATURE_TARGET`).
pub const MSR_TEMPERATURE_TARGET: u32 = 0x0000_01A2;

/// `CR0` bit masks.
pub const CR0_MP: u64 = 1 << 1;
pub const CR0_EM: u64 = 1 << 2;
pub const CR0_TS: u64 = 1 << 3;
pub const CR0_NE: u64 = 1 << 5;
pub const CR0_WP: u64 = 1 << 16;

/// `CR4` bit masks.
pub const CR4_PAE: u64 = 1 << 5;
pub const CR4_OSFXSR: u64 = 1 << 9;
pub const CR4_OSXMMEXCPT: u64 = 1 << 10;
pub const CR4_FSGSBASE: u64 = 1 << 16;
pub const CR4_OSXSAVE: u64 = 1 << 18;
pub const CR4_SMEP: u64 = 1 << 20;

/// `XCR0` extended state feature bits.
pub const XCR0_X87: u64 = 1 << 0;
pub const XCR0_SSE: u64 = 1 << 1;
pub const XCR0_AVX: u64 = 1 << 2;

/// `IA32_EFER` bit masks.
pub const EFER_SCE: u64 = 1 << 0;
pub const EFER_LME: u64 = 1 << 8;
pub const EFER_LMA: u64 = 1 << 10;
pub const EFER_NXE: u64 = 1 << 11;

/// `RFLAGS` interrupt enable bit.
pub const RFLAGS_IF: u64 = 1 << 9;

// ============================================================================
// Page Attribute Table (PAT) Memory Types & Encoding
// ============================================================================

/// Uncacheable (UC) PAT memory type.
pub const PAT_TYPE_UC: u8 = 0x00;
/// Write-Combining (WC) PAT memory type — ideal for linear GPU framebuffers / VRAM.
pub const PAT_TYPE_WC: u8 = 0x01;
/// Write-Through (WT) PAT memory type.
pub const PAT_TYPE_WT: u8 = 0x04;
/// Write-Protected (WP) PAT memory type.
pub const PAT_TYPE_WP: u8 = 0x05;
/// Write-Back (WB) PAT memory type — standard cacheable RAM.
pub const PAT_TYPE_WB: u8 = 0x06;
/// Uncached Minus (UC-) PAT memory type (overridable by MTRR).
pub const PAT_TYPE_UC_MINUS: u8 = 0x07;

/// Primary PAT index configured as Write-Combining (`PWT=1, PCD=0, PAT=0`).
///
/// Using index 1 lets both 4 KiB PTEs and 2 MiB huge-page PDEs select Write-Combining
/// uniformly via bit 3 (`PWT`) without needing distinct bit 7 vs bit 12 PAT encodings.
pub const PAT_INDEX_WC: u8 = 1;

/// Alternate PAT index also configured as Write-Combining (`PAT=1, PCD=0, PWT=0`).
///
/// Matches the standard Linux/x86-64 PAT index 4 convention so callers selecting either
/// index 1 (`PWT`) or index 4 (`PAT`) transparently get full-speed Write-Combining VRAM writes.
pub const PAT_INDEX_WC_ALT: u8 = 4;

/// Astralis OS 8-entry PAT table:
/// - PA0 (`000`): WB  (`0x06`) — normal RAM
/// - PA1 (`001`): WC  (`0x01`) — framebuffer / VRAM Write-Combining (`PWT`)
/// - PA2 (`010`): UC- (`0x07`) — uncached minus (`PCD`)
/// - PA3 (`011`): UC  (`0x00`) — MMIO uncacheable (`PCD | PWT`)
/// - PA4 (`100`): WC  (`0x01`) — framebuffer / VRAM Write-Combining (`PAT`)
/// - PA5 (`101`): WT  (`0x04`) — Write-Through (`PAT | PWT`)
/// - PA6 (`110`): WP  (`0x05`) — Write-Protected (`PAT | PCD`)
/// - PA7 (`111`): UC  (`0x00`) — Uncacheable (`PAT | PCD | PWT`)
pub const ASTRALIS_PAT_ENTRIES: [u8; 8] = [
    PAT_TYPE_WB,
    PAT_TYPE_WC,
    PAT_TYPE_UC_MINUS,
    PAT_TYPE_UC,
    PAT_TYPE_WC,
    PAT_TYPE_WT,
    PAT_TYPE_WP,
    PAT_TYPE_UC,
];

/// Pre-encoded 64-bit `IA32_PAT` MSR value for [`ASTRALIS_PAT_ENTRIES`].
pub const ASTRALIS_PAT_VALUE: u64 = encode_pat(ASTRALIS_PAT_ENTRIES);

/// Encodes 8 PAT memory type bytes (PA0..PA7) into the 64-bit `IA32_PAT` MSR representation.
pub const fn encode_pat(entries: [u8; 8]) -> u64 {
    ((entries[0] as u64) & 0x07)
        | (((entries[1] as u64) & 0x07) << 8)
        | (((entries[2] as u64) & 0x07) << 16)
        | (((entries[3] as u64) & 0x07) << 24)
        | (((entries[4] as u64) & 0x07) << 32)
        | (((entries[5] as u64) & 0x07) << 40)
        | (((entries[6] as u64) & 0x07) << 48)
        | (((entries[7] as u64) & 0x07) << 56)
}

/// Decodes a 64-bit `IA32_PAT` MSR value into its 8 individual memory-type slots (PA0..PA7).
pub const fn decode_pat(msr: u64) -> [u8; 8] {
    [
        (msr & 0xFF) as u8,
        ((msr >> 8) & 0xFF) as u8,
        ((msr >> 16) & 0xFF) as u8,
        ((msr >> 24) & 0xFF) as u8,
        ((msr >> 32) & 0xFF) as u8,
        ((msr >> 40) & 0xFF) as u8,
        ((msr >> 48) & 0xFF) as u8,
        ((msr >> 56) & 0xFF) as u8,
    ]
}

// ============================================================================
// Low-Level CPU Intrinsics
// ============================================================================

/// Raw output of a single x86-64 `CPUID` instruction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuidResult {
    pub eax: u32,
    pub ebx: u32,
    pub ecx: u32,
    pub edx: u32,
}

/// Executes `CPUID` with the given `leaf` (`EAX`) and `subleaf` (`ECX`).
#[inline]
pub fn cpuid(leaf: u32, subleaf: u32) -> CpuidResult {
    #[cfg(target_arch = "x86_64")]
    {
        let raw = core::arch::x86_64::__cpuid_count(leaf, subleaf);
        CpuidResult {
            eax: raw.eax,
            ebx: raw.ebx,
            ecx: raw.ecx,
            edx: raw.edx,
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (leaf, subleaf);
        CpuidResult::default()
    }
}

/// Reads a 64-bit Model-Specific Register (`RDMSR`).
///
/// # Safety
/// The caller must ensure `msr` is implemented on the active CPU/hypervisor; reading an
/// unsupported MSR raises `#GP(0)`.
#[inline]
pub unsafe fn rdmsr(msr: u32) -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        let low: u32;
        let high: u32;
        core::arch::asm!(
            "rdmsr",
            in("ecx") msr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
        ((high as u64) << 32) | (low as u64)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = msr;
        0
    }
}

/// Writes a 64-bit value to a Model-Specific Register (`WRMSR`).
///
/// # Safety
/// Writing an unsupported MSR or reserved bits raises `#GP(0)` or alters privileged CPU state.
#[inline]
pub unsafe fn wrmsr(msr: u32, value: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        let low = value as u32;
        let high = (value >> 32) as u32;
        core::arch::asm!(
            "wrmsr",
            in("ecx") msr,
            in("eax") low,
            in("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (msr, value);
    }
}

/// Reads the 64-bit Time-Stamp Counter (`RDTSC`).
#[inline]
pub fn rdtsc() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let low: u32;
        let high: u32;
        core::arch::asm!(
            "rdtsc",
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
        ((high as u64) << 32) | (low as u64)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Reads an Extended Control Register (`XGETBV`).
///
/// # Safety
/// Caller must ensure `CR4.OSXSAVE` is enabled before invoking `xgetbv`.
#[inline]
pub unsafe fn xgetbv(xcr: u32) -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        let low: u32;
        let high: u32;
        core::arch::asm!(
            "xgetbv",
            in("ecx") xcr,
            out("eax") low,
            out("edx") high,
            options(nomem, nostack, preserves_flags),
        );
        ((high as u64) << 32) | (low as u64)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = xcr;
        0
    }
}

/// Writes an Extended Control Register (`XSETBV`).
///
/// # Safety
/// Caller must ensure `CR4.OSXSAVE` is enabled and all requested bits in `value` are
/// supported by CPUID leaf `0x0D`.
#[inline]
pub unsafe fn xsetbv(xcr: u32, value: u64) {
    #[cfg(target_arch = "x86_64")]
    {
        let low = value as u32;
        let high = (value >> 32) as u32;
        core::arch::asm!(
            "xsetbv",
            in("ecx") xcr,
            in("eax") low,
            in("edx") high,
            options(nomem, nostack, preserves_flags),
        );
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        let _ = (xcr, value);
    }
}

/// Halts the current processor core until the next unmasked interrupt (`HLT`).
#[inline]
pub fn hlt() {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
    }
}

/// Disables maskable hardware interrupts on the current CPU (`CLI`).
#[inline]
pub fn cli() {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("cli", options(nomem, nostack));
    }
}

/// Enables maskable hardware interrupts on the current CPU (`STI`).
#[inline]
pub fn sti() {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        core::arch::asm!("sti", options(nomem, nostack));
    }
}

/// Emits an x86 `PAUSE` spin-wait hint to improve SMT power and memory-order performance.
#[inline]
pub fn pause() {
    core::hint::spin_loop();
}

/// Reads the current `RFLAGS` register.
#[inline]
pub fn read_rflags() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let flags: u64;
        core::arch::asm!(
            "pushfq",
            "pop {0}",
            out(reg) flags,
            options(nomem, preserves_flags),
        );
        flags
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Returns `true` if maskable hardware interrupts (`RFLAGS.IF`) are currently enabled.
#[inline]
pub fn interrupts_enabled() -> bool {
    (read_rflags() & RFLAGS_IF) != 0
}

/// Executes `f` with hardware interrupts disabled on the current CPU, restoring the
/// prior interrupt flag state afterward.
#[inline]
pub fn without_interrupts<F, R>(f: F) -> R
where
    F: FnOnce() -> R,
{
    let was_enabled = interrupts_enabled();
    if was_enabled {
        cli();
    }
    let result = f();
    if was_enabled {
        sti();
    }
    result
}

/// Reads control register `CR0`.
#[inline]
pub fn read_cr0() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let val: u64;
        core::arch::asm!("mov {}, cr0", out(reg) val, options(nomem, nostack, preserves_flags));
        val
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Writes control register `CR0`.
///
/// # Safety
/// Modifying `CR0` alters paging, protection, and FPU/SIMD execution state.
#[inline]
pub unsafe fn write_cr0(val: u64) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!("mov cr0, {}", in(reg) val, options(nomem, nostack, preserves_flags));
    #[cfg(not(target_arch = "x86_64"))]
    let _ = val;
}

/// Reads faulting virtual address register `CR2`.
#[inline]
pub fn read_cr2() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let val: u64;
        core::arch::asm!("mov {}, cr2", out(reg) val, options(nomem, nostack, preserves_flags));
        val
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Reads active PML4 physical base register `CR3`.
#[inline]
pub fn read_cr3() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let val: u64;
        core::arch::asm!("mov {}, cr3", out(reg) val, options(nomem, nostack, preserves_flags));
        val
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Writes `CR3` (switches address space or flushes non-global TLB entries).
///
/// # Safety
/// `val` must point to a valid 4 KiB-aligned PML4 table mapping the current code and stack.
#[inline]
pub unsafe fn write_cr3(val: u64) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!("mov cr3, {}", in(reg) val, options(nostack, preserves_flags));
    #[cfg(not(target_arch = "x86_64"))]
    let _ = val;
}

/// Reads control register `CR4`.
#[inline]
pub fn read_cr4() -> u64 {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let val: u64;
        core::arch::asm!("mov {}, cr4", out(reg) val, options(nomem, nostack, preserves_flags));
        val
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Writes control register `CR4`.
///
/// # Safety
/// Setting unsupported `CR4` bits causes `#GP(0)`.
#[inline]
pub unsafe fn write_cr4(val: u64) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!("mov cr4, {}", in(reg) val, options(nomem, nostack, preserves_flags));
    #[cfg(not(target_arch = "x86_64"))]
    let _ = val;
}

/// Invalidates the TLB entry for virtual address `addr` (`INVLPG`).
///
/// # Safety
/// Caller must ensure any subsequent memory accesses remain valid after TLB invalidation.
#[inline]
pub unsafe fn invlpg(addr: u64) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!("invlpg [{}]", in(reg) addr, options(nostack, preserves_flags));
    #[cfg(not(target_arch = "x86_64"))]
    let _ = addr;
}

// ============================================================================
// CPU Microarchitecture & Hypervisor Classification
// ============================================================================

/// Identified x86-64 hypervisor from CPUID leaf `0x4000_0000`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HypervisorKind {
    VMware,
    QemuTcg,
    Kvm,
    HyperV,
    VirtualBox,
    Xen,
    Bhyve,
    Other(String),
}

impl HypervisorKind {
    /// Parses a 12-byte CPUID leaf `0x4000_0000` hypervisor signature (`EBX || ECX || EDX`).
    pub fn from_signature(sig: &str) -> Self {
        let trimmed = sig.trim_end_matches('\0').trim();
        match trimmed {
            "VMwareVMware" => Self::VMware,
            "TCGTCGTCGTCG" => Self::QemuTcg,
            "KVMKVMKVM" => Self::Kvm,
            "Microsoft Hv" => Self::HyperV,
            "VBoxVBoxVBox" => Self::VirtualBox,
            "XenVMMXenVMM" => Self::Xen,
            "bhyve bhyve" => Self::Bhyve,
            other => Self::Other(String::from(other)),
        }
    }

    /// Human-readable hypervisor name for Device Manager and boot logs.
    pub fn display_name(&self) -> &str {
        match self {
            Self::VMware => "VMware",
            Self::QemuTcg => "QEMU TCG",
            Self::Kvm => "KVM / QEMU",
            Self::HyperV => "Microsoft Hyper-V",
            Self::VirtualBox => "VirtualBox",
            Self::Xen => "Xen",
            Self::Bhyve => "bhyve",
            Self::Other(name) => name.as_str(),
        }
    }
}

/// x86-64 processor microarchitecture classification targeting Intel Sandy Bridge (2011)
/// and AMD FX / Bulldozer (2011) and all newer generations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CpuMicroarch {
    // Intel generations
    IntelLegacy,
    IntelSandyBridge,
    IntelIvyBridge,
    IntelHaswell,
    IntelBroadwell,
    IntelSkylake,
    IntelKabyCoffeeLake,
    IntelCometLake,
    IntelIceLake,
    IntelTigerRocketLake,
    IntelAlderLake,
    IntelRaptorLake,
    IntelMeteorLake,
    IntelArrowLake,
    IntelLunarLake,
    IntelModern,
    // AMD generations
    AmdLegacy,
    AmdBulldozer,
    AmdPiledriver,
    AmdSteamroller,
    AmdExcavator,
    AmdJaguar,
    AmdZen1,
    AmdZenPlus,
    AmdZen2,
    AmdZen3,
    AmdZen4,
    AmdZen5,
    AmdModern,
    // Virtual / unrecognized
    VirtualQemu,
    Unknown,
}

impl CpuMicroarch {
    /// Human-readable microarchitecture name.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IntelLegacy => "Intel Pre-Sandy Bridge",
            Self::IntelSandyBridge => "Intel Sandy Bridge",
            Self::IntelIvyBridge => "Intel Ivy Bridge",
            Self::IntelHaswell => "Intel Haswell",
            Self::IntelBroadwell => "Intel Broadwell",
            Self::IntelSkylake => "Intel Skylake",
            Self::IntelKabyCoffeeLake => "Intel Kaby/Coffee Lake",
            Self::IntelCometLake => "Intel Comet Lake",
            Self::IntelIceLake => "Intel Ice Lake",
            Self::IntelTigerRocketLake => "Intel Tiger/Rocket Lake",
            Self::IntelAlderLake => "Intel Alder Lake",
            Self::IntelRaptorLake => "Intel Raptor Lake",
            Self::IntelMeteorLake => "Intel Meteor Lake",
            Self::IntelArrowLake => "Intel Arrow Lake",
            Self::IntelLunarLake => "Intel Lunar Lake",
            Self::IntelModern => "Intel Modern x86-64",
            Self::AmdLegacy => "AMD Pre-Bulldozer",
            Self::AmdBulldozer => "AMD Bulldozer (FX)",
            Self::AmdPiledriver => "AMD Piledriver (FX)",
            Self::AmdSteamroller => "AMD Steamroller",
            Self::AmdExcavator => "AMD Excavator",
            Self::AmdJaguar => "AMD Jaguar / Puma",
            Self::AmdZen1 => "AMD Zen",
            Self::AmdZenPlus => "AMD Zen+",
            Self::AmdZen2 => "AMD Zen 2",
            Self::AmdZen3 => "AMD Zen 3",
            Self::AmdZen4 => "AMD Zen 4",
            Self::AmdZen5 => "AMD Zen 5",
            Self::AmdModern => "AMD Modern x86-64",
            Self::VirtualQemu => "QEMU Virtual CPU",
            Self::Unknown => "Unknown x86-64",
        }
    }

    /// Returns `true` if this microarchitecture meets or exceeds Astralis OS's 2011+
    /// target baseline (Intel Sandy Bridge / AMD FX Bulldozer or virtualized CPU).
    pub const fn meets_baseline(self) -> bool {
        !matches!(self, Self::IntelLegacy | Self::AmdLegacy)
    }
}

impl fmt::Display for CpuMicroarch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Decodes x86-64 CPUID leaf 1 `EAX` signature into `(display_family, display_model, stepping)`.
pub const fn decode_family_model_stepping(eax: u32) -> (u16, u16, u8) {
    let stepping = (eax & 0x0F) as u8;
    let base_model = ((eax >> 4) & 0x0F) as u16;
    let base_family = ((eax >> 8) & 0x0F) as u16;
    let ext_model = ((eax >> 16) & 0x0F) as u16;
    let ext_family = ((eax >> 20) & 0xFF) as u16;

    let display_family = if base_family == 0x0F {
        base_family + ext_family
    } else {
        base_family
    };

    let display_model = if base_family == 0x06 || base_family == 0x0F {
        (ext_model << 4) | base_model
    } else {
        base_model
    };

    (display_family, display_model, stepping)
}

/// Classifies an x86-64 CPU microarchitecture from vendor, decoded display family/model,
/// brand string, and optional hypervisor.
pub fn classify_microarch(
    vendor: &str,
    family: u16,
    model: u16,
    brand: &str,
    hypervisor: Option<&HypervisorKind>,
) -> CpuMicroarch {
    if brand.contains("QEMU Virtual CPU") || matches!(hypervisor, Some(HypervisorKind::QemuTcg)) {
        if vendor == "GenuineIntel" && family == 6 && model >= 0x2A {
            // Explicit QEMU `-cpu SandyBridge` / `-cpu Skylake-Client` / etc.
        } else if vendor == "AuthenticAMD" && family >= 0x15 {
            // Explicit QEMU `-cpu EPYC` / `-cpu Opteron_G4` / etc.
        } else {
            return CpuMicroarch::VirtualQemu;
        }
    }

    match vendor {
        "GenuineIntel" => match family {
            6 => match model {
                0x2A | 0x2D => CpuMicroarch::IntelSandyBridge,
                0x3A | 0x3E => CpuMicroarch::IntelIvyBridge,
                0x3C | 0x3F | 0x45 | 0x46 => CpuMicroarch::IntelHaswell,
                0x3D | 0x47 | 0x4F | 0x56 => CpuMicroarch::IntelBroadwell,
                0x4E | 0x55 | 0x5E => CpuMicroarch::IntelSkylake,
                0x8E | 0x9E => CpuMicroarch::IntelKabyCoffeeLake,
                0xA5 | 0xA6 => CpuMicroarch::IntelCometLake,
                0x66 | 0x6A | 0x6C | 0x7D | 0x7E => CpuMicroarch::IntelIceLake,
                0x8C | 0x8D | 0xA7 => CpuMicroarch::IntelTigerRocketLake,
                0x97 | 0x9A | 0xBE => CpuMicroarch::IntelAlderLake,
                0xB7 | 0xBA | 0xBF => CpuMicroarch::IntelRaptorLake,
                0xAA | 0xAC | 0xB5 => CpuMicroarch::IntelMeteorLake,
                0xC5 | 0xC6 => CpuMicroarch::IntelArrowLake,
                0xBD => CpuMicroarch::IntelLunarLake,
                m if m < 0x2A => CpuMicroarch::IntelLegacy,
                _ => CpuMicroarch::IntelModern,
            },
            f if f >= 0x12 => CpuMicroarch::IntelModern,
            _ => CpuMicroarch::IntelLegacy,
        },
        "AuthenticAMD" => match family {
            0x15 => match model {
                0x00 | 0x01 => CpuMicroarch::AmdBulldozer,
                0x02 | 0x10..=0x1F => CpuMicroarch::AmdPiledriver,
                0x30..=0x3F => CpuMicroarch::AmdSteamroller,
                0x60..=0x7F => CpuMicroarch::AmdExcavator,
                _ => CpuMicroarch::AmdBulldozer,
            },
            0x16 => CpuMicroarch::AmdJaguar,
            0x17 => match model {
                0x01 | 0x11 | 0x20 => CpuMicroarch::AmdZen1,
                0x08 | 0x18 => CpuMicroarch::AmdZenPlus,
                0x30..=0x3F | 0x47 | 0x60..=0x7F | 0x90..=0x9F => CpuMicroarch::AmdZen2,
                _ => CpuMicroarch::AmdZen2,
            },
            0x19 => match model {
                0x00..=0x0F | 0x20..=0x5F => CpuMicroarch::AmdZen3,
                0x10..=0x1F | 0x60..=0xAF => CpuMicroarch::AmdZen4,
                _ => CpuMicroarch::AmdZen4,
            },
            0x1A => CpuMicroarch::AmdZen5,
            f if f > 0x1A => CpuMicroarch::AmdModern,
            _ => CpuMicroarch::AmdLegacy,
        },
        _ => CpuMicroarch::Unknown,
    }
}

// ============================================================================
// Feature Set & Extended CPU Detection
// ============================================================================

/// Detailed hardware feature flags queried from CPUID leaves `0x01`, `0x07`, and `0x8000_0001`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CpuFeatures {
    pub sse2: bool,
    pub sse3: bool,
    pub ssse3: bool,
    pub sse41: bool,
    pub sse42: bool,
    pub popcnt: bool,
    pub aes_ni: bool,
    pub xsave: bool,
    pub osxsave: bool,
    pub avx: bool,
    pub avx2: bool,
    pub fma: bool,
    pub pat: bool,
    pub apic: bool,
    pub x2apic: bool,
    pub nx: bool,
    pub smep: bool,
    pub fsgsbase: bool,
    pub invariant_tsc: bool,
    pub hypervisor_present: bool,
    pub digital_thermal_sensor: bool,
}

impl CpuFeatures {
    /// Returns `true` if the CPU advertises the full Sandy Bridge / AMD FX hardware baseline
    /// (`SSE2`, `SSE4.2`, `POPCNT`, `AES-NI`, `AVX`, `PAT`, `NX`).
    pub const fn meets_sandy_bridge_fx_baseline(&self) -> bool {
        self.sse2 && self.sse42 && self.popcnt && self.aes_ni && self.avx && self.pat && self.nx
    }
}

/// Complete detection report combining [`astralis_abi::CpuInfo`] with microarchitecture,
/// hypervisor identification, and granular feature flags.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CpuDetectionReport {
    pub info: CpuInfo,
    pub microarch: CpuMicroarch,
    pub hypervisor: Option<HypervisorKind>,
    pub features: CpuFeatures,
}

/// Summary of CPU acceleration features actively enabled in `CR0`/`CR4`/`XCR0`/`EFER`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EnabledCpuFeatures {
    pub sse_enabled: bool,
    pub xsave_enabled: bool,
    pub avx_enabled: bool,
    pub nx_enabled: bool,
    pub smep_enabled: bool,
    pub fsgsbase_enabled: bool,
    pub pat_wc_enabled: bool,
}

/// Formats 12-byte CPUID vendor string from `EBX`, `EDX`, `ECX` (standard x86 ordering).
pub fn decode_vendor_string(ebx: u32, edx: u32, ecx: u32) -> String {
    let mut bytes = [0u8; 12];
    bytes[0..4].copy_from_slice(&ebx.to_le_bytes());
    bytes[4..8].copy_from_slice(&edx.to_le_bytes());
    bytes[8..12].copy_from_slice(&ecx.to_le_bytes());
    String::from(core::str::from_utf8(&bytes).unwrap_or("Unknown"))
}

/// Formats 48-byte CPUID brand string from leaves `0x8000_0002..=0x8000_0004`.
pub fn decode_brand_string(leaves: [CpuidResult; 3]) -> String {
    let mut bytes = [0u8; 48];
    for (i, leaf) in leaves.iter().enumerate() {
        let off = i * 16;
        bytes[off..off + 4].copy_from_slice(&leaf.eax.to_le_bytes());
        bytes[off + 4..off + 8].copy_from_slice(&leaf.ebx.to_le_bytes());
        bytes[off + 8..off + 12].copy_from_slice(&leaf.ecx.to_le_bytes());
        bytes[off + 12..off + 16].copy_from_slice(&leaf.edx.to_le_bytes());
    }
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    let raw = core::str::from_utf8(&bytes[..end]).unwrap_or("").trim();
    // Collapse redundant internal whitespace often present in Intel brand strings.
    let mut clean = String::with_capacity(raw.len());
    let mut prev_space = false;
    for ch in raw.chars() {
        if ch.is_ascii_whitespace() {
            if !prev_space {
                clean.push(' ');
                prev_space = true;
            }
        } else {
            clean.push(ch);
            prev_space = false;
        }
    }
    clean
}

/// Extracts nominal frequency in MHz from a CPU brand string such as `"@ 3.40GHz"` or `"@ 2600MHz"`.
pub fn parse_brand_freq_mhz(brand: &str) -> Option<u32> {
    let bytes = brand.as_bytes();
    for (idx, window) in bytes.windows(3).enumerate() {
        let is_ghz = window == b"GHz";
        let is_mhz = window == b"MHz";
        if !is_ghz && !is_mhz {
            continue;
        }
        let mut start = idx;
        while start > 0 && (bytes[start - 1].is_ascii_digit() || bytes[start - 1] == b'.') {
            start -= 1;
        }
        let num_str = core::str::from_utf8(&bytes[start..idx]).ok()?.trim();
        if num_str.is_empty() {
            continue;
        }
        if is_mhz {
            if let Ok(mhz) = num_str.parse::<u32>() {
                if mhz > 0 {
                    return Some(mhz);
                }
            }
        } else if let Some((int_part, frac_part)) = num_str.split_once('.') {
            let whole = int_part.parse::<u32>().ok()?;
            let mut frac_mhz = 0u32;
            let mut scale = 100u32;
            for b in frac_part.bytes().take(3) {
                if !b.is_ascii_digit() {
                    return None;
                }
                frac_mhz += ((b - b'0') as u32) * scale;
                scale /= 10;
            }
            let total = whole.saturating_mul(1000).saturating_add(frac_mhz);
            if total > 0 {
                return Some(total);
            }
        } else if let Ok(ghz) = num_str.parse::<u32>() {
            if ghz > 0 {
                return Some(ghz.saturating_mul(1000));
            }
        }
    }
    None
}

/// Detects hypervisor presence and vendor signature via CPUID leaves `0x01` and `0x4000_0000`.
pub fn detect_hypervisor() -> Option<HypervisorKind> {
    let leaf1 = cpuid(1, 0);
    if (leaf1.ecx & (1 << 31)) == 0 {
        return None;
    }
    let hv = cpuid(0x4000_0000, 0);
    let mut bytes = [0u8; 12];
    bytes[0..4].copy_from_slice(&hv.ebx.to_le_bytes());
    bytes[4..8].copy_from_slice(&hv.ecx.to_le_bytes());
    bytes[8..12].copy_from_slice(&hv.edx.to_le_bytes());
    let sig = core::str::from_utf8(&bytes).unwrap_or("");
    if sig.trim_matches('\0').trim().is_empty() {
        Some(HypervisorKind::Other(String::from("Hypervisor")))
    } else {
        Some(HypervisorKind::from_signature(sig))
    }
}

/// Queries CPUID feature bits across leaves `0x01`, `0x06`, `0x07`, `0x8000_0001`, and `0x8000_0007`.
pub fn query_features() -> CpuFeatures {
    let max_basic = cpuid(0, 0).eax;
    let leaf1 = cpuid(1, 0);
    let leaf6 = if max_basic >= 6 {
        cpuid(6, 0)
    } else {
        CpuidResult::default()
    };
    let leaf7 = if max_basic >= 7 {
        cpuid(7, 0)
    } else {
        CpuidResult::default()
    };

    let max_ext = cpuid(0x8000_0000, 0).eax;
    let ext1 = if max_ext >= 0x8000_0001 {
        cpuid(0x8000_0001, 0)
    } else {
        CpuidResult::default()
    };
    let ext7 = if max_ext >= 0x8000_0007 {
        cpuid(0x8000_0007, 0)
    } else {
        CpuidResult::default()
    };

    CpuFeatures {
        sse2: (leaf1.edx & (1 << 26)) != 0,
        sse3: (leaf1.ecx & (1 << 0)) != 0,
        ssse3: (leaf1.ecx & (1 << 9)) != 0,
        sse41: (leaf1.ecx & (1 << 19)) != 0,
        sse42: (leaf1.ecx & (1 << 20)) != 0,
        popcnt: (leaf1.ecx & (1 << 23)) != 0,
        aes_ni: (leaf1.ecx & (1 << 25)) != 0,
        xsave: (leaf1.ecx & (1 << 26)) != 0,
        osxsave: (leaf1.ecx & (1 << 27)) != 0,
        avx: (leaf1.ecx & (1 << 28)) != 0,
        fma: (leaf1.ecx & (1 << 12)) != 0,
        avx2: (leaf7.ebx & (1 << 5)) != 0,
        pat: (leaf1.edx & (1 << 16)) != 0,
        apic: (leaf1.edx & (1 << 9)) != 0,
        x2apic: (leaf1.ecx & (1 << 21)) != 0,
        nx: (ext1.edx & (1 << 20)) != 0,
        smep: (leaf7.ebx & (1 << 7)) != 0,
        fsgsbase: (leaf7.ebx & (1 << 0)) != 0,
        invariant_tsc: (ext7.edx & (1 << 8)) != 0,
        hypervisor_present: (leaf1.ecx & (1 << 31)) != 0,
        digital_thermal_sensor: (leaf6.eax & (1 << 0)) != 0,
    }
}

/// Detects CPU topology (`(physical_cores, logical_cores)`) from Intel/AMD CPUID leaves.
fn detect_topology(vendor: &str, max_basic: u32, max_ext: u32, leaf1: CpuidResult) -> (u16, u16) {
    let mut logical = 1u16;
    let mut physical = 1u16;

    if vendor == "GenuineIntel" {
        // Prefer leaf 0x1F (V2 Extended Topology) or leaf 0x0B (Extended Topology).
        let topo_leaf = if max_basic >= 0x1F && cpuid(0x1F, 0).ebx != 0 {
            Some(0x1F)
        } else if max_basic >= 0x0B && cpuid(0x0B, 0).ebx != 0 {
            Some(0x0B)
        } else {
            None
        };

        if let Some(leaf) = topo_leaf {
            let mut smt_threads = 1u16;
            let mut pkg_logical = 0u16;
            for sub in 0..8 {
                let res = cpuid(leaf, sub);
                let level_type = (res.ecx >> 8) & 0xFF;
                let count = (res.ebx & 0xFFFF) as u16;
                if level_type == 0 || count == 0 {
                    break;
                }
                if level_type == 1 {
                    smt_threads = count.max(1);
                } else if level_type == 2 {
                    pkg_logical = count;
                }
            }
            if pkg_logical > 0 {
                logical = pkg_logical;
                physical = (pkg_logical / smt_threads).max(1);
                return (physical, logical.max(physical));
            }
        }

        // Fallback to leaf 0x04 + leaf 0x01.
        if (leaf1.edx & (1 << 28)) != 0 {
            let max_lps = ((leaf1.ebx >> 16) & 0xFF) as u16;
            if max_lps > 0 {
                logical = max_lps;
            }
        }
        if max_basic >= 4 {
            let leaf4 = cpuid(4, 0);
            let cores = (((leaf4.eax >> 26) & 0x3F) + 1) as u16;
            physical = cores.max(1);
        } else {
            physical = logical;
        }
    } else if vendor == "AuthenticAMD" {
        if max_ext >= 0x8000_0008 {
            let ext8 = cpuid(0x8000_0008, 0);
            logical = ((ext8.ecx & 0xFF) as u16).saturating_add(1).max(1);
        } else if (leaf1.edx & (1 << 28)) != 0 {
            logical = (((leaf1.ebx >> 16) & 0xFF) as u16).max(1);
        }
        if max_ext >= 0x8000_001E {
            let ext1e = cpuid(0x8000_001E, 0);
            let threads_per_core = (((ext1e.ebx >> 8) & 0xFF) as u16).saturating_add(1).max(1);
            physical = (logical / threads_per_core).max(1);
        } else {
            physical = logical;
        }
    } else if (leaf1.edx & (1 << 28)) != 0 {
        logical = (((leaf1.ebx >> 16) & 0xFF) as u16).max(1);
        physical = logical;
    }

    (physical.max(1), logical.max(physical.max(1)))
}

/// Runs full CPUID detection and returns an extended report including microarchitecture,
/// hypervisor info, feature flags, and [`astralis_abi::CpuInfo`].
pub fn detect_cpu_report() -> CpuDetectionReport {
    let leaf0 = cpuid(0, 0);
    let max_basic = leaf0.eax;
    let vendor = decode_vendor_string(leaf0.ebx, leaf0.edx, leaf0.ecx);

    let leaf1 = cpuid(1, 0);
    let (family, model, stepping) = decode_family_model_stepping(leaf1.eax);

    let max_ext = cpuid(0x8000_0000, 0).eax;
    let brand = if max_ext >= 0x8000_0004 {
        decode_brand_string([
            cpuid(0x8000_0002, 0),
            cpuid(0x8000_0003, 0),
            cpuid(0x8000_0004, 0),
        ])
    } else {
        String::from("Generic x86-64 CPU")
    };

    let features = query_features();
    let hypervisor = detect_hypervisor();
    let microarch = classify_microarch(&vendor, family, model, &brand, hypervisor.as_ref());
    let (physical_cores, logical_cores) = detect_topology(&vendor, max_basic, max_ext, leaf1);

    // Query nominal frequency via CPUID leaf 0x16 / 0x15 or parse from brand string.
    let mut base_freq_mhz = 0u32;
    let mut tsc_freq_mhz = 0u32;
    if max_basic >= 0x16 {
        let leaf16 = cpuid(0x16, 0);
        base_freq_mhz = leaf16.eax & 0xFFFF;
    }
    if max_basic >= 0x15 {
        let leaf15 = cpuid(0x15, 0);
        if leaf15.eax != 0 && leaf15.ebx != 0 && leaf15.ecx != 0 {
            let hz = (leaf15.ecx as u64)
                .saturating_mul(leaf15.ebx as u64)
                / (leaf15.eax as u64);
            tsc_freq_mhz = (hz / 1_000_000) as u32;
        }
    }
    if base_freq_mhz == 0 {
        if let Some(parsed) = parse_brand_freq_mhz(&brand) {
            base_freq_mhz = parsed;
        }
    }
    if tsc_freq_mhz == 0 {
        // Also incorporate calibrated TSC if `apic::calibrate_timers()` already ran.
        let cal_hz = crate::apic::tsc_frequency_hz();
        if cal_hz > 0 {
            tsc_freq_mhz = (cal_hz / 1_000_000) as u32;
        } else {
            tsc_freq_mhz = base_freq_mhz;
        }
    }

    // Safely query Intel thermal sensor only on bare metal (never in hypervisors/host tests).
    #[cfg(target_os = "none")]
    let temperature_celsius = read_cpu_temperature_celsius();
    #[cfg(not(target_os = "none"))]
    let temperature_celsius = None;

    let info = CpuInfo {
        vendor,
        brand,
        family,
        model,
        stepping,
        physical_cores,
        logical_cores,
        base_freq_mhz,
        tsc_freq_mhz,
        has_sse42: features.sse42,
        has_avx: features.avx,
        has_avx2: features.avx2,
        has_aes_ni: features.aes_ni,
        has_x2apic: features.x2apic,
        has_pat: features.pat,
        has_smep: features.smep,
        has_nx: features.nx,
        temperature_celsius,
    };

    CpuDetectionReport {
        info,
        microarch,
        hypervisor,
        features,
    }
}

/// Detects the active x86-64 processor and returns an [`astralis_abi::CpuInfo`] snapshot.
pub fn detect_cpu() -> CpuInfo {
    detect_cpu_report().info
}

// ============================================================================
// CPU Feature Activation (CR0 / CR4 / XCR0 / EFER / PAT)
// ============================================================================

/// Enables supported x86-64 hardware acceleration and security features on the current CPU core:
/// - `CR0`: clears `EM`/`TS`, sets `MP`/`NE`/`WP`
/// - `CR4`: sets `OSFXSR`, `OSXMMEXCPT`, and conditionally `OSXSAVE`, `SMEP`, `FSGSBASE`
/// - `XCR0`: enables `x87 | SSE` and conditionally `AVX` (guarded by CPUID `XSAVE` + `AVX`)
/// - `IA32_EFER`: enables `NXE` (if supported) and `SCE`
/// - `IA32_PAT`: installs [`ASTRALIS_PAT_VALUE`] configuring Write-Combining at PA1 & PA4
///
/// Every optional feature is strictly gated by `CPUID` so QEMU TCG, KVM, VMware, and
/// real Sandy Bridge / AMD FX+ hardware all initialize without faulting.
pub fn enable_cpu_features() -> EnabledCpuFeatures {
    let features = query_features();
    let mut enabled = EnabledCpuFeatures::default();

    unsafe {
        // 1. Configure CR0 for native x87/SSE execution and Ring 0 write-protect.
        let mut cr0 = read_cr0();
        cr0 &= !(CR0_EM | CR0_TS);
        cr0 |= CR0_MP | CR0_NE | CR0_WP;
        write_cr0(cr0);

        // 2. Configure CR4 for SSE/FXSR, XSAVE, SMEP, and FSGSBASE as advertised by CPUID.
        let mut cr4 = read_cr4();
        cr4 |= CR4_OSFXSR | CR4_OSXMMEXCPT;
        enabled.sse_enabled = true;

        if features.xsave {
            cr4 |= CR4_OSXSAVE;
            enabled.xsave_enabled = true;
        }
        if features.smep {
            cr4 |= CR4_SMEP;
            enabled.smep_enabled = true;
        }
        if features.fsgsbase {
            cr4 |= CR4_FSGSBASE;
            enabled.fsgsbase_enabled = true;
        }
        write_cr4(cr4);

        // 3. Configure XCR0 when OSXSAVE is active.
        if enabled.xsave_enabled {
            let mut xcr0 = xgetbv(0);
            xcr0 |= XCR0_X87 | XCR0_SSE;
            if features.avx {
                xcr0 |= XCR0_AVX;
                enabled.avx_enabled = true;
            }
            xsetbv(0, xcr0);
        }

        // 4. Enable EFER.NXE (No-Execute page protection) and EFER.SCE (SYSCALL/SYSRET).
        let mut efer = rdmsr(IA32_EFER_MSR);
        efer |= EFER_SCE;
        if features.nx {
            efer |= EFER_NXE;
            enabled.nx_enabled = true;
        }
        wrmsr(IA32_EFER_MSR, efer);
    }

    // 5. Program Page Attribute Table for full-speed Write-Combining VRAM access.
    enabled.pat_wc_enabled = init_pat();

    enabled
}

/// Programs `IA32_PAT` (`0x277`) with [`ASTRALIS_PAT_VALUE`] so PAT index 1 (`PWT`) and
/// PAT index 4 (`PAT`) both map to Write-Combining (`WC = 0x01`).
///
/// Returns `true` if the processor supports PAT and the MSR was programmed.
pub fn init_pat() -> bool {
    let features = query_features();
    if !features.pat {
        return false;
    }

    without_interrupts(|| unsafe {
        wrmsr(IA32_PAT_MSR, ASTRALIS_PAT_VALUE);
        // Serialize and flush non-global TLB entries so updated PAT encodings take effect.
        let cr3 = read_cr3();
        write_cr3(cr3);
    });

    true
}

// ============================================================================
// Thermal & Frequency MSR Telemetry (Safely Hypervisor/CPUID-Guarded)
// ============================================================================

/// Pure decoder for Intel `IA32_THERM_STATUS` (`0x19C`) and `MSR_TEMPERATURE_TARGET` (`0x1A2`).
///
/// Returns `Some(celsius)` when bit 31 (`Reading Valid`) of `therm_status` is set.
pub const fn decode_intel_temperature(therm_status: u64, temp_target: u64) -> Option<i16> {
    // Bit 31 indicates a valid digital temperature readout.
    if (therm_status & (1 << 31)) == 0 {
        return None;
    }
    let delta = ((therm_status >> 16) & 0x7F) as i16;
    let raw_tjmax = ((temp_target >> 16) & 0xFF) as i16;
    let tjmax = if raw_tjmax >= 60 && raw_tjmax <= 125 {
        raw_tjmax
    } else {
        100
    };
    Some(tjmax - delta)
}

/// Pure decoder for Intel `IA32_PERF_STATUS` (`0x198`) P-state frequency ratio.
///
/// On Sandy Bridge and newer Intel CPUs, bits `15:8` hold the current bus-clock multiplier
/// (base clock `100 MHz`).
pub const fn decode_intel_perf_freq_mhz(perf_status: u64, bus_clock_mhz: u32) -> Option<u32> {
    let ratio = ((perf_status >> 8) & 0xFF) as u32;
    if ratio == 0 || bus_clock_mhz == 0 {
        None
    } else {
        Some(ratio.saturating_mul(bus_clock_mhz))
    }
}

/// Safely reads the current core package temperature in degrees Celsius via Intel DTS MSRs.
///
/// Returns `None` under any hypervisor (QEMU/KVM/VMware/etc.) or on CPUs without a
/// Digital Thermal Sensor so virtual machines never trigger `#GP`.
pub fn read_cpu_temperature_celsius() -> Option<i16> {
    let features = query_features();
    if features.hypervisor_present || !features.digital_thermal_sensor {
        return None;
    }

    let leaf0 = cpuid(0, 0);
    let vendor = decode_vendor_string(leaf0.ebx, leaf0.edx, leaf0.ecx);
    if vendor != "GenuineIntel" {
        return None;
    }

    let (family, model, _) = decode_family_model_stepping(cpuid(1, 0).eax);
    if family != 6 || model < 0x2A {
        return None;
    }

    unsafe {
        let therm_status = rdmsr(IA32_THERM_STATUS_MSR);
        let temp_target = rdmsr(MSR_TEMPERATURE_TARGET);
        decode_intel_temperature(therm_status, temp_target)
    }
}

/// Safely reads the active core frequency in MHz via `IA32_PERF_STATUS` on bare-metal
/// Intel Sandy Bridge+ processors.
///
/// Returns `None` inside hypervisors or on non-Intel CPUs to avoid `#GP`.
pub fn read_current_freq_mhz() -> Option<u32> {
    let features = query_features();
    if features.hypervisor_present {
        return None;
    }

    let leaf0 = cpuid(0, 0);
    let vendor = decode_vendor_string(leaf0.ebx, leaf0.edx, leaf0.ecx);
    if vendor != "GenuineIntel" {
        return None;
    }

    let (family, model, _) = decode_family_model_stepping(cpuid(1, 0).eax);
    if family != 6 || model < 0x2A {
        return None;
    }

    unsafe {
        let perf = rdmsr(IA32_PERF_STATUS_MSR);
        decode_intel_perf_freq_mhz(perf, 100)
    }
}
