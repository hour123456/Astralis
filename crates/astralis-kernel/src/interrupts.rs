//! Interrupt, APIC/IOAPIC IRQ routing, lock-free PS/2 ISR queue, and SMP AP bring-up helpers.

use core::sync::atomic::{AtomicBool, Ordering};

use drivers_platform::acpi::{AcpiTables, IrqPolarity as AcpiPol, IrqTriggerMode as AcpiTrig};
use drivers_platform::ps2::{PS2_DATA_PORT, PS2_STATUS_AUX, PS2_STATUS_CMD_PORT, PS2_STATUS_OBF};
use kernel_arch::apic::{self, IrqPolarity, IrqTrigger};
use kernel_arch::cpu;
use kernel_arch::idt::{
    self, InterruptFrame, VECTOR_KEYBOARD, VECTOR_MOUSE, VECTOR_SPURIOUS, VECTOR_TIMER,
};
use kernel_arch::port::inb;
use kernel_arch::smp::{self, SmpBootConfig};
use kernel_sched::SpscChannel;

/// Periodic BSP Local APIC timer tick frequency (100 Hz = 10 ms period).
pub const BSP_TIMER_HZ: u32 = 100;

/// Lock-free single-producer/single-consumer queue carrying `(is_aux_mouse, raw_byte)`
/// captured inside IRQ1 (keyboard) and IRQ12 (mouse) handlers with zero spinlocks.
static PS2_RAW_QUEUE: SpscChannel<(bool, u8), 256> = SpscChannel::new();

/// Set to `true` once BSP LAPIC periodic timer interrupts are running.
static TIMER_IRQ_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Lock-free Local APIC timer ISR (vector 32).
fn timer_irq_handler(_frame: &mut InterruptFrame) {
    apic::increment_tick();
    apic::eoi();
}

/// Lock-free PS/2 keyboard (IRQ1 -> vector 33) and mouse (IRQ12 -> vector 44) ISR.
fn ps2_irq_handler(_frame: &mut InterruptFrame) {
    for _ in 0..16 {
        let status = inb(PS2_STATUS_CMD_PORT);
        if status == 0xFF || (status & PS2_STATUS_OBF) == 0 {
            break;
        }
        let data = inb(PS2_DATA_PORT);
        let is_aux = (status & PS2_STATUS_AUX) != 0;
        let _ = PS2_RAW_QUEUE.send((is_aux, data));
    }
    apic::eoi();
}

/// Spurious APIC interrupt handler (vector 0xFF) — architectural rule: do NOT send EOI.
fn spurious_irq_handler(_frame: &mut InterruptFrame) {}

/// Drains one queued raw PS/2 byte captured by IRQ1/IRQ12, if any.
#[inline]
pub fn pop_ps2_irq_byte() -> Option<(bool, u8)> {
    PS2_RAW_QUEUE.try_recv()
}

/// Returns `true` if the BSP LAPIC timer IRQ has been started.
#[inline]
pub fn is_timer_irq_active() -> bool {
    TIMER_IRQ_ACTIVE.load(Ordering::Relaxed)
}

/// Entry hook executed on every booted secondary Application Processor core.
fn ap_idle_loop(_cpu_index: usize) -> ! {
    cpu::sti();
    loop {
        cpu::hlt();
    }
}

/// Maps `drivers-platform`'s ACPI MADT polarity/trigger enums into `kernel-arch`'s IOAPIC enums.
fn map_acpi_irq_flags(pol: AcpiPol, trig: AcpiTrig) -> (IrqPolarity, IrqTrigger) {
    let p = match pol {
        AcpiPol::ActiveLow => IrqPolarity::ActiveLow,
        AcpiPol::ActiveHigh | AcpiPol::ConformsToBus => IrqPolarity::ActiveHigh,
    };
    let t = match trig {
        AcpiTrig::Level => IrqTrigger::Level,
        AcpiTrig::Edge | AcpiTrig::ConformsToBus => IrqTrigger::Edge,
    };
    (p, t)
}

/// Initializes APIC/x2APIC, IOAPICs, HPET/TSC/LAPIC timers, PS/2 IRQ1/IRQ12 routes,
/// and secondary SMP cores (with bounded timeouts so QEMU TCG never stalls).
///
/// Returns `(timer_calibration, x2apic_enabled, online_cores)`.
pub fn init_apic_timers_and_smp(
    acpi: Option<&AcpiTables>,
    hhdm_offset: u64,
) -> (apic::TimerCalibration, bool, usize) {
    // 1. Mask legacy 8259 dual PICs cleanly before switching to APIC/IOAPIC.
    apic::mask_pic();

    let madt = acpi.and_then(|t| t.madt.as_ref());
    let hpet = acpi.and_then(|t| t.hpet.as_ref());

    let lapic_phys = madt
        .map(|m| m.lapic_base)
        .filter(|&addr| addr != 0)
        .unwrap_or(apic::DEFAULT_LAPIC_PHYS_BASE);

    // Ensure LAPIC MMIO page is mapped Uncacheable (best-effort; HHDM already covers <4 GiB).
    let _ = kernel_mm::map_mmio(lapic_phys, 4096);

    // 2. Initialize BSP Local APIC / x2APIC.
    let x2apic = apic::init_lapic(lapic_phys, hhdm_offset);
    let bsp_lapic_id = apic::lapic_id();

    // 3. Initialize all MADT IOAPICs (or default 0xFEC0_0000 if MADT absent).
    if let Some(madt) = madt {
        for ioa in &madt.ioapics {
            if ioa.mmio_base != 0 {
                let mmio_phys = u64::from(ioa.mmio_base);
                let _ = kernel_mm::map_mmio(mmio_phys, 4096);
                let _ = apic::init_ioapic(mmio_phys, ioa.gsi_base, hhdm_offset);
            }
        }
    } else {
        let _ = kernel_mm::map_mmio(0xFEC0_0000, 4096);
        let _ = apic::init_ioapic(0xFEC0_0000, 0, hhdm_offset);
    }

    // 4. Map HPET MMIO page as Uncacheable if ACPI reported one, then calibrate timers.
    let hpet_phys = hpet.map(|h| h.base_address).filter(|&a| a != 0);
    if let Some(phys) = hpet_phys {
        let _ = kernel_mm::map_mmio(phys, 4096);
    }
    let cal = apic::calibrate_timers(hpet_phys, hhdm_offset);

    // 5. Register lock-free IDT IRQ handlers.
    idt::register_irq_handler(VECTOR_TIMER, timer_irq_handler);
    idt::register_irq_handler(VECTOR_KEYBOARD, ps2_irq_handler);
    idt::register_irq_handler(VECTOR_MOUSE, ps2_irq_handler);
    idt::register_irq_handler(VECTOR_SPURIOUS, spurious_irq_handler);

    // 6. Route PS/2 keyboard (ISA IRQ 1) and PS/2 mouse (ISA IRQ 12) via IOAPIC to BSP.
    let bsp_dest = (bsp_lapic_id & 0xFF) as u8;
    for &(isa_irq, vec) in &[(1u8, VECTOR_KEYBOARD), (12u8, VECTOR_MOUSE)] {
        let (gsi, pol, trig) = if let Some(madt) = madt {
            let (g, p, t) = madt.resolve_isa_irq(isa_irq);
            let (kp, kt) = map_acpi_irq_flags(p, t);
            (g, kp, kt)
        } else {
            (isa_irq as u32, IrqPolarity::ActiveHigh, IrqTrigger::Edge)
        };
        let _ = apic::route_irq(gsi, vec, bsp_dest, pol, trig);
    }

    // 7. Bring up SMP Application Processors safely when CR3 fits in 32-bit trampoline load.
    let cr3_phys = kernel_mm::read_cr3();
    let mut online_cores = 1usize;
    if let Some(madt) = madt {
        let apic_ids = madt.usable_apic_ids();
        if apic_ids.len() > 1 && cr3_phys < 0x1_0000_0000 {
            let cfg = SmpBootConfig {
                hhdm_offset,
                bsp_lapic_id,
                lapic_ids: &apic_ids,
                ap_stack_size: smp::DEFAULT_AP_STACK_SIZE,
                timer_hz: 0,
                timer_vector: VECTOR_TIMER,
                ap_entry: Some(ap_idle_loop),
            };
            online_cores = smp::boot_aps(&cfg).max(1);
        } else {
            smp::register_bsp(bsp_lapic_id);
        }
    } else {
        smp::register_bsp(bsp_lapic_id);
    }

    // 8. Start BSP periodic LAPIC timer (100 Hz) so `hlt` wakes cleanly every 10 ms.
    apic::start_lapic_timer_periodic(VECTOR_TIMER, BSP_TIMER_HZ);
    TIMER_IRQ_ACTIVE.store(true, Ordering::Release);

    (cal, x2apic, online_cores)
}
