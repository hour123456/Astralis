//! Legacy 8259 PIC masking, Local APIC / x2APIC dual-mode driver, IOAPIC GSI router,
//! and HPET + PIT + Invariant TSC high-resolution timer calibration and monotonic clock.

use crate::cpu;
use crate::idt::VECTOR_SPURIOUS;
use crate::port::{inb, io_wait, outb};
use astralis_abi::SpinLock;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

// ============================================================================
// Legacy 8259 PIC Constants & Masking
// ============================================================================

const PIC1_CMD: u16 = 0x20;
const PIC1_DATA: u16 = 0x21;
const PIC2_CMD: u16 = 0xA0;
const PIC2_DATA: u16 = 0xA1;

/// Remaps the legacy 8259A dual PICs away from CPU exception vectors (`0x20..0x2F`) and
/// masks all 16 legacy IRQ lines so APIC / IOAPIC take sole ownership of interrupts.
pub fn mask_pic() {
    // ICW1: start initialization sequence in cascade mode with ICW4.
    outb(PIC1_CMD, 0x11);
    io_wait();
    outb(PIC2_CMD, 0x11);
    io_wait();

    // ICW2: remap vector offsets to 0x20 (master) and 0x28 (slave).
    outb(PIC1_DATA, 0x20);
    io_wait();
    outb(PIC2_DATA, 0x28);
    io_wait();

    // ICW3: tell master PIC there is a slave PIC at IRQ2, tell slave its cascade identity.
    outb(PIC1_DATA, 0x04);
    io_wait();
    outb(PIC2_DATA, 0x02);
    io_wait();

    // ICW4: 8086/88 mode.
    outb(PIC1_DATA, 0x01);
    io_wait();
    outb(PIC2_DATA, 0x01);
    io_wait();

    // Mask every IRQ line on both master and slave PICs.
    outb(PIC1_DATA, 0xFF);
    outb(PIC2_DATA, 0xFF);
}

// ============================================================================
// Local APIC & x2APIC Constants and State
// ============================================================================

/// Architectural APIC Base Address MSR (`IA32_APIC_BASE`).
pub const IA32_APIC_BASE_MSR: u32 = 0x0000_001B;
/// Default physical MMIO address of the Local APIC register page.
pub const DEFAULT_LAPIC_PHYS_BASE: u64 = 0xFEE0_0000;

const APIC_BASE_X2APIC_ENABLE: u64 = 1 << 10;
const APIC_BASE_GLOBAL_ENABLE: u64 = 1 << 11;

/// x2APIC MSR range base (`0x800 + (xapic_offset >> 4)`).
pub const X2APIC_MSR_BASE: u32 = 0x0000_0800;

/// Standard Local APIC MMIO register offsets.
pub const LAPIC_REG_ID: u32 = 0x020;
pub const LAPIC_REG_VERSION: u32 = 0x030;
pub const LAPIC_REG_TPR: u32 = 0x080;
pub const LAPIC_REG_EOI: u32 = 0x0B0;
pub const LAPIC_REG_SVR: u32 = 0x0F0;
pub const LAPIC_REG_ESR: u32 = 0x280;
pub const LAPIC_REG_ICR_LOW: u32 = 0x300;
pub const LAPIC_REG_ICR_HIGH: u32 = 0x310;
pub const LAPIC_REG_LVT_TIMER: u32 = 0x320;
pub const LAPIC_REG_LVT_LINT0: u32 = 0x350;
pub const LAPIC_REG_LVT_LINT1: u32 = 0x360;
pub const LAPIC_REG_LVT_ERROR: u32 = 0x370;
pub const LAPIC_REG_TIMER_INIT: u32 = 0x380;
pub const LAPIC_REG_TIMER_CURR: u32 = 0x390;
pub const LAPIC_REG_TIMER_DIV: u32 = 0x3E0;

const SVR_APIC_ENABLE: u32 = 1 << 8;
const LVT_MASKED: u32 = 1 << 16;
const LVT_TIMER_ONESHOT: u32 = 0 << 17;
const LVT_TIMER_PERIODIC: u32 = 1 << 17;
/// LAPIC Timer Divide Configuration Register value for divide-by-16.
const LAPIC_TIMER_DIV_16: u32 = 0x03;

/// ICR delivery modes and flags.
const ICR_DELIVERY_STATUS: u32 = 1 << 12;
const ICR_LEVEL_ASSERT: u32 = 1 << 14;
const ICR_MODE_FIXED: u32 = 0b000 << 8;
const ICR_MODE_INIT: u32 = 0b101 << 8;
const ICR_MODE_STARTUP: u32 = 0b110 << 8;

/// Converts a standard xAPIC MMIO register offset (e.g. `0x0B0` EOI) to its x2APIC MSR index.
pub const fn xapic_offset_to_x2apic_msr(offset: u32) -> u32 {
    X2APIC_MSR_BASE + (offset >> 4)
}

static LAPIC_VIRT_BASE: AtomicU64 = AtomicU64::new(0);
static X2APIC_ACTIVE: AtomicBool = AtomicBool::new(false);
static LAPIC_INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Reads a 32-bit Local APIC register via x2APIC MSR or xAPIC MMIO.
#[inline]
pub fn lapic_read(offset: u32) -> u32 {
    if X2APIC_ACTIVE.load(Ordering::Relaxed) {
        let msr = xapic_offset_to_x2apic_msr(offset);
        unsafe { cpu::rdmsr(msr) as u32 }
    } else {
        let base = LAPIC_VIRT_BASE.load(Ordering::Relaxed);
        if base == 0 {
            return 0;
        }
        unsafe { read_volatile((base + offset as u64) as *const u32) }
    }
}

#[inline]
fn lapic_write_with_mode(offset: u32, value: u32, use_x2apic: bool) {
    if use_x2apic {
        let msr = xapic_offset_to_x2apic_msr(offset);
        unsafe { cpu::wrmsr(msr, value as u64) };
    } else {
        let base = LAPIC_VIRT_BASE.load(Ordering::Relaxed);
        if base == 0 {
            return;
        }
        unsafe { write_volatile((base + offset as u64) as *mut u32, value) };
    }
}

/// Writes a 32-bit value to a Local APIC register via x2APIC MSR or xAPIC MMIO.
#[inline]
pub fn lapic_write(offset: u32, value: u32) {
    lapic_write_with_mode(offset, value, X2APIC_ACTIVE.load(Ordering::Acquire));
}

/// Initializes the Bootstrap Processor's Local APIC, automatically enabling x2APIC if
/// supported by CPUID or falling back to xAPIC MMIO at `hhdm_offset + lapic_phys_base`.
///
/// Returns `true` if x2APIC mode was activated, `false` for xAPIC MMIO mode.
pub fn init_lapic(lapic_phys_base: u64, hhdm_offset: u64) -> bool {
    let phys = if lapic_phys_base != 0 {
        lapic_phys_base
    } else {
        let base_msr = unsafe { cpu::rdmsr(IA32_APIC_BASE_MSR) };
        let msr_phys = base_msr & 0x0000_FFFF_FFFF_F000;
        if msr_phys != 0 {
            msr_phys
        } else {
            DEFAULT_LAPIC_PHYS_BASE
        }
    };

    LAPIC_VIRT_BASE.store(hhdm_offset.wrapping_add(phys), Ordering::Release);

    let features = cpu::query_features();
    let use_x2apic = features.x2apic;

    X2APIC_ACTIVE.store(use_x2apic, Ordering::Release);
    enable_lapic_on_current_cpu(use_x2apic);
    LAPIC_INITIALIZED.store(true, Ordering::Release);
    use_x2apic
}

/// Initializes the Local APIC on a secondary Application Processor (AP) matching the BSP mode.
pub fn init_lapic_ap() {
    let use_x2apic = X2APIC_ACTIVE.load(Ordering::Acquire);
    enable_lapic_on_current_cpu(use_x2apic);
}

fn enable_lapic_on_current_cpu(use_x2apic: bool) {
    unsafe {
        let mut apic_base = cpu::rdmsr(IA32_APIC_BASE_MSR);
        // Ensure xAPIC global enable is set first (required before setting EXTD for x2APIC).
        if (apic_base & APIC_BASE_GLOBAL_ENABLE) == 0 {
            apic_base |= APIC_BASE_GLOBAL_ENABLE;
            cpu::wrmsr(IA32_APIC_BASE_MSR, apic_base);
        }
        if use_x2apic && (apic_base & APIC_BASE_X2APIC_ENABLE) == 0 {
            apic_base |= APIC_BASE_X2APIC_ENABLE | APIC_BASE_GLOBAL_ENABLE;
            cpu::wrmsr(IA32_APIC_BASE_MSR, apic_base);
        }
    }

    // Set Task Priority Register to 0 (accept all interrupt priorities).
    lapic_write_with_mode(LAPIC_REG_TPR, 0, use_x2apic);
    // Clear Error Status Register (write twice per Intel SDM on xAPIC, once on x2APIC).
    lapic_write_with_mode(LAPIC_REG_ESR, 0, use_x2apic);
    if !use_x2apic {
        lapic_write_with_mode(LAPIC_REG_ESR, 0, use_x2apic);
    }
    // Software-enable Local APIC and bind Spurious Interrupt Vector to 0xFF.
    lapic_write_with_mode(LAPIC_REG_SVR, SVR_APIC_ENABLE | (VECTOR_SPURIOUS as u32), use_x2apic);
    // Mask timer until explicitly calibrated/started.
    lapic_write_with_mode(LAPIC_REG_LVT_TIMER, LVT_MASKED, use_x2apic);
    lapic_write_with_mode(LAPIC_REG_TIMER_DIV, LAPIC_TIMER_DIV_16, use_x2apic);
}

/// Returns `true` if Local APIC is operating in x2APIC MSR mode.
pub fn is_x2apic_enabled() -> bool {
    X2APIC_ACTIVE.load(Ordering::Relaxed)
}

/// Returns the current CPU's Local APIC ID (full 32-bit ID in x2APIC mode, 8-bit in xAPIC).
#[inline]
pub fn lapic_id() -> u32 {
    if !LAPIC_INITIALIZED.load(Ordering::Relaxed) {
        return 0;
    }
    if X2APIC_ACTIVE.load(Ordering::Relaxed) {
        lapic_read(LAPIC_REG_ID)
    } else {
        lapic_read(LAPIC_REG_ID) >> 24
    }
}

/// Signals End-Of-Interrupt (EOI) to the current CPU's Local APIC.
#[inline]
pub fn eoi() {
    if LAPIC_INITIALIZED.load(Ordering::Relaxed) {
        lapic_write(LAPIC_REG_EOI, 0);
    }
}

/// Sends a raw Inter-Processor Interrupt (IPI) to `dest_lapic_id` with low ICR word `icr_low`.
pub fn send_ipi_raw(dest_lapic_id: u32, icr_low: u32) {
    if X2APIC_ACTIVE.load(Ordering::Relaxed) {
        let icr = ((dest_lapic_id as u64) << 32) | (icr_low as u64);
        let msr = xapic_offset_to_x2apic_msr(LAPIC_REG_ICR_LOW);
        unsafe { cpu::wrmsr(msr, icr) };
    } else {
        // Wait for any previous IPI delivery to finish.
        for _ in 0..100_000 {
            if (lapic_read(LAPIC_REG_ICR_LOW) & ICR_DELIVERY_STATUS) == 0 {
                break;
            }
            cpu::pause();
        }
        lapic_write(LAPIC_REG_ICR_HIGH, (dest_lapic_id & 0xFF) << 24);
        lapic_write(LAPIC_REG_ICR_LOW, icr_low);
    }
}

/// Sends a Fixed vector IPI to `dest_lapic_id` (e.g., reschedule or TLB shootdown).
pub fn send_fixed_ipi(dest_lapic_id: u32, vector: u8) {
    send_ipi_raw(dest_lapic_id, ICR_MODE_FIXED | ICR_LEVEL_ASSERT | (vector as u32));
}

/// Sends an INIT IPI to `dest_lapic_id` (first step of SMP AP bootstrap).
pub fn send_init_ipi(dest_lapic_id: u32) {
    send_ipi_raw(dest_lapic_id, ICR_MODE_INIT | ICR_LEVEL_ASSERT);
}

/// Sends a Startup IPI (SIPI) to `dest_lapic_id` pointing at real-mode page `start_page`
/// (physical address `(start_page as u64) << 12`, e.g., `0x08` -> `0x8000`).
pub fn send_startup_ipi(dest_lapic_id: u32, start_page: u8) {
    send_ipi_raw(dest_lapic_id, ICR_MODE_STARTUP | (start_page as u32));
}

/// Computes the 32-bit LAPIC Timer Initial Count for a desired periodic frequency `target_hz`.
pub const fn lapic_initial_count(lapic_hz: u64, target_hz: u32) -> u32 {
    if lapic_hz == 0 || target_hz == 0 {
        return 0;
    }
    let count = lapic_hz / (target_hz as u64);
    if count == 0 {
        1
    } else if count > u32::MAX as u64 {
        u32::MAX
    } else {
        count as u32
    }
}

/// Computes the 32-bit LAPIC Timer Initial Count for a one-shot delay of `micros` microseconds.
pub const fn lapic_oneshot_count_us(lapic_hz: u64, micros: u64) -> u32 {
    if lapic_hz == 0 || micros == 0 {
        return 0;
    }
    let ticks = ((lapic_hz as u128) * (micros as u128)) / 1_000_000u128;
    if ticks == 0 {
        1
    } else if ticks > u32::MAX as u128 {
        u32::MAX
    } else {
        ticks as u32
    }
}

/// Starts the current CPU's Local APIC timer in periodic mode at `hz` interrupts per second.
pub fn start_lapic_timer_periodic(vector: u8, hz: u32) {
    let lapic_hz = LAPIC_FREQ_HZ.load(Ordering::Relaxed);
    let init_count = if lapic_hz > 0 {
        lapic_initial_count(lapic_hz, hz)
    } else {
        // Fallback ~100 MHz / 16 estimate if called before calibration.
        lapic_initial_count(6_250_000, hz)
    };
    lapic_write(LAPIC_REG_TIMER_DIV, LAPIC_TIMER_DIV_16);
    lapic_write(LAPIC_REG_LVT_TIMER, LVT_TIMER_PERIODIC | (vector as u32));
    lapic_write(LAPIC_REG_TIMER_INIT, init_count);
}

/// Arms the current CPU's Local APIC timer in one-shot mode to fire after `micros` microseconds.
pub fn start_lapic_timer_oneshot_us(vector: u8, micros: u64) {
    let lapic_hz = LAPIC_FREQ_HZ.load(Ordering::Relaxed);
    let init_count = if lapic_hz > 0 {
        lapic_oneshot_count_us(lapic_hz, micros)
    } else {
        lapic_oneshot_count_us(6_250_000, micros)
    };
    lapic_write(LAPIC_REG_TIMER_DIV, LAPIC_TIMER_DIV_16);
    lapic_write(LAPIC_REG_LVT_TIMER, LVT_TIMER_ONESHOT | (vector as u32));
    lapic_write(LAPIC_REG_TIMER_INIT, init_count);
}

/// Stops and masks the current CPU's Local APIC timer.
pub fn stop_lapic_timer() {
    lapic_write(LAPIC_REG_LVT_TIMER, LVT_MASKED);
    lapic_write(LAPIC_REG_TIMER_INIT, 0);
}

// ============================================================================
// IOAPIC Driver
// ============================================================================

const IOAPIC_REG_VER: u32 = 0x01;
const IOAPIC_REDTBL_BASE: u32 = 0x10;
const MAX_IOAPICS: usize = 8;

/// Interrupt pin electrical polarity for IOAPIC redirection entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqPolarity {
    ActiveHigh,
    ActiveLow,
}

/// Interrupt pin trigger mode for IOAPIC redirection entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IrqTrigger {
    Edge,
    Level,
}

/// Encodes a 64-bit IOAPIC I/O Redirection Table (`IOREDTBL`) entry.
pub const fn encode_ioapic_redirection(
    vector: u8,
    dest_lapic_id: u8,
    polarity: IrqPolarity,
    trigger: IrqTrigger,
    masked: bool,
) -> u64 {
    let mut entry = vector as u64;
    if matches!(polarity, IrqPolarity::ActiveLow) {
        entry |= 1 << 13;
    }
    if matches!(trigger, IrqTrigger::Level) {
        entry |= 1 << 15;
    }
    if masked {
        entry |= 1 << 16;
    }
    entry |= (dest_lapic_id as u64) << 56;
    entry
}

#[derive(Clone, Copy)]
struct IoApicDevice {
    virt_base: u64,
    gsi_base: u32,
    gsi_count: u32,
    present: bool,
}

impl IoApicDevice {
    const fn empty() -> Self {
        Self {
            virt_base: 0,
            gsi_base: 0,
            gsi_count: 0,
            present: false,
        }
    }

    unsafe fn read_reg(&self, reg: u32) -> u32 {
        write_volatile(self.virt_base as *mut u32, reg);
        read_volatile((self.virt_base + 0x10) as *const u32)
    }

    unsafe fn write_reg(&self, reg: u32, value: u32) {
        write_volatile(self.virt_base as *mut u32, reg);
        write_volatile((self.virt_base + 0x10) as *mut u32, value);
    }

    unsafe fn write_redirection(&self, pin: u32, entry: u64) {
        let low_reg = IOAPIC_REDTBL_BASE + pin * 2;
        let high_reg = low_reg + 1;
        // Write high dword (destination) before low dword (mask/unmask) to avoid spurious delivery.
        self.write_reg(high_reg, (entry >> 32) as u32);
        self.write_reg(low_reg, entry as u32);
    }

    unsafe fn read_redirection(&self, pin: u32) -> u64 {
        let low_reg = IOAPIC_REDTBL_BASE + pin * 2;
        let high_reg = low_reg + 1;
        let low = self.read_reg(low_reg) as u64;
        let high = self.read_reg(high_reg) as u64;
        low | (high << 32)
    }
}

static IOAPICS: SpinLock<[IoApicDevice; MAX_IOAPICS]> =
    SpinLock::new([IoApicDevice::empty(); MAX_IOAPICS]);

/// Initializes an IOAPIC at physical MMIO address `phys_base` owning Global System Interrupts
/// starting at `gsi_base`, masking all of its redirection pins initially.
///
/// Returns the number of redirection entries (`gsi_count`) reported by the IOAPIC.
pub fn init_ioapic(phys_base: u64, gsi_base: u32, hhdm_offset: u64) -> u32 {
    if phys_base == 0 {
        return 0;
    }
    let virt_base = hhdm_offset.wrapping_add(phys_base);
    let mut dev = IoApicDevice {
        virt_base,
        gsi_base,
        gsi_count: 0,
        present: true,
    };

    let ver = unsafe { dev.read_reg(IOAPIC_REG_VER) };
    let max_entry = (ver >> 16) & 0xFF;
    dev.gsi_count = max_entry + 1;

    // Mask every pin cleanly before registering.
    for pin in 0..dev.gsi_count {
        let masked = encode_ioapic_redirection(
            0x20u8.saturating_add(pin as u8),
            0,
            IrqPolarity::ActiveHigh,
            IrqTrigger::Edge,
            true,
        );
        unsafe { dev.write_redirection(pin, masked) };
    }

    let mut table = IOAPICS.lock();
    // Update existing slot for same base or insert into first free slot.
    for slot in table.iter_mut() {
        if (slot.present && slot.gsi_base == gsi_base) || !slot.present {
            *slot = dev;
            break;
        }
    }

    dev.gsi_count
}

/// Routes Global System Interrupt `gsi` through its owning IOAPIC to interrupt `vector` on
/// `lapic_id` with the given `polarity` and `trigger` mode (unmasked).
pub fn route_irq(
    gsi: u32,
    vector: u8,
    lapic_id: u8,
    polarity: IrqPolarity,
    trigger: IrqTrigger,
) -> bool {
    let table = IOAPICS.lock();
    for dev in table.iter() {
        if dev.present && gsi >= dev.gsi_base && gsi < dev.gsi_base + dev.gsi_count {
            let pin = gsi - dev.gsi_base;
            let entry = encode_ioapic_redirection(vector, lapic_id, polarity, trigger, false);
            unsafe { dev.write_redirection(pin, entry) };
            return true;
        }
    }
    false
}

/// Masks (`masked = true`) or unmasks (`masked = false`) a previously routed IOAPIC GSI.
pub fn mask_irq(gsi: u32, masked: bool) -> bool {
    let table = IOAPICS.lock();
    for dev in table.iter() {
        if dev.present && gsi >= dev.gsi_base && gsi < dev.gsi_base + dev.gsi_count {
            let pin = gsi - dev.gsi_base;
            unsafe {
                let mut entry = dev.read_redirection(pin);
                if masked {
                    entry |= 1 << 16;
                } else {
                    entry &= !(1 << 16);
                }
                dev.write_redirection(pin, entry);
            }
            return true;
        }
    }
    false
}

// ============================================================================
// HPET + PIT + Invariant TSC High-Resolution Timer Calibration & Monotonic Clock
// ============================================================================

/// Standard 8254 Programmable Interval Timer oscillator frequency (1.193182 MHz).
pub const PIT_BASE_HZ: u64 = 1_193_182;

const PIT_CH2_DATA: u16 = 0x42;
const PIT_CMD: u16 = 0x43;
const PIT_PORT_B: u16 = 0x61;

/// HPET MMIO register offsets.
const HPET_REG_CAP_ID: u64 = 0x000;
const HPET_REG_CONFIG: u64 = 0x010;
const HPET_REG_MAIN_COUNTER: u64 = 0x0F0;

const FEMTOSECONDS_PER_SECOND: u64 = 1_000_000_000_000_000;

/// Active monotonic clock hardware source selected by [`calibrate_timers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TimerSource {
    Hpet,
    InvariantTsc,
    TscPit,
}

/// Results from [`calibrate_timers`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TimerCalibration {
    pub tsc_hz: u64,
    pub lapic_hz: u64,
    pub hpet_hz: Option<u64>,
    pub invariant_tsc: bool,
    pub source: TimerSource,
}

static TSC_FREQ_HZ: AtomicU64 = AtomicU64::new(0);
static LAPIC_FREQ_HZ: AtomicU64 = AtomicU64::new(0);
static HPET_VIRT_BASE: AtomicU64 = AtomicU64::new(0);
static HPET_FREQ_HZ: AtomicU64 = AtomicU64::new(0);
static BOOT_TSC: AtomicU64 = AtomicU64::new(0);
static BOOT_HPET: AtomicU64 = AtomicU64::new(0);
static TIMER_TICKS: AtomicU64 = AtomicU64::new(0);

/// Converts an HPET `COUNTER_CLK_PERIOD` (femtoseconds per tick, bits `63:32` of CAP_ID)
/// into frequency in Hz. Returns `None` for invalid/out-of-spec periods (`0` or `> 100 ns`).
pub const fn hpet_period_fs_to_hz(period_fs: u32) -> Option<u64> {
    // Per IA-PC HPET spec 1.0a: COUNTER_CLK_PERIOD must be > 0 and <= 0x05F5E100 (10^8 fs = 100 ns).
    if period_fs == 0 || period_fs > 100_000_000 {
        return None;
    }
    let p = period_fs as u64;
    Some((FEMTOSECONDS_PER_SECOND + p / 2) / p)
}

/// Converts a counter tick delta into microseconds using overflow-safe 128-bit arithmetic.
pub const fn ticks_to_us(delta_ticks: u64, freq_hz: u64) -> u64 {
    if freq_hz == 0 {
        return 0;
    }
    (((delta_ticks as u128) * 1_000_000u128) / (freq_hz as u128)) as u64
}

/// Converts a counter tick delta into milliseconds using overflow-safe 128-bit arithmetic.
pub const fn ticks_to_ms(delta_ticks: u64, freq_hz: u64) -> u64 {
    if freq_hz == 0 {
        return 0;
    }
    (((delta_ticks as u128) * 1_000u128) / (freq_hz as u128)) as u64
}

/// Computes the 16-bit 8254 PIT reload divisor for a desired delay in microseconds (up to ~54 ms).
pub const fn pit_ticks_for_us(micros: u64) -> u16 {
    let ticks = ((PIT_BASE_HZ as u128) * (micros as u128)) / 1_000_000u128;
    if ticks == 0 {
        1
    } else if ticks > u16::MAX as u128 {
        u16::MAX
    } else {
        ticks as u16
    }
}

/// Reads the 64-bit HPET main counter if HPET is active.
#[inline]
pub fn read_hpet_counter() -> Option<u64> {
    let base = HPET_VIRT_BASE.load(Ordering::Relaxed);
    if base == 0 {
        return None;
    }
    Some(unsafe { read_volatile((base + HPET_REG_MAIN_COUNTER) as *const u64) })
}

/// Runs a hardware one-shot delay of `micros` microseconds (capped at 50 ms) using 8254 PIT Channel 2.
fn pit_ch2_wait_us(micros: u64) {
    let clamped = micros.min(50_000).max(1);
    let count = pit_ticks_for_us(clamped);

    // Enable PIT Channel 2 gate (bit 0), keep PC speaker data disabled (bit 1 = 0).
    let port_b = (inb(PIT_PORT_B) & 0xFD) | 0x01;
    outb(PIT_PORT_B, port_b);

    // Channel 2, lobyte/hibyte, Mode 0 (interrupt on terminal count), binary.
    outb(PIT_CMD, 0xB0);
    outb(PIT_CH2_DATA, (count & 0xFF) as u8);
    outb(PIT_CH2_DATA, ((count >> 8) & 0xFF) as u8);

    // Wait until Channel 2 output (bit 5 of Port 0x61) goes high.
    while (inb(PIT_PORT_B) & 0x20) == 0 {
        cpu::pause();
    }
}

/// Calibrates the Time-Stamp Counter (TSC) and Local APIC timer against HPET (when available)
/// or 8254 PIT Channel 2 over a 10 ms reference window, and initializes the monotonic clock.
pub fn calibrate_timers(hpet_phys_base: Option<u64>, hhdm_offset: u64) -> TimerCalibration {
    let features = cpu::query_features();
    let mut hpet_hz_opt = None;

    // 1. Probe and enable HPET if ACPI reported a valid physical base address.
    if let Some(phys) = hpet_phys_base {
        if phys != 0 {
            let virt = hhdm_offset.wrapping_add(phys);
            let cap_id = unsafe { read_volatile((virt + HPET_REG_CAP_ID) as *const u64) };
            let period_fs = (cap_id >> 32) as u32;
            if let Some(hz) = hpet_period_fs_to_hz(period_fs) {
                unsafe {
                    let cfg = read_volatile((virt + HPET_REG_CONFIG) as *const u64);
                    write_volatile((virt + HPET_REG_CONFIG) as *mut u64, cfg | 1);
                }
                HPET_VIRT_BASE.store(virt, Ordering::Release);
                HPET_FREQ_HZ.store(hz, Ordering::Release);
                hpet_hz_opt = Some(hz);
            }
        }
    }

    // 2. Measure 10 ms window for both TSC and LAPIC timer (with divider = 16).
    const WINDOW_US: u64 = 10_000;
    let lapic_ready = LAPIC_INITIALIZED.load(Ordering::Acquire);
    if lapic_ready {
        lapic_write(LAPIC_REG_LVT_TIMER, LVT_MASKED);
        lapic_write(LAPIC_REG_TIMER_DIV, LAPIC_TIMER_DIV_16);
        lapic_write(LAPIC_REG_TIMER_INIT, u32::MAX);
    }

    let tsc_start = cpu::rdtsc();

    if let Some(hpet_hz) = hpet_hz_opt {
        let target_ticks = ((hpet_hz as u128) * (WINDOW_US as u128) / 1_000_000u128) as u64;
        let hpet_start = read_hpet_counter().unwrap_or(0);
        while read_hpet_counter()
            .unwrap_or(hpet_start)
            .wrapping_sub(hpet_start)
            < target_ticks
        {
            cpu::pause();
        }
    } else {
        pit_ch2_wait_us(WINDOW_US);
    }

    let tsc_end = cpu::rdtsc();
    let lapic_curr = if lapic_ready {
        let c = lapic_read(LAPIC_REG_TIMER_CURR);
        lapic_write(LAPIC_REG_TIMER_INIT, 0);
        c
    } else {
        u32::MAX
    };

    let tsc_delta = tsc_end.wrapping_sub(tsc_start);
    let lapic_delta = u32::MAX.wrapping_sub(lapic_curr) as u64;

    // Scale 10 ms deltas to per-second frequencies (100x).
    let mut tsc_hz = tsc_delta.saturating_mul(100);
    if tsc_hz < 1_000_000 {
        // Fallback if running in an unusual emulator without accurate TSC scaling.
        tsc_hz = 2_000_000_000;
    }
    let mut lapic_hz = lapic_delta.saturating_mul(100);
    if lapic_hz < 10_000 {
        lapic_hz = 6_250_000;
    }

    TSC_FREQ_HZ.store(tsc_hz, Ordering::Release);
    LAPIC_FREQ_HZ.store(lapic_hz, Ordering::Release);
    BOOT_TSC.store(cpu::rdtsc(), Ordering::Release);
    if let Some(hpet_now) = read_hpet_counter() {
        BOOT_HPET.store(hpet_now, Ordering::Release);
    }

    let source = if hpet_hz_opt.is_some() {
        TimerSource::Hpet
    } else if features.invariant_tsc {
        TimerSource::InvariantTsc
    } else {
        TimerSource::TscPit
    };

    TimerCalibration {
        tsc_hz,
        lapic_hz,
        hpet_hz: hpet_hz_opt,
        invariant_tsc: features.invariant_tsc,
        source,
    }
}

/// Returns the calibrated TSC frequency in Hz (`0` before [`calibrate_timers`]).
pub fn tsc_frequency_hz() -> u64 {
    TSC_FREQ_HZ.load(Ordering::Relaxed)
}

/// Returns the calibrated LAPIC post-divider timer frequency in Hz (`0` before calibration).
pub fn lapic_frequency_hz() -> u64 {
    LAPIC_FREQ_HZ.load(Ordering::Relaxed)
}

/// Returns monotonic elapsed microseconds since [`calibrate_timers`] ran.
pub fn uptime_us() -> u64 {
    let hpet_hz = HPET_FREQ_HZ.load(Ordering::Relaxed);
    if hpet_hz > 0 {
        if let Some(now) = read_hpet_counter() {
            let start = BOOT_HPET.load(Ordering::Relaxed);
            return ticks_to_us(now.wrapping_sub(start), hpet_hz);
        }
    }

    let tsc_hz = TSC_FREQ_HZ.load(Ordering::Relaxed);
    if tsc_hz > 0 {
        let start = BOOT_TSC.load(Ordering::Relaxed);
        return ticks_to_us(cpu::rdtsc().wrapping_sub(start), tsc_hz);
    }

    0
}

/// Returns monotonic elapsed milliseconds since [`calibrate_timers`] ran.
pub fn uptime_ms() -> u64 {
    uptime_us() / 1_000
}

/// Busy-waits for `micros` microseconds using the calibrated high-resolution timer
/// (or PIT Channel 2 chunks if invoked prior to calibration).
pub fn busy_wait_us(micros: u64) {
    if micros == 0 {
        return;
    }

    let has_clock =
        HPET_FREQ_HZ.load(Ordering::Relaxed) > 0 || TSC_FREQ_HZ.load(Ordering::Relaxed) > 0;
    if has_clock {
        let start = uptime_us();
        while uptime_us().wrapping_sub(start) < micros {
            cpu::pause();
        }
    } else {
        let mut remaining = micros;
        while remaining > 0 {
            let chunk = remaining.min(25_000);
            pit_ch2_wait_us(chunk);
            remaining -= chunk;
        }
    }
}

/// Increments the global periodic timer tick counter (typically invoked from the BSP timer ISR).
#[inline]
pub fn increment_tick() -> u64 {
    TIMER_TICKS.fetch_add(1, Ordering::Relaxed) + 1
}

/// Returns the number of timer IRQ ticks recorded via [`increment_tick`].
#[inline]
pub fn tick_count() -> u64 {
    TIMER_TICKS.load(Ordering::Relaxed)
}
