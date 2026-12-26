//! Multi-core x86-64 SMP Application Processor (AP) bootstrap using a real-mode trampoline
//! copied to physical `0x8000` and the Intel MP Spec LAPIC `INIT-SIPI-SIPI` sequence.
//!
//! Each secondary core is brought cleanly through 16-bit Real Mode -> 32-bit Protected Mode ->
//! 64-bit Long Mode with its own dedicated kernel stack, per-CPU GDT/TSS, shared IDT, PAT WC
//! programming, CPU SIMD/AVX/SMEP/NX features, SYSCALL MSRs, and calibrated LAPIC timer.

use crate::apic;
use crate::cpu;
use crate::gdt::{self, MAX_CPUS};
use crate::idt;
use crate::serial_println;
use crate::syscall;
use alloc::boxed::Box;
use core::ptr::{copy_nonoverlapping, read_volatile, write_volatile};
use core::sync::atomic::{fence, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Low physical page address where the AP real-mode trampoline is copied (`0x8000`).
///
/// The active kernel PML4 (`CR3`) must keep physical page `0x8000` identity-mapped while
/// [`boot_aps`] executes so APs survive enabling paging before jumping to higher-half code.
pub const AP_TRAMPOLINE_PHYS: u64 = 0x0000_8000;

/// Startup IPI (SIPI) page vector corresponding to [`AP_TRAMPOLINE_PHYS`] (`0x8000 >> 12 = 0x08`).
pub const AP_TRAMPOLINE_VECTOR: u8 = (AP_TRAMPOLINE_PHYS >> 12) as u8;

/// Fixed physical address of [`ApBootMailbox`] inside the top 256 bytes of page `0x8000`.
pub const AP_MAILBOX_PHYS: u64 = 0x0000_8F00;

/// Magic signature written to [`ApBootMailbox::magic`] (`"APBT"`).
pub const AP_MAILBOX_MAGIC: u32 = 0x4150_4254;

/// Default per-AP kernel stack size (32 KiB).
pub const DEFAULT_AP_STACK_SIZE: usize = 32 * 1024;

/// Optional kernel callback invoked on each AP after full architecture initialization.
pub type ApEntryFn = fn(cpu_index: usize) -> !;

/// Packed 6-byte 32-bit GDTR placed inside [`ApBootMailbox`] at offset `0x30` (`0x8F30`).
#[repr(C, packed)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrampolineGdtr {
    pub limit: u16,
    pub base: u32,
}

/// Shared bootstrap mailbox located at physical `0x8F00` (`AP_MAILBOX_PHYS`).
///
/// Field offsets are part of the assembly contract with `__astralis_ap_trampoline_start`:
/// - `+0x00`: `pml4_phys`
/// - `+0x08`: `stack_top`
/// - `+0x10`: `entry_virt`
/// - `+0x18`: `cpu_index`
/// - `+0x1C`: `lapic_id`
/// - `+0x20`: `ap_ready`
/// - `+0x24`: `magic`
/// - `+0x28`: `timer_hz`
/// - `+0x2C`: `timer_vector`
/// - `+0x30`: `gdtr` (6 bytes pointing to `0x8F40`)
/// - `+0x38`: `efer_bits` (`EFER.LME` | optional `EFER.NXE` matching BSP page tables)
/// - `+0x40`: `bootstrap_gdt` (4 entries: null, 32-bit code, flat data, 64-bit code)
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct ApBootMailbox {
    pub pml4_phys: u64,
    pub stack_top: u64,
    pub entry_virt: u64,
    pub cpu_index: u32,
    pub lapic_id: u32,
    pub ap_ready: u32,
    pub magic: u32,
    pub timer_hz: u32,
    pub timer_vector: u32,
    pub gdtr: TrampolineGdtr,
    pub _pad0: [u8; 2],
    pub efer_bits: u32,
    pub _pad1: u32,
    pub bootstrap_gdt: [u64; 4],
}

impl ApBootMailbox {
    /// Builds a valid bootstrap mailbox populated with the 32/64-bit transition GDT at `0x8F40`.
    pub const fn new(
        pml4_phys: u64,
        stack_top: u64,
        entry_virt: u64,
        cpu_index: u32,
        lapic_id: u32,
        timer_hz: u32,
        timer_vector: u8,
        efer_bits: u32,
    ) -> Self {
        Self {
            pml4_phys,
            stack_top,
            entry_virt,
            cpu_index,
            lapic_id,
            ap_ready: 0,
            magic: AP_MAILBOX_MAGIC,
            timer_hz,
            timer_vector: timer_vector as u32,
            gdtr: TrampolineGdtr {
                limit: (4 * 8 - 1) as u16,
                base: (AP_MAILBOX_PHYS + 0x40) as u32,
            },
            _pad0: [0; 2],
            efer_bits: efer_bits | (cpu::EFER_LME as u32),
            _pad1: 0,
            bootstrap_gdt: [
                0x0000_0000_0000_0000, // 0x00: Null
                0x00CF_9A00_0000_FFFF, // 0x08: 32-bit flat code
                0x00CF_9200_0000_FFFF, // 0x10: 32/64-bit flat data
                0x00AF_9A00_0000_FFFF, // 0x18: 64-bit flat code
            ],
        }
    }
}

/// Configuration for [`boot_aps`].
#[derive(Debug, Clone, Copy)]
pub struct SmpBootConfig<'a> {
    /// Higher-Half Direct Map offset (`0xFFFF_8000_0000_0000`).
    pub hhdm_offset: u64,
    /// LAPIC ID of the Bootstrap Processor (skipped during AP startup).
    pub bsp_lapic_id: u32,
    /// All processor LAPIC/x2APIC IDs discovered from ACPI MADT.
    pub lapic_ids: &'a [u32],
    /// Stack size in bytes allocated for each AP (defaults to [`DEFAULT_AP_STACK_SIZE`] if 0).
    pub ap_stack_size: usize,
    /// Periodic LAPIC timer frequency in Hz to start on each AP (`0` = do not start yet).
    pub timer_hz: u32,
    /// Interrupt vector for the AP LAPIC timer (e.g. [`crate::idt::VECTOR_TIMER`]).
    pub timer_vector: u8,
    /// Optional kernel entry function invoked on each AP after arch bringup completes.
    pub ap_entry: Option<ApEntryFn>,
}

static ONLINE_CPUS: AtomicUsize = AtomicUsize::new(1);
static SMP_HHDM_OFFSET: AtomicU64 = AtomicU64::new(astralis_abi::DEFAULT_HHDM_OFFSET);
static AP_ENTRY_FN: AtomicUsize = AtomicUsize::new(0);
static CPU_LAPIC_IDS: [AtomicU32; MAX_CPUS] = [const { AtomicU32::new(u32::MAX) }; MAX_CPUS];

/// Returns the number of currently online logical CPU cores (starts at `1` for BSP).
pub fn online_cpu_count() -> usize {
    ONLINE_CPUS.load(Ordering::Acquire)
}

/// Returns the maximum number of logical CPUs supported by the kernel.
pub const fn max_cpus() -> usize {
    MAX_CPUS
}

/// Maps the running core's Local APIC ID to its logical Astralis CPU index (`0..MAX_CPUS`).
pub fn current_cpu_index() -> usize {
    let my_id = apic::lapic_id();
    let count = ONLINE_CPUS.load(Ordering::Acquire).min(MAX_CPUS);
    for (idx, slot) in CPU_LAPIC_IDS.iter().enumerate().take(count) {
        if slot.load(Ordering::Relaxed) == my_id {
            return idx;
        }
    }
    0
}

/// Registers the BSP's LAPIC ID at logical CPU index 0.
pub fn register_bsp(bsp_lapic_id: u32) {
    CPU_LAPIC_IDS[0].store(bsp_lapic_id, Ordering::Release);
    ONLINE_CPUS.store(1, Ordering::Release);
}

/// Boots all secondary Application Processors listed in `config.lapic_ids` via the
/// real-mode trampoline at `0x8000` and LAPIC `INIT-SIPI-SIPI` sequence.
///
/// Returns the total count of active online CPU cores (including BSP).
pub fn boot_aps(config: &SmpBootConfig<'_>) -> usize {
    SMP_HHDM_OFFSET.store(config.hhdm_offset, Ordering::Release);
    register_bsp(config.bsp_lapic_id);

    let entry_fn_ptr = config.ap_entry.map_or(0, |f| f as usize);
    AP_ENTRY_FN.store(entry_fn_ptr, Ordering::Release);

    let trampoline = ap_trampoline_bytes();
    assert!(
        trampoline.len() <= (AP_MAILBOX_PHYS - AP_TRAMPOLINE_PHYS) as usize,
        "AP trampoline exceeds available space before 0x8F00 mailbox"
    );

    // 1. Copy the real-mode trampoline blob to physical 0x8000 via HHDM.
    let tramp_dst = config.hhdm_offset.wrapping_add(AP_TRAMPOLINE_PHYS) as *mut u8;
    unsafe {
        copy_nonoverlapping(trampoline.as_ptr(), tramp_dst, trampoline.len());
    }

    let pml4_phys = cpu::read_cr3() & !0xFFF;
    let bsp_efer = unsafe { cpu::rdmsr(cpu::IA32_EFER_MSR) };
    let ap_efer_bits = ((bsp_efer & (cpu::EFER_LME | cpu::EFER_NXE)) | cpu::EFER_LME) as u32;
    let stack_size = if config.ap_stack_size == 0 {
        DEFAULT_AP_STACK_SIZE
    } else {
        config.ap_stack_size.max(8192)
    };
    let mailbox_ptr = config.hhdm_offset.wrapping_add(AP_MAILBOX_PHYS) as *mut ApBootMailbox;

    let mut next_cpu_index: usize = 1;

    for &ap_lapic_id in config.lapic_ids {
        if ap_lapic_id == config.bsp_lapic_id {
            continue;
        }
        if next_cpu_index >= MAX_CPUS {
            break;
        }

        // Allocate a dedicated permanently live 16-byte aligned kernel stack for this AP.
        let stack_mem = Box::leak(alloc::vec![0u8; stack_size].into_boxed_slice());
        let stack_top = (stack_mem.as_ptr() as u64 + stack_size as u64) & !0xF;

        let mailbox = ApBootMailbox::new(
            pml4_phys,
            stack_top,
            ap_rust_entry as *const () as usize as u64,
            next_cpu_index as u32,
            ap_lapic_id,
            config.timer_hz,
            config.timer_vector,
            ap_efer_bits,
        );

        unsafe {
            write_volatile(mailbox_ptr, mailbox);
        }
        fence(Ordering::SeqCst);

        // Intel MP Spec INIT-SIPI-SIPI sequence:
        // 1. INIT IPI + 10 ms wait
        apic::send_init_ipi(ap_lapic_id);
        apic::busy_wait_us(10_000);

        // 2. First Startup IPI (SIPI) pointing to 0x8000 + 200 µs wait
        apic::send_startup_ipi(ap_lapic_id, AP_TRAMPOLINE_VECTOR);
        apic::busy_wait_us(200);

        // 3. Second SIPI if AP has not yet signaled readiness
        let ready_after_first = unsafe { read_volatile(&(*mailbox_ptr).ap_ready) };
        if ready_after_first == 0 {
            apic::send_startup_ipi(ap_lapic_id, AP_TRAMPOLINE_VECTOR);
        }

        // 4. Poll up to 50 ms for the AP to finish 64-bit arch init.
        let mut brought_up = false;
        for _ in 0..500 {
            if unsafe { read_volatile(&(*mailbox_ptr).ap_ready) } != 0 {
                brought_up = true;
                break;
            }
            apic::busy_wait_us(100);
        }

        if brought_up {
            CPU_LAPIC_IDS[next_cpu_index].store(ap_lapic_id, Ordering::Release);
            next_cpu_index += 1;
        } else {
            serial_println!(
                "[SMP] Timeout bringing up AP lapic_id={} (cpu_index={})",
                ap_lapic_id,
                next_cpu_index
            );
        }
    }

    let total = online_cpu_count();
    serial_println!("[SMP] Online cores: {}", total);
    total
}

/// Higher-half 64-bit Rust entry point called by the AP trampoline on each secondary core.
#[no_mangle]
extern "C" fn ap_rust_entry(cpu_index: u32, lapic_id: u32) -> ! {
    let idx = cpu_index as usize;
    let hhdm = SMP_HHDM_OFFSET.load(Ordering::Acquire);
    let mailbox_ptr = hhdm.wrapping_add(AP_MAILBOX_PHYS) as *mut ApBootMailbox;

    let (stack_top, timer_hz, timer_vec) = unsafe {
        let mb = read_volatile(mailbox_ptr);
        (mb.stack_top, mb.timer_hz, mb.timer_vector as u8)
    };

    // 1. Enable SSE/AVX/XSAVE/NX/SMEP/FSGSBASE + PAT Write-Combining on this core.
    let _ = cpu::enable_cpu_features();

    // 2. Load per-CPU GDT + TSS (with dedicated IST1/IST2 stacks) and shared IDT.
    gdt::init_for_cpu(idx, stack_top);
    idt::load();

    // 3. Configure SYSCALL/SYSRET MSRs and per-CPU GS kernel stack scratchpad.
    syscall::init_for_cpu(idx, stack_top);

    // 4. Enable Local APIC / x2APIC on this AP and optionally start its periodic timer.
    apic::init_lapic_ap();
    if timer_hz > 0 {
        apic::start_lapic_timer_periodic(timer_vec, timer_hz);
    }

    // 5. Record core online and release the BSP handshake flag.
    if idx < MAX_CPUS {
        CPU_LAPIC_IDS[idx].store(lapic_id, Ordering::Release);
    }
    ONLINE_CPUS.fetch_add(1, Ordering::SeqCst);
    fence(Ordering::SeqCst);
    unsafe {
        write_volatile(&mut (*mailbox_ptr).ap_ready, 1);
    }

    // 6. Transfer to kernel scheduler entry hook if registered, else park in low-power HLT loop.
    let hook = AP_ENTRY_FN.load(Ordering::Acquire);
    if hook != 0 {
        let entry: ApEntryFn = unsafe { core::mem::transmute(hook) };
        entry(idx)
    }

    cpu::sti();
    loop {
        cpu::hlt();
    }
}

// ============================================================================
// Position-Independent Real-Mode -> Protected-Mode -> Long-Mode AP Trampoline
// ============================================================================

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text
    .balign 16
    .global __astralis_ap_trampoline_start
    __astralis_ap_trampoline_start:
    .code16
        cli
        cld
        xor ax, ax
        mov ds, ax
        mov es, ax
        mov ss, ax

        // Load 32/64-bit transition GDTR placed by BSP at physical 0x8F30
        mov bx, 0x8F30
        lgdt [bx]

        // Enable Protected Mode (CR0.PE = 1)
        mov eax, cr0
        or eax, 1
        mov cr0, eax

        // Far jump to 32-bit protected mode (CS = 0x08) with zero linker relocations
        .byte 0xEA
        .word 0x8000 + (__astralis_ap_pm32 - __astralis_ap_trampoline_start)
        .word 0x0008

    .balign 8
    __astralis_ap_pm32:
    .code32
        mov ax, 0x10
        mov ds, ax
        mov es, ax
        mov fs, ax
        mov gs, ax
        mov ss, ax

        // Enable PAE (CR4.PAE = bit 5)
        mov eax, cr4
        or eax, 0x20
        mov cr4, eax

        // Load kernel PML4 physical address from mailbox [0x8F00]
        mov ebx, 0x8F00
        mov eax, dword ptr [ebx]
        mov cr3, eax

        // Enable IA-32e Long Mode (+ NXE if active on BSP) from mailbox [0x8F38]
        mov ecx, 0xC0000080
        rdmsr
        or eax, dword ptr [ebx + 0x38]
        wrmsr

        // Enable Paging (CR0.PG) + Write-Protect (CR0.WP) + Protected Mode (CR0.PE)
        mov eax, cr0
        or eax, 0x80010001
        mov cr0, eax

        // Far jump to 64-bit Long Mode (CS = 0x18) with zero linker relocations
        .byte 0xEA
        .long 0x8000 + (__astralis_ap_lm64 - __astralis_ap_trampoline_start)
        .word 0x0018

    .balign 8
    __astralis_ap_lm64:
    .code64
        mov ax, 0x10
        mov ds, ax
        mov es, ax
        mov fs, ax
        mov gs, ax
        mov ss, ax

        // Load AP stack and call higher-half ap_rust_entry(cpu_index, lapic_id)
        mov eax, 0x8F00
        mov rsp, qword ptr [rax + 0x08]
        and rsp, -16
        xor rbp, rbp
        mov edi, dword ptr [rax + 0x18]
        mov esi, dword ptr [rax + 0x1C]
        mov rbx, qword ptr [rax + 0x10]
        call rbx

    1:
        cli
        hlt
        jmp 1b

    .global __astralis_ap_trampoline_end
    __astralis_ap_trampoline_end:
    "#
);

#[cfg(target_arch = "x86_64")]
extern "C" {
    static __astralis_ap_trampoline_start: u8;
    static __astralis_ap_trampoline_end: u8;
}

/// Returns the raw assembled machine-code slice of the AP real-mode trampoline blob.
pub fn ap_trampoline_bytes() -> &'static [u8] {
    #[cfg(target_arch = "x86_64")]
    unsafe {
        let start = core::ptr::addr_of!(__astralis_ap_trampoline_start);
        let end = core::ptr::addr_of!(__astralis_ap_trampoline_end);
        let len = (end as usize).saturating_sub(start as usize);
        core::slice::from_raw_parts(start, len)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        &[]
    }
}
