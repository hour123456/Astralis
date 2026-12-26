//! 256-entry 64-bit Interrupt Descriptor Table (IDT), `global_asm!` ISR stubs for all
//! 32 CPU exceptions and IRQ vectors `32..255`, detailed exception diagnostics (`#PF`,
//! `#GP`, `#DF`, `#UD` with `CR2` & error-code decoding), and lock-free IRQ dispatch.

use crate::cpu;
use crate::gdt::{
    DescriptorTablePointer, IST_DOUBLE_FAULT, IST_NMI, KERNEL_CODE_SELECTOR,
};
use crate::serial_println;
use core::cell::UnsafeCell;
use core::mem::size_of;
use core::sync::atomic::{AtomicUsize, Ordering};

/// Total number of interrupt vectors in an x86-64 IDT.
pub const IDT_ENTRIES: usize = 256;

/// First hardware/external IRQ vector (above the 32 architectural CPU exceptions).
pub const IRQ_BASE: u8 = 32;

/// Well-known Astralis OS interrupt vector assignments.
pub const VECTOR_TIMER: u8 = 32;
pub const VECTOR_KEYBOARD: u8 = 33;
pub const VECTOR_COM1: u8 = 36;
pub const VECTOR_MOUSE: u8 = 44;
pub const VECTOR_IPI_RESCHED: u8 = 0xF0;
pub const VECTOR_IPI_TLB_SHOOTDOWN: u8 = 0xF1;
pub const VECTOR_IPI_PANIC_HALT: u8 = 0xFE;
pub const VECTOR_SPURIOUS: u8 = 0xFF;

/// IDT gate type/attribute flags.
pub const GATE_PRESENT: u8 = 1 << 7;
pub const GATE_DPL_RING0: u8 = 0 << 5;
pub const GATE_DPL_RING3: u8 = 3 << 5;
pub const GATE_TYPE_INTERRUPT: u8 = 0x0E;
pub const GATE_TYPE_TRAP: u8 = 0x0F;

/// Fixed byte stride of each generated ISR entry stub in [`__astralis_isr_stubs_start`].
pub const ISR_STUB_STRIDE: usize = 16;

/// Single 16-byte 64-bit IDT gate descriptor.
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IdtEntry {
    pub offset_low: u16,
    pub selector: u16,
    pub ist: u8,
    pub type_attr: u8,
    pub offset_mid: u16,
    pub offset_high: u32,
    pub _reserved: u32,
}

impl IdtEntry {
    /// Creates a non-present zeroed IDT descriptor.
    pub const fn missing() -> Self {
        Self {
            offset_low: 0,
            selector: 0,
            ist: 0,
            type_attr: 0,
            offset_mid: 0,
            offset_high: 0,
            _reserved: 0,
        }
    }

    /// Creates a 64-bit IDT gate descriptor pointing to `handler`.
    pub const fn new(handler: u64, selector: u16, ist: u8, type_attr: u8) -> Self {
        Self {
            offset_low: (handler & 0xFFFF) as u16,
            selector,
            ist: ist & 0x07,
            type_attr,
            offset_mid: ((handler >> 16) & 0xFFFF) as u16,
            offset_high: (handler >> 32) as u32,
            _reserved: 0,
        }
    }

    /// Creates a present Ring 0 64-bit Interrupt Gate (`0x8E`) with optional IST stack index.
    pub const fn interrupt_gate(handler: u64, ist: u8) -> Self {
        Self::new(
            handler,
            KERNEL_CODE_SELECTOR,
            ist,
            GATE_PRESENT | GATE_DPL_RING0 | GATE_TYPE_INTERRUPT,
        )
    }

    /// Creates a present 64-bit Trap Gate (`0x8F` for DPL 0, `0xEF` for DPL 3).
    pub const fn trap_gate(handler: u64, dpl: u8, ist: u8) -> Self {
        let dpl_bits = (dpl & 0x03) << 5;
        Self::new(
            handler,
            KERNEL_CODE_SELECTOR,
            ist,
            GATE_PRESENT | dpl_bits | GATE_TYPE_TRAP,
        )
    }

    /// Reconstructs the 64-bit handler virtual address encoded across `offset_low/mid/high`.
    pub const fn handler_addr(&self) -> u64 {
        (self.offset_low as u64)
            | ((self.offset_mid as u64) << 16)
            | ((self.offset_high as u64) << 32)
    }

    /// Returns `true` if the Present bit (bit 7 of `type_attr`) is set.
    pub const fn is_present(&self) -> bool {
        (self.type_attr & GATE_PRESENT) != 0
    }

    /// Returns the 3-bit IST stack index (`0` = no IST, `1..=7` = TSS IST1..IST7).
    pub const fn ist_index(&self) -> u8 {
        self.ist & 0x07
    }

    /// Returns the 4-bit gate type nibble (`0xE` = interrupt gate, `0xF` = trap gate).
    pub const fn gate_type(&self) -> u8 {
        self.type_attr & 0x0F
    }

    /// Returns the 2-bit Descriptor Privilege Level (0..3).
    pub const fn dpl(&self) -> u8 {
        (self.type_attr >> 5) & 0x03
    }
}

/// Complete 256-entry 64-bit Interrupt Descriptor Table (exact 4096 bytes).
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct InterruptDescriptorTable {
    pub entries: [IdtEntry; IDT_ENTRIES],
}

impl InterruptDescriptorTable {
    /// Creates an empty IDT with all 256 descriptors marked non-present.
    pub const fn new() -> Self {
        Self {
            entries: [IdtEntry::missing(); IDT_ENTRIES],
        }
    }

    /// Returns the 10-byte `IDTR` pointer structure for `lidt`.
    pub fn pointer(&self) -> DescriptorTablePointer {
        DescriptorTablePointer {
            limit: (size_of::<Self>() - 1) as u16,
            base: self.entries.as_ptr() as u64,
        }
    }

    /// Populates all 256 IDT slots with the compiled `global_asm!` ISR stubs, assigning
    /// dedicated TSS IST stacks for `#DF` (IST1) and `#NMI` (IST2) and a trap gate for `#BP`.
    pub fn populate_default_stubs(&mut self) {
        let base = isr_stubs_base_addr();
        for vec in 0..IDT_ENTRIES {
            let stub_addr = base + (vec * ISR_STUB_STRIDE) as u64;
            self.entries[vec] = match vec {
                2 => IdtEntry::interrupt_gate(stub_addr, IST_NMI),
                3 => IdtEntry::trap_gate(stub_addr, 3, 0),
                8 => IdtEntry::interrupt_gate(stub_addr, IST_DOUBLE_FAULT),
                _ => IdtEntry::interrupt_gate(stub_addr, 0),
            };
        }
    }
}

impl Default for InterruptDescriptorTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Complete CPU register frame saved on the stack by the `global_asm!` ISR common stub.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct InterruptFrame {
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub r11: u64,
    pub r10: u64,
    pub r9: u64,
    pub r8: u64,
    pub rbp: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub rcx: u64,
    pub rbx: u64,
    pub rax: u64,
    pub vector: u64,
    pub error_code: u64,
    pub rip: u64,
    pub cs: u64,
    pub rflags: u64,
    pub rsp: u64,
    pub ss: u64,
}

/// Function pointer type for registered IRQ and exception handlers.
pub type IrqHandler = fn(&mut InterruptFrame);

/// Decoded x86-64 Page Fault (`#PF`, vector 14) error code flags.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PageFaultError {
    pub present: bool,
    pub write: bool,
    pub user: bool,
    pub reserved_write: bool,
    pub instruction_fetch: bool,
    pub protection_key: bool,
}

impl PageFaultError {
    pub const fn decode(error_code: u64) -> Self {
        Self {
            present: (error_code & (1 << 0)) != 0,
            write: (error_code & (1 << 1)) != 0,
            user: (error_code & (1 << 2)) != 0,
            reserved_write: (error_code & (1 << 3)) != 0,
            instruction_fetch: (error_code & (1 << 4)) != 0,
            protection_key: (error_code & (1 << 5)) != 0,
        }
    }
}

/// Returns the architectural mnemonic and description for CPU exception vector `0..32`.
pub const fn exception_name(vector: u8) -> &'static str {
    match vector {
        0 => "#DE Divide Error",
        1 => "#DB Debug",
        2 => "#NMI Non-Maskable Interrupt",
        3 => "#BP Breakpoint",
        4 => "#OF Overflow",
        5 => "#BR BOUND Range Exceeded",
        6 => "#UD Invalid Opcode",
        7 => "#NM Device Not Available",
        8 => "#DF Double Fault",
        9 => "Coprocessor Segment Overrun",
        10 => "#TS Invalid TSS",
        11 => "#NP Segment Not Present",
        12 => "#SS Stack-Segment Fault",
        13 => "#GP General Protection Fault",
        14 => "#PF Page Fault",
        16 => "#MF x87 Floating-Point Error",
        17 => "#AC Alignment Check",
        18 => "#MC Machine Check",
        19 => "#XM SIMD Floating-Point Exception",
        20 => "#VE Virtualization Exception",
        21 => "#CP Control Protection Exception",
        28 => "#HV Hypervisor Injection Exception",
        29 => "#VC VMM Communication Exception",
        30 => "#SX Security Exception",
        _ => "Reserved CPU Exception",
    }
}

/// Returns `true` if the x86-64 CPU hardware pushes an error code for exception `vector`.
pub const fn exception_has_error_code(vector: u8) -> bool {
    matches!(vector, 8 | 10 | 11 | 12 | 13 | 14 | 17 | 21 | 29 | 30)
}

struct SyncIdt(UnsafeCell<InterruptDescriptorTable>);
// Safety: IDT is initialized once on BSP before interrupts are enabled and then read-only.
unsafe impl Sync for SyncIdt {}

static GLOBAL_IDT: SyncIdt = SyncIdt(UnsafeCell::new(InterruptDescriptorTable::new()));

/// Lock-free atomic dispatch table for all 256 interrupt/exception vectors (safe in ISR context).
static HANDLERS: [AtomicUsize; IDT_ENTRIES] = [const { AtomicUsize::new(0) }; IDT_ENTRIES];

/// Registers a pluggable IRQ handler for interrupt vector `vector` (`32..=255`).
///
/// Returns `true` if registered, or `false` if `vector < 32` (use
/// [`register_exception_handler`] for CPU exceptions).
pub fn register_irq_handler(vector: u8, handler: IrqHandler) -> bool {
    if vector < IRQ_BASE {
        return false;
    }
    HANDLERS[vector as usize].store(handler as usize, Ordering::Release);
    true
}

/// Unregisters a previously registered IRQ handler (`32..=255`).
pub fn unregister_irq_handler(vector: u8) {
    if vector >= IRQ_BASE {
        HANDLERS[vector as usize].store(0, Ordering::Release);
    }
}

/// Registers an optional override handler for CPU exception vector `0..32`.
pub fn register_exception_handler(vector: u8, handler: IrqHandler) -> bool {
    if vector >= IRQ_BASE {
        return false;
    }
    HANDLERS[vector as usize].store(handler as usize, Ordering::Release);
    true
}

/// Unregisters an exception override handler (`0..32`).
pub fn unregister_exception_handler(vector: u8) {
    if vector < IRQ_BASE {
        HANDLERS[vector as usize].store(0, Ordering::Release);
    }
}

/// Initializes the shared 256-entry IDT with all ISR stubs and loads it via `lidt`.
pub fn init() {
    // Safety: Called during early BSP bringup before enabling interrupts.
    unsafe {
        (*GLOBAL_IDT.0.get()).populate_default_stubs();
    }
    load();
}

/// Loads the global IDT on the current CPU core (`lidt`; called on BSP and every AP).
pub fn load() {
    // Safety: `GLOBAL_IDT` lives for `'static`.
    let idtr = unsafe { (*GLOBAL_IDT.0.get()).pointer() };
    unsafe {
        load_idt(&idtr);
    }
}

/// Executes `lidt` to load the specified [`DescriptorTablePointer`].
///
/// # Safety
/// `idtr` must point to a valid, permanently mapped 64-bit IDT.
#[inline]
pub unsafe fn load_idt(idtr: &DescriptorTablePointer) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "lidt [{}]",
        in(reg) idtr,
        options(readonly, nostack, preserves_flags),
    );
    #[cfg(not(target_arch = "x86_64"))]
    let _ = idtr;
}

/// Central interrupt and exception dispatcher invoked from `global_asm!` ISR stubs.
///
/// Also directly callable from host unit tests with synthetic [`InterruptFrame`] values.
#[no_mangle]
pub extern "C" fn astralis_interrupt_dispatch(frame: &mut InterruptFrame) {
    let vec = (frame.vector & 0xFF) as usize;
    let raw_fn = HANDLERS[vec].load(Ordering::Acquire);

    if raw_fn != 0 {
        // Safety: Only valid `IrqHandler` function pointers are stored in `HANDLERS`.
        let handler: IrqHandler = unsafe { core::mem::transmute(raw_fn) };
        handler(frame);
        return;
    }

    if vec < IRQ_BASE as usize {
        handle_unhandled_exception(frame);
    } else if vec != VECTOR_SPURIOUS as usize {
        // Acknowledge unhandled external IRQ so the LAPIC doesn't stall subsequent interrupts.
        #[cfg(target_os = "none")]
        crate::apic::eoi();
    }
}

/// Prints a full register & fault diagnostic dump over COM1 serial and halts on fatal CPU faults.
fn handle_unhandled_exception(frame: &InterruptFrame) {
    let vec = frame.vector as u8;
    let name = exception_name(vec);

    // Non-fatal breakpoint trap: log and resume execution.
    if vec == 3 {
        serial_println!(
            "[EXCEPTION] {} at RIP={:#018x} RSP={:#018x}",
            name,
            frame.rip,
            frame.rsp
        );
        return;
    }

    serial_println!("\n================================================================");
    serial_println!(" ASTRALIS KERNEL CPU EXCEPTION: {} (vec={})", name, vec);
    serial_println!("================================================================");
    serial_println!(
        "  RIP    = {:#018x}   CS     = {:#06x}   RFLAGS = {:#018x}",
        frame.rip,
        frame.cs,
        frame.rflags
    );
    serial_println!(
        "  RSP    = {:#018x}   SS     = {:#06x}   ERR    = {:#018x}",
        frame.rsp,
        frame.ss,
        frame.error_code
    );

    if vec == 14 {
        let cr2 = cpu::read_cr2();
        let pf = PageFaultError::decode(frame.error_code);
        serial_println!(
            "  CR2    = {:#018x}   [#PF: present={} write={} user={} rsvd={} ifetch={} pk={}]",
            cr2,
            pf.present,
            pf.write,
            pf.user,
            pf.reserved_write,
            pf.instruction_fetch,
            pf.protection_key
        );
    } else if vec == 13 || vec == 10 || vec == 11 || vec == 12 {
        let ext = (frame.error_code & 1) != 0;
        let tbl = (frame.error_code >> 1) & 0x3;
        let sel_idx = (frame.error_code >> 3) & 0x1FFF;
        serial_println!(
            "  SEL    = index={} table={} external={}",
            sel_idx,
            tbl,
            ext
        );
    }

    serial_println!(
        "  RAX    = {:#018x}   RBX    = {:#018x}   RCX    = {:#018x}",
        frame.rax,
        frame.rbx,
        frame.rcx
    );
    serial_println!(
        "  RDX    = {:#018x}   RSI    = {:#018x}   RDI    = {:#018x}",
        frame.rdx,
        frame.rsi,
        frame.rdi
    );
    serial_println!(
        "  RBP    = {:#018x}   R8     = {:#018x}   R9     = {:#018x}",
        frame.rbp,
        frame.r8,
        frame.r9
    );
    serial_println!(
        "  R10    = {:#018x}   R11    = {:#018x}   R12    = {:#018x}",
        frame.r10,
        frame.r11,
        frame.r12
    );
    serial_println!(
        "  R13    = {:#018x}   R14    = {:#018x}   R15    = {:#018x}",
        frame.r13,
        frame.r14,
        frame.r15
    );
    serial_println!("  CR3    = {:#018x}", cpu::read_cr3());
    serial_println!("================================================================");

    panic!(
        "Fatal CPU exception {} (vector {}, err={:#x}, rip={:#x})",
        name, vec, frame.error_code, frame.rip
    );
}

// ============================================================================
// 256 Generated `global_asm!` ISR Entry Stubs + Common Save/Restore Frame
// ============================================================================

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text
    .balign 16
    .global __astralis_isr_stubs_start
    __astralis_isr_stubs_start:
    .set _astralis_vec, 0
    .rept 256
        .balign 16
        .if (_astralis_vec == 8 || _astralis_vec == 10 || _astralis_vec == 11 || _astralis_vec == 12 || _astralis_vec == 13 || _astralis_vec == 14 || _astralis_vec == 17 || _astralis_vec == 21 || _astralis_vec == 29 || _astralis_vec == 30)
            push _astralis_vec
        .else
            push 0
            push _astralis_vec
        .endif
        jmp __astralis_isr_common
        .set _astralis_vec, _astralis_vec + 1
    .endr
    .balign 16
    .global __astralis_isr_stubs_end
    __astralis_isr_stubs_end:

    .balign 16
    __astralis_isr_common:
        push rax
        push rbx
        push rcx
        push rdx
        push rsi
        push rdi
        push rbp
        push r8
        push r9
        push r10
        push r11
        push r12
        push r13
        push r14
        push r15

        cld
        mov rdi, rsp
        call {dispatch}

        pop r15
        pop r14
        pop r13
        pop r12
        pop r11
        pop r10
        pop r9
        pop r8
        pop rbp
        pop rdi
        pop rsi
        pop rdx
        pop rcx
        pop rbx
        pop rax

        add rsp, 16
        iretq
    "#,
    dispatch = sym astralis_interrupt_dispatch,
);

#[cfg(target_arch = "x86_64")]
extern "C" {
    static __astralis_isr_stubs_start: u8;
    static __astralis_isr_stubs_end: u8;
}

/// Returns the starting virtual address of the 256-entry ISR stub array.
pub fn isr_stubs_base_addr() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        core::ptr::addr_of!(__astralis_isr_stubs_start) as u64
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}

/// Returns the total byte span of all 256 generated ISR stubs (must equal `256 * 16 = 4096`).
pub fn isr_stubs_byte_len() -> usize {
    #[cfg(target_arch = "x86_64")]
    {
        let start = core::ptr::addr_of!(__astralis_isr_stubs_start) as usize;
        let end = core::ptr::addr_of!(__astralis_isr_stubs_end) as usize;
        end.saturating_sub(start)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        IDT_ENTRIES * ISR_STUB_STRIDE
    }
}
