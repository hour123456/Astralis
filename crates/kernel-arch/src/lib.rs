//! x86-64 architecture support for Astralis OS targeting Intel Sandy Bridge (2011) /
//! AMD FX (2011) and all newer x86-64 CPUs:
//! - [`port`]: Safe-wrapped port I/O (`inb`/`outb`/`inw`/`outw`/`inl`/`outl`, `io_wait`) and
//!   COM1 (`0x3F8`) serial logger with [`serial_print!`] / [`serial_println!`].
//! - [`cpu`]: CPUID topology/feature/hypervisor detection, microarchitecture classifier,
//!   SSE/AVX/XSAVE/NX/SMEP/FSGSBASE enablement, PAT Write-Combining (`IA32_PAT`), and safe
//!   thermal/frequency MSR telemetry.
//! - [`gdt`]: Per-CPU 64-bit GDT + TSS (`RSP0`, `IST1` `#DF`, `IST2` `#NMI`) ordered for `SYSRET`.
//! - [`idt`]: 256-entry 64-bit IDT, `global_asm!` ISR stubs, detailed fault dumps, and lock-free
//!   IRQ dispatch.
//! - [`apic`]: 8259 PIC masking, dual-mode Local APIC / x2APIC, IOAPIC GSI router, and
//!   HPET + PIT + Invariant TSC high-resolution timer calibration & monotonic uptime.
//! - [`smp`]: Multi-core AP bootstrap with `0x8000` real-mode trampoline and `INIT-SIPI-SIPI`.
//! - [`syscall`]: `IA32_STAR`/`LSTAR`/`FMASK` setup, `SYSCALL`/`SYSRETQ` entry stub, and
//!   lock-free syscall dispatch table.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod apic;
pub mod cpu;
pub mod gdt;
pub mod idt;
pub mod port;
pub mod smp;
pub mod syscall;

pub use astralis_abi::CpuInfo;

pub use apic::{
    busy_wait_us, calibrate_timers, eoi, init_ioapic, init_lapic, lapic_id, mask_pic, route_irq,
    start_lapic_timer_oneshot_us, start_lapic_timer_periodic, uptime_ms, uptime_us, IrqPolarity,
    IrqTrigger, TimerCalibration, TimerSource,
};
pub use cpu::{
    classify_microarch, cli, detect_cpu, detect_cpu_report, detect_hypervisor, enable_cpu_features,
    hlt, init_pat, pause, rdmsr, rdtsc, sti, without_interrupts, wrmsr, CpuDetectionReport,
    CpuFeatures, CpuMicroarch, EnabledCpuFeatures, HypervisorKind, ASTRALIS_PAT_ENTRIES,
    ASTRALIS_PAT_VALUE, IA32_PAT_MSR, PAT_INDEX_WC, PAT_INDEX_WC_ALT, PAT_TYPE_UC,
    PAT_TYPE_UC_MINUS, PAT_TYPE_WB, PAT_TYPE_WC, PAT_TYPE_WP, PAT_TYPE_WT,
};
pub use gdt::{
    DescriptorTablePointer, GlobalDescriptorTable, TaskStateSegment, IST_DOUBLE_FAULT, IST_NMI,
    KERNEL_CODE_SELECTOR, KERNEL_DATA_SELECTOR, MAX_CPUS, TSS_SELECTOR, USER_CODE_SELECTOR,
    USER_DATA_SELECTOR,
};
pub use idt::{
    register_exception_handler, register_irq_handler, unregister_irq_handler, IdtEntry,
    InterruptDescriptorTable, InterruptFrame, IrqHandler, PageFaultError, IRQ_BASE, VECTOR_COM1,
    VECTOR_KEYBOARD, VECTOR_MOUSE, VECTOR_SPURIOUS, VECTOR_TIMER,
};
pub use port::{inb, inl, inw, io_wait, outb, outl, outw, IoPort, SerialPort, COM1, COM1_PORT};
pub use smp::{
    ap_trampoline_bytes, boot_aps, current_cpu_index, online_cpu_count, ApBootMailbox,
    SmpBootConfig, AP_MAILBOX_PHYS, AP_TRAMPOLINE_PHYS, AP_TRAMPOLINE_VECTOR,
};
pub use syscall::{
    dispatch_syscall, register_syscall, unregister_syscall, SyscallArgs, SyscallFrame,
    SyscallHandler, ENOSYS,
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};
    use core::sync::atomic::{AtomicU64, Ordering};

    #[test]
    fn cpu_microarch_intel_generations() {
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x2A, "Intel(R) Core(TM) i7-2600K CPU @ 3.40GHz", None),
            CpuMicroarch::IntelSandyBridge
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x2D, "Intel(R) Xeon(R) CPU E5-2680 0 @ 2.70GHz", None),
            CpuMicroarch::IntelSandyBridge
        );
        assert!(CpuMicroarch::IntelSandyBridge.meets_baseline());

        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x3A, "", None),
            CpuMicroarch::IntelIvyBridge
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x3C, "", None),
            CpuMicroarch::IntelHaswell
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x3D, "", None),
            CpuMicroarch::IntelBroadwell
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x5E, "Intel(R) Core(TM) i7-6700K CPU @ 4.00GHz", None),
            CpuMicroarch::IntelSkylake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x9E, "", None),
            CpuMicroarch::IntelKabyCoffeeLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0xA5, "", None),
            CpuMicroarch::IntelCometLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x7E, "", None),
            CpuMicroarch::IntelIceLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0xA7, "", None),
            CpuMicroarch::IntelTigerRocketLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0x97, "", None),
            CpuMicroarch::IntelAlderLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0xB7, "13th Gen Intel(R) Core(TM) i9-13900K", None),
            CpuMicroarch::IntelRaptorLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0xAA, "", None),
            CpuMicroarch::IntelMeteorLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0xC6, "", None),
            CpuMicroarch::IntelArrowLake
        );
        assert_eq!(
            classify_microarch("GenuineIntel", 6, 0xBD, "", None),
            CpuMicroarch::IntelLunarLake
        );

        let nehalem = classify_microarch("GenuineIntel", 6, 0x1A, "", None);
        assert_eq!(nehalem, CpuMicroarch::IntelLegacy);
        assert!(!nehalem.meets_baseline());
    }

    #[test]
    fn cpu_microarch_amd_and_hypervisors() {
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x15, 0x01, "AMD FX(tm)-8150 Eight-Core Processor", None),
            CpuMicroarch::AmdBulldozer
        );
        assert!(CpuMicroarch::AmdBulldozer.meets_baseline());

        assert_eq!(
            classify_microarch("AuthenticAMD", 0x15, 0x02, "AMD FX(tm)-8350 Eight-Core Processor", None),
            CpuMicroarch::AmdPiledriver
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x15, 0x30, "", None),
            CpuMicroarch::AmdSteamroller
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x15, 0x60, "", None),
            CpuMicroarch::AmdExcavator
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x17, 0x01, "", None),
            CpuMicroarch::AmdZen1
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x17, 0x08, "", None),
            CpuMicroarch::AmdZenPlus
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x17, 0x71, "", None),
            CpuMicroarch::AmdZen2
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x19, 0x21, "", None),
            CpuMicroarch::AmdZen3
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x19, 0x61, "AMD Ryzen 9 7950X 16-Core Processor", None),
            CpuMicroarch::AmdZen4
        );
        assert_eq!(
            classify_microarch("AuthenticAMD", 0x1A, 0x01, "", None),
            CpuMicroarch::AmdZen5
        );

        let phenom = classify_microarch("AuthenticAMD", 0x10, 0x04, "", None);
        assert_eq!(phenom, CpuMicroarch::AmdLegacy);
        assert!(!phenom.meets_baseline());

        // Hypervisor signature detection
        assert_eq!(HypervisorKind::from_signature("VMwareVMware"), HypervisorKind::VMware);
        assert_eq!(HypervisorKind::from_signature("TCGTCGTCGTCG"), HypervisorKind::QemuTcg);
        assert_eq!(HypervisorKind::from_signature("KVMKVMKVM\0\0\0"), HypervisorKind::Kvm);
        assert_eq!(HypervisorKind::from_signature("Microsoft Hv"), HypervisorKind::HyperV);
        assert_eq!(HypervisorKind::from_signature("VBoxVBoxVBox"), HypervisorKind::VirtualBox);

        let qemu_cpu = classify_microarch(
            "AuthenticAMD",
            6,
            6,
            "QEMU Virtual CPU version 2.5+",
            Some(&HypervisorKind::QemuTcg),
        );
        assert_eq!(qemu_cpu, CpuMicroarch::VirtualQemu);
        assert!(qemu_cpu.meets_baseline());
    }

    #[test]
    fn cpu_cpuid_decoders_thermal_and_live_host_probe() {
        // Sandy Bridge i7-2600K signature: ExtModel=2, BaseFam=6, BaseModel=A, Stepping=7
        assert_eq!(cpu::decode_family_model_stepping(0x0002_06A7), (6, 0x2A, 7));
        // Raptor Lake i9-13900K signature: ExtModel=B, BaseFam=6, BaseModel=7, Stepping=1
        assert_eq!(cpu::decode_family_model_stepping(0x000B_0671), (6, 0xB7, 1));
        // AMD FX-8350 Piledriver: ExtFam=6, ExtModel=0, BaseFam=F, BaseModel=2, Stepping=0 -> Fam 0x15 Mod 0x02
        assert_eq!(cpu::decode_family_model_stepping(0x0060_0F20), (0x15, 0x02, 0));
        // AMD Zen 4 (Ryzen 7950X): ExtFam=A, ExtModel=6, BaseFam=F, BaseModel=1, Stepping=2 -> Fam 0x19 Mod 0x61
        assert_eq!(cpu::decode_family_model_stepping(0x00A6_0F12), (0x19, 0x61, 2));

        // Brand frequency parser
        assert_eq!(
            cpu::parse_brand_freq_mhz("Intel(R) Core(TM) i7-2600K CPU @ 3.40GHz"),
            Some(3400)
        );
        assert_eq!(
            cpu::parse_brand_freq_mhz("Intel(R) Xeon(R) CPU @ 2.6GHz"),
            Some(2600)
        );
        assert_eq!(
            cpu::parse_brand_freq_mhz("Custom CPU @ 4000MHz"),
            Some(4000)
        );
        assert_eq!(cpu::parse_brand_freq_mhz("AMD FX(tm)-8350 Eight-Core Processor"), None);

        // Intel DTS temperature MSR decoder
        let therm_valid = (1u64 << 31) | (42u64 << 16); // TjMax - 42
        let target_98 = 98u64 << 16;
        assert_eq!(cpu::decode_intel_temperature(therm_valid, target_98), Some(56));
        assert_eq!(cpu::decode_intel_temperature(therm_valid, 0), Some(58)); // default TjMax 100
        assert_eq!(cpu::decode_intel_temperature(42u64 << 16, target_98), None); // valid bit clear

        // Intel IA32_PERF_STATUS ratio decoder
        assert_eq!(cpu::decode_intel_perf_freq_mhz(34u64 << 8, 100), Some(3400));
        assert_eq!(cpu::decode_intel_perf_freq_mhz(0, 100), None);

        // Live Ring-3 CPUID probe on host Linux x86_64
        let report = detect_cpu_report();
        assert!(!report.info.vendor.is_empty());
        assert!(report.info.physical_cores >= 1);
        assert!(report.info.logical_cores >= report.info.physical_cores);
        assert!(report.features.sse2);
    }

    #[test]
    fn pat_msr_encoding_and_wc_slots() {
        // PA0=06(WB), PA1=01(WC), PA2=07(UC-), PA3=00(UC), PA4=01(WC), PA5=04(WT), PA6=05(WP), PA7=00(UC)
        assert_eq!(ASTRALIS_PAT_VALUE, 0x0005_0401_0007_0106u64);
        let decoded = cpu::decode_pat(ASTRALIS_PAT_VALUE);
        assert_eq!(decoded, ASTRALIS_PAT_ENTRIES);
        assert_eq!(decoded[0], PAT_TYPE_WB);
        assert_eq!(decoded[PAT_INDEX_WC as usize], PAT_TYPE_WC);
        assert_eq!(decoded[PAT_INDEX_WC_ALT as usize], PAT_TYPE_WC);
        assert_eq!(decoded[3], PAT_TYPE_UC);
        assert_eq!(decoded[5], PAT_TYPE_WT);
        assert_eq!(decoded[6], PAT_TYPE_WP);
        assert_eq!(decoded[7], PAT_TYPE_UC);

        // Round-trip arbitrary PAT configuration
        let custom = [0x06, 0x04, 0x07, 0x00, 0x01, 0x05, 0x01, 0x06];
        assert_eq!(cpu::decode_pat(cpu::encode_pat(custom)), custom);
    }

    #[test]
    fn gdt_and_tss_descriptor_bit_layouts() {
        assert_eq!(size_of::<TaskStateSegment>(), 104);
        assert_eq!(size_of::<DescriptorTablePointer>(), 10);
        assert_eq!(size_of::<GlobalDescriptorTable>(), 56);

        assert_eq!(gdt::KERNEL_CODE_DESC, 0x00AF_9A00_0000_FFFF);
        assert_eq!(gdt::KERNEL_DATA_DESC, 0x00CF_9200_0000_FFFF);
        assert_eq!(gdt::USER_DATA_DESC, 0x00CF_F200_0000_FFFF);
        assert_eq!(gdt::USER_CODE_DESC, 0x00AF_FA00_0000_FFFF);

        // TSS 128-bit descriptor encoding with higher-half canonical address
        let tss_addr = 0xFFFF_FFFF_8012_3456u64;
        let (low, high) = gdt::encode_tss_descriptor(tss_addr, 103);
        assert_eq!(low & 0xFFFF, 103); // limit[15:0]
        assert_eq!((low >> 16) & 0x00FF_FFFF, 0x12_3456); // base[23:0]
        assert_eq!((low >> 40) & 0xFF, 0x89); // Present | Available 64-bit TSS
        assert_eq!((low >> 56) & 0xFF, 0x80); // base[31:24]
        assert_eq!(high, 0xFFFF_FFFF); // base[63:32]

        let mut tss = TaskStateSegment::new();
        assert_eq!({ tss.iomap_base }, 104);
        tss.set_rsp0(0xFFFF_8000_0010_0007);
        tss.set_ist(IST_DOUBLE_FAULT, 0xFFFF_8000_0020_000F);
        tss.set_ist(IST_NMI, 0xFFFF_8000_0030_0000);
        assert_eq!({ tss.rsp[0] }, 0xFFFF_8000_0010_0000);
        assert_eq!({ tss.ist[0] }, 0xFFFF_8000_0020_0000);
        assert_eq!({ tss.ist[1] }, 0xFFFF_8000_0030_0000);

        let mut gdt = GlobalDescriptorTable::new();
        gdt.set_tss(&tss);
        let ptr = gdt.pointer();
        assert_eq!({ ptr.limit }, 55);
        assert_eq!({ ptr.base }, gdt.entries.as_ptr() as u64);
    }

    #[test]
    fn idt_descriptor_layouts_stubs_and_irq_dispatch() {
        assert_eq!(size_of::<IdtEntry>(), 16);
        assert_eq!(size_of::<InterruptDescriptorTable>(), 4096);
        assert_eq!(idt::isr_stubs_byte_len(), 256 * idt::ISR_STUB_STRIDE);

        let handler = 0xFFFF_FFFF_80AB_CDEFu64;
        let gate = IdtEntry::interrupt_gate(handler, IST_DOUBLE_FAULT);
        assert_eq!(gate.handler_addr(), handler);
        assert_eq!(gate.selector, KERNEL_CODE_SELECTOR);
        assert!(gate.is_present());
        assert_eq!(gate.ist_index(), IST_DOUBLE_FAULT);
        assert_eq!(gate.gate_type(), idt::GATE_TYPE_INTERRUPT);
        assert_eq!(gate.dpl(), 0);

        let bp_gate = IdtEntry::trap_gate(handler, 3, 0);
        assert_eq!(bp_gate.gate_type(), idt::GATE_TYPE_TRAP);
        assert_eq!(bp_gate.dpl(), 3);

        let mut table = InterruptDescriptorTable::new();
        table.populate_default_stubs();
        let base = idt::isr_stubs_base_addr();
        for vec in 0..256usize {
            assert!(table.entries[vec].is_present());
            assert_eq!(
                table.entries[vec].handler_addr(),
                base + (vec * idt::ISR_STUB_STRIDE) as u64
            );
        }
        assert_eq!(table.entries[2].ist_index(), IST_NMI);
        assert_eq!(table.entries[3].gate_type(), idt::GATE_TYPE_TRAP);
        assert_eq!(table.entries[3].dpl(), 3);
        assert_eq!(table.entries[8].ist_index(), IST_DOUBLE_FAULT);

        // Verify exact assembled stub prologues: push 0 (6A 00) only when CPU pushes no error code.
        let stub_bytes = unsafe {
            core::slice::from_raw_parts(base as *const u8, idt::isr_stubs_byte_len())
        };
        assert_eq!(&stub_bytes[0..2], &[0x6A, 0x00]); // #DE: dummy error code
        assert_eq!(&stub_bytes[8 * 16..8 * 16 + 2], &[0x6A, 0x08]); // #DF: CPU pushes err, stub pushes vec 8
        assert_eq!(&stub_bytes[14 * 16..14 * 16 + 2], &[0x6A, 0x0E]); // #PF: CPU pushes err, stub pushes vec 14
        assert_eq!(&stub_bytes[32 * 16..32 * 16 + 2], &[0x6A, 0x00]); // IRQ0: dummy error code

        // PageFaultError decoder
        let pf = PageFaultError::decode(0b01_0111);
        assert!(pf.present);
        assert!(pf.write);
        assert!(pf.user);
        assert!(!pf.reserved_write);
        assert!(pf.instruction_fetch);
        assert!(!pf.protection_key);

        // Lock-free IRQ handler dispatch
        static TEST_IRQ_HITS: AtomicU64 = AtomicU64::new(0);
        fn test_irq_cb(frame: &mut InterruptFrame) {
            TEST_IRQ_HITS.fetch_add(frame.vector, Ordering::SeqCst);
        }
        assert!(!register_irq_handler(14, test_irq_cb)); // exceptions rejected by register_irq_handler
        assert!(register_irq_handler(200, test_irq_cb));
        let mut frame = InterruptFrame {
            vector: 200,
            ..InterruptFrame::default()
        };
        idt::astralis_interrupt_dispatch(&mut frame);
        assert_eq!(TEST_IRQ_HITS.load(Ordering::SeqCst), 200);
        unregister_irq_handler(200);
    }

    #[test]
    fn apic_ioapic_and_timer_math() {
        // x2APIC MSR index mapping
        assert_eq!(apic::xapic_offset_to_x2apic_msr(apic::LAPIC_REG_ID), 0x802);
        assert_eq!(apic::xapic_offset_to_x2apic_msr(apic::LAPIC_REG_EOI), 0x80B);
        assert_eq!(apic::xapic_offset_to_x2apic_msr(apic::LAPIC_REG_SVR), 0x80F);
        assert_eq!(apic::xapic_offset_to_x2apic_msr(apic::LAPIC_REG_ICR_LOW), 0x830);
        assert_eq!(apic::xapic_offset_to_x2apic_msr(apic::LAPIC_REG_TIMER_INIT), 0x838);

        // IOAPIC redirection table bit layout
        let edge_hi = apic::encode_ioapic_redirection(
            VECTOR_KEYBOARD,
            0,
            IrqPolarity::ActiveHigh,
            IrqTrigger::Edge,
            false,
        );
        assert_eq!(edge_hi, VECTOR_KEYBOARD as u64);

        let level_lo_masked = apic::encode_ioapic_redirection(
            48,
            3,
            IrqPolarity::ActiveLow,
            IrqTrigger::Level,
            true,
        );
        assert_eq!(level_lo_masked & 0xFF, 48);
        assert_ne!(level_lo_masked & (1 << 13), 0); // ActiveLow
        assert_ne!(level_lo_masked & (1 << 15), 0); // Level
        assert_ne!(level_lo_masked & (1 << 16), 0); // Masked
        assert_eq!(level_lo_masked >> 56, 3); // Destination LAPIC ID

        // HPET period (fs) -> Hz conversion
        assert_eq!(apic::hpet_period_fs_to_hz(10_000_000), Some(100_000_000)); // 10 ns -> 100 MHz
        assert_eq!(apic::hpet_period_fs_to_hz(69_841_279), Some(14_318_180)); // 14.31818 MHz
        assert_eq!(apic::hpet_period_fs_to_hz(0), None);
        assert_eq!(apic::hpet_period_fs_to_hz(100_000_001), None);

        // High-precision 128-bit TSC / HPET tick scaling (no overflow even over 10 years at 4 GHz)
        let tsc_4ghz = 4_000_000_000u64;
        assert_eq!(apic::ticks_to_us(tsc_4ghz, tsc_4ghz), 1_000_000);
        assert_eq!(apic::ticks_to_ms(tsc_4ghz, tsc_4ghz), 1_000);
        let ten_years_secs = 10u64 * 365 * 86_400;
        let ten_years_ticks = tsc_4ghz * ten_years_secs;
        assert_eq!(apic::ticks_to_ms(ten_years_ticks, tsc_4ghz), ten_years_secs * 1_000);
        assert_eq!(apic::ticks_to_us(ten_years_ticks, tsc_4ghz), ten_years_secs * 1_000_000);

        // LAPIC periodic / oneshot initial count and PIT divisor math
        assert_eq!(apic::lapic_initial_count(62_500_000, 1000), 62_500); // 1000 Hz tick
        assert_eq!(apic::lapic_oneshot_count_us(62_500_000, 500), 31_250); // 500 µs delay
        assert_eq!(apic::pit_ticks_for_us(10_000), 11_931); // 10 ms on 1.193182 MHz PIT
    }

    #[test]
    fn smp_trampoline_blob_and_mailbox_offsets() {
        let blob = ap_trampoline_bytes();
        assert!(!blob.is_empty());
        assert!(blob.len() < (AP_MAILBOX_PHYS - AP_TRAMPOLINE_PHYS) as usize);
        // Real-mode entry begins with `cli` (0xFA), `cld` (0xFC).
        assert_eq!(blob[0], 0xFA);
        assert_eq!(blob[1], 0xFC);

        // Verify exact struct offsets assumed by `__astralis_ap_trampoline_start`.
        assert_eq!(offset_of!(ApBootMailbox, pml4_phys), 0x00);
        assert_eq!(offset_of!(ApBootMailbox, stack_top), 0x08);
        assert_eq!(offset_of!(ApBootMailbox, entry_virt), 0x10);
        assert_eq!(offset_of!(ApBootMailbox, cpu_index), 0x18);
        assert_eq!(offset_of!(ApBootMailbox, lapic_id), 0x1C);
        assert_eq!(offset_of!(ApBootMailbox, ap_ready), 0x20);
        assert_eq!(offset_of!(ApBootMailbox, magic), 0x24);
        assert_eq!(offset_of!(ApBootMailbox, timer_hz), 0x28);
        assert_eq!(offset_of!(ApBootMailbox, timer_vector), 0x2C);
        assert_eq!(offset_of!(ApBootMailbox, gdtr), 0x30);
        assert_eq!(offset_of!(ApBootMailbox, efer_bits), 0x38);
        assert_eq!(offset_of!(ApBootMailbox, bootstrap_gdt), 0x40);

        let mb = ApBootMailbox::new(
            0x0010_0000,
            0xFFFF_8000_0100_0000,
            0xFFFF_FFFF_8000_1234,
            1,
            2,
            100,
            32,
            (cpu::EFER_LME | cpu::EFER_NXE) as u32,
        );
        assert_eq!(mb.magic, smp::AP_MAILBOX_MAGIC);
        assert_eq!(mb.efer_bits, (cpu::EFER_LME | cpu::EFER_NXE) as u32);
        assert_eq!({ mb.gdtr.limit }, 31);
        assert_eq!({ mb.gdtr.base }, 0x8F40);
        assert_eq!(AP_TRAMPOLINE_VECTOR, 0x08);
    }

    #[test]
    fn syscall_star_fmask_and_dispatch_table() {
        assert_eq!(size_of::<SyscallFrame>(), 128);
        let star = syscall::ASTRALIS_STAR_VALUE;
        let kcs = ((star >> 32) & 0xFFFF) as u16;
        let ubase = ((star >> 48) & 0xFFFF) as u16;

        // SYSCALL hardware selector derivation
        assert_eq!(kcs, KERNEL_CODE_SELECTOR);
        assert_eq!(kcs + 8, KERNEL_DATA_SELECTOR);
        // 64-bit SYSRET hardware selector derivation
        assert_eq!((ubase + 8) | 3, USER_DATA_SELECTOR);
        assert_eq!((ubase + 16) | 3, USER_CODE_SELECTOR);

        // FMASK clears TF, IF, DF
        assert_ne!(syscall::SYSCALL_FMASK & (1 << 8), 0);
        assert_ne!(syscall::SYSCALL_FMASK & (1 << 9), 0);
        assert_ne!(syscall::SYSCALL_FMASK & (1 << 10), 0);

        // Canonical Ring-3 RIP validation
        assert!(syscall::is_canonical_user_addr(0x0000_0000_0040_1000));
        assert!(syscall::is_canonical_user_addr(0x0000_7FFF_FFFF_FFFF));
        assert!(!syscall::is_canonical_user_addr(0x0000_8000_0000_0000));
        assert!(!syscall::is_canonical_user_addr(0xFFFF_8000_0000_0000));

        // Syscall dispatch table
        fn test_add(args: &SyscallArgs) -> i64 {
            (args.arg0 + args.arg1) as i64
        }
        assert!(register_syscall(250, test_add));
        let mut frame = SyscallFrame {
            rax: 250,
            rdi: 19,
            rsi: 23,
            user_rip: 0x0000_0000_0040_0000,
            ..SyscallFrame::default()
        };
        assert_eq!(syscall::astralis_syscall_dispatch(&mut frame), 42);

        // Non-canonical RIP rejected
        frame.user_rip = 0x0000_8000_0000_0000;
        assert_eq!(syscall::astralis_syscall_dispatch(&mut frame), -14);

        // Unregistered syscall returns ENOSYS
        assert!(unregister_syscall(250));
        assert_eq!(
            dispatch_syscall(&SyscallArgs {
                nr: 250,
                ..SyscallArgs::default()
            }),
            ENOSYS
        );
    }

    #[test]
    fn port_uart_baud_divisors() {
        assert_eq!(port::uart_baud_divisor(115_200), Some(1));
        assert_eq!(port::uart_baud_divisor(57_600), Some(2));
        assert_eq!(port::uart_baud_divisor(38_400), Some(3));
        assert_eq!(port::uart_baud_divisor(9_600), Some(12));
        assert_eq!(port::uart_baud_divisor(0), None);
        assert_eq!(port::uart_baud_divisor(230_400), None);
    }
}
