//! x86-64 architecture support: CPUID (Sandy Bridge / AMD FX+), AVX/SSE4.2, PAT,
//! GDT/IDT, LAPIC/x2APIC, IOAPIC, HPET/TSC, SMP bootstrap, and SYSCALL/SYSRET.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::CpuInfo;
