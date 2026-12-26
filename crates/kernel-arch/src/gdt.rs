//! Per-CPU 64-bit Global Descriptor Table (GDT) and Task State Segment (TSS) management.
//!
//! GDT layout is specifically ordered for hardware `SYSCALL`/`SYSRET` (`IA32_STAR`):
//! - `0x00`: Null descriptor
//! - `0x08`: 64-bit Kernel Code (`DPL=0`)
//! - `0x10`: 64-bit Kernel Data (`DPL=0`)
//! - `0x18` (`0x1B` with RPL=3): 64-bit User Data (`DPL=3`)
//! - `0x20` (`0x23` with RPL=3): 64-bit User Code (`DPL=3`)
//! - `0x28`: 16-byte 64-bit TSS descriptor (spans entries 5 & 6)

use alloc::boxed::Box;
use core::cell::UnsafeCell;
use core::mem::size_of;

/// Maximum number of logical CPUs supported by per-CPU GDT/TSS tables.
pub const MAX_CPUS: usize = 64;

/// Number of CPUs backed by statically allocated `.bss` IST stacks (covers BSP + first 15 APs
/// without needing heap allocation during early boot).
const STATIC_IST_CPUS: usize = 16;

/// Size of each dedicated Interrupt Stack Table (IST) emergency stack (8 KiB).
pub const IST_STACK_SIZE: usize = 8 * 1024;

/// Kernel 64-bit code segment selector (GDT index 1, RPL 0).
pub const KERNEL_CODE_SELECTOR: u16 = 0x08;
/// Kernel 64-bit data segment selector (GDT index 2, RPL 0).
pub const KERNEL_DATA_SELECTOR: u16 = 0x10;
/// Base selector programmed into `IA32_STAR[63:48]` for `SYSRET`:
/// `SS = (0x13 + 8) | 3 = 0x1B` (User Data), `CS = (0x13 + 16) | 3 = 0x23` (User Code).
pub const SYSRET_USER_BASE_SELECTOR: u16 = 0x13;
/// User 64-bit data segment selector (GDT index 3, RPL 3).
pub const USER_DATA_SELECTOR: u16 = 0x1B;
/// User 64-bit code segment selector (GDT index 4, RPL 3).
pub const USER_CODE_SELECTOR: u16 = 0x23;
/// 64-bit Task State Segment selector (GDT index 5, RPL 0).
pub const TSS_SELECTOR: u16 = 0x28;

/// IST index 1: dedicated Double Fault (`#DF`) stack.
pub const IST_DOUBLE_FAULT: u8 = 1;
/// IST index 2: dedicated Non-Maskable Interrupt (`#NMI`) stack.
pub const IST_NMI: u8 = 2;

/// Descriptor access byte constants.
pub const ACCESS_PRESENT: u8 = 1 << 7;
pub const ACCESS_DPL_RING0: u8 = 0 << 5;
pub const ACCESS_DPL_RING3: u8 = 3 << 5;
pub const ACCESS_DESCRIPTOR_CODE_DATA: u8 = 1 << 4;
pub const ACCESS_EXECUTABLE: u8 = 1 << 3;
pub const ACCESS_RW: u8 = 1 << 1;

/// Descriptor granularity/mode flags (upper nibble of byte 6).
pub const FLAG_GRANULARITY_4K: u8 = 1 << 3;
pub const FLAG_SIZE_32: u8 = 1 << 2;
pub const FLAG_LONG_MODE: u8 = 1 << 1;

/// Standard 64-bit Kernel Code descriptor (`0x00AF_9A00_0000_FFFF`).
pub const KERNEL_CODE_DESC: u64 = encode_segment_descriptor(
    0,
    0xF_FFFF,
    ACCESS_PRESENT | ACCESS_DPL_RING0 | ACCESS_DESCRIPTOR_CODE_DATA | ACCESS_EXECUTABLE | ACCESS_RW,
    FLAG_GRANULARITY_4K | FLAG_LONG_MODE,
);

/// Standard 64-bit Kernel Data descriptor (`0x00CF_9200_0000_FFFF`).
pub const KERNEL_DATA_DESC: u64 = encode_segment_descriptor(
    0,
    0xF_FFFF,
    ACCESS_PRESENT | ACCESS_DPL_RING0 | ACCESS_DESCRIPTOR_CODE_DATA | ACCESS_RW,
    FLAG_GRANULARITY_4K | FLAG_SIZE_32,
);

/// Standard 64-bit User Data descriptor (`0x00CF_F200_0000_FFFF`).
pub const USER_DATA_DESC: u64 = encode_segment_descriptor(
    0,
    0xF_FFFF,
    ACCESS_PRESENT | ACCESS_DPL_RING3 | ACCESS_DESCRIPTOR_CODE_DATA | ACCESS_RW,
    FLAG_GRANULARITY_4K | FLAG_SIZE_32,
);

/// Standard 64-bit User Code descriptor (`0x00AF_FA00_0000_FFFF`).
pub const USER_CODE_DESC: u64 = encode_segment_descriptor(
    0,
    0xF_FFFF,
    ACCESS_PRESENT | ACCESS_DPL_RING3 | ACCESS_DESCRIPTOR_CODE_DATA | ACCESS_EXECUTABLE | ACCESS_RW,
    FLAG_GRANULARITY_4K | FLAG_LONG_MODE,
);

/// Encodes a standard 8-byte x86-64 segment descriptor from base, 20-bit limit, access, and flags.
pub const fn encode_segment_descriptor(base: u32, limit: u32, access: u8, flags: u8) -> u64 {
    let lim_lo = (limit as u64) & 0xFFFF;
    let lim_hi = ((limit as u64) >> 16) & 0x0F;
    let base_lo = (base as u64) & 0x00FF_FFFF;
    let base_hi = ((base as u64) >> 24) & 0xFF;

    lim_lo
        | (base_lo << 16)
        | ((access as u64) << 40)
        | (lim_hi << 48)
        | (((flags as u64) & 0x0F) << 52)
        | (base_hi << 56)
}

/// Encodes a 16-byte 64-bit Available TSS system descriptor as `(low_qword, high_qword)`.
pub const fn encode_tss_descriptor(base: u64, limit: u32) -> (u64, u64) {
    let lim_lo = (limit as u64) & 0xFFFF;
    let lim_hi = ((limit as u64) >> 16) & 0x0F;
    let base_lo = base & 0x00FF_FFFF;
    let base_mid = (base >> 24) & 0xFF;
    let base_hi = base >> 32;

    // Type = 0x9 (Available 64-bit TSS), S = 0, DPL = 0, Present = 1 -> 0x89.
    let access: u64 = 0x89;
    let low = lim_lo | (base_lo << 16) | (access << 40) | (lim_hi << 48) | (base_mid << 56);
    let high = base_hi;
    (low, high)
}

/// Hardware 10-byte GDTR / IDTR pointer structure loaded by `lgdt` / `lidt`.
#[repr(C, packed)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescriptorTablePointer {
    pub limit: u16,
    pub base: u64,
}

/// Hardware 64-bit Task State Segment (exact 104 bytes per Intel SDM Vol 3A Figure 7-11).
#[repr(C, packed(4))]
#[derive(Debug, Clone, Copy)]
pub struct TaskStateSegment {
    _reserved0: u32,
    /// Privilege-level stack pointers (`rsp[0]` = Ring 0 stack `RSP0`).
    pub rsp: [u64; 3],
    _reserved1: u64,
    /// Interrupt Stack Table pointers (`ist[0]` = IST1 Double Fault, `ist[1]` = IST2 NMI).
    pub ist: [u64; 7],
    _reserved2: u64,
    _reserved3: u16,
    /// Offset to I/O permission bitmap (set to `size_of::<TaskStateSegment>()` = 104 when unused).
    pub iomap_base: u16,
}

impl TaskStateSegment {
    /// Creates an empty 64-bit TSS with `iomap_base = 104`.
    pub const fn new() -> Self {
        Self {
            _reserved0: 0,
            rsp: [0; 3],
            _reserved1: 0,
            ist: [0; 7],
            _reserved2: 0,
            _reserved3: 0,
            iomap_base: size_of::<Self>() as u16,
        }
    }

    /// Sets the Ring 0 privilege stack pointer (`RSP0`).
    pub fn set_rsp0(&mut self, stack_top: u64) {
        self.rsp[0] = stack_top & !0xF;
    }

    /// Sets an Interrupt Stack Table entry (`ist_index` in `1..=7`).
    pub fn set_ist(&mut self, ist_index: u8, stack_top: u64) {
        if (1..=7).contains(&ist_index) {
            self.ist[(ist_index - 1) as usize] = stack_top & !0xF;
        }
    }
}

impl Default for TaskStateSegment {
    fn default() -> Self {
        Self::new()
    }
}

/// 7-slot 64-bit Global Descriptor Table (5 standard entries + 2-slot 16-byte TSS descriptor).
#[repr(C, align(8))]
#[derive(Debug, Clone, Copy)]
pub struct GlobalDescriptorTable {
    pub entries: [u64; 7],
}

impl GlobalDescriptorTable {
    /// Creates a GDT populated with Kernel CS/DS and User DS/CS; TSS slots are initially zero.
    pub const fn new() -> Self {
        Self {
            entries: [
                0,
                KERNEL_CODE_DESC,
                KERNEL_DATA_DESC,
                USER_DATA_DESC,
                USER_CODE_DESC,
                0,
                0,
            ],
        }
    }

    /// Writes the 16-byte 64-bit TSS descriptor for `tss` into GDT indices 5 and 6.
    pub fn set_tss(&mut self, tss: &TaskStateSegment) {
        let base = tss as *const TaskStateSegment as u64;
        let limit = (size_of::<TaskStateSegment>() - 1) as u32;
        let (low, high) = encode_tss_descriptor(base, limit);
        self.entries[5] = low;
        self.entries[6] = high;
    }

    /// Returns the 10-byte `GDTR` pointer describing this table.
    pub fn pointer(&self) -> DescriptorTablePointer {
        DescriptorTablePointer {
            limit: (core::mem::size_of_val(&self.entries) - 1) as u16,
            base: self.entries.as_ptr() as u64,
        }
    }
}

impl Default for GlobalDescriptorTable {
    fn default() -> Self {
        Self::new()
    }
}

/// Per-CPU GDT + TSS pair.
#[repr(C, align(16))]
struct PerCpuGdtTss {
    gdt: GlobalDescriptorTable,
    tss: TaskStateSegment,
}

impl PerCpuGdtTss {
    const fn new() -> Self {
        Self {
            gdt: GlobalDescriptorTable::new(),
            tss: TaskStateSegment::new(),
        }
    }
}

#[repr(C, align(16))]
struct IstStackPair {
    df_stack: [u8; IST_STACK_SIZE],
    nmi_stack: [u8; IST_STACK_SIZE],
}

impl IstStackPair {
    const fn new() -> Self {
        Self {
            df_stack: [0; IST_STACK_SIZE],
            nmi_stack: [0; IST_STACK_SIZE],
        }
    }
}

struct SyncTable<T>(UnsafeCell<T>);
// Safety: Each CPU initializes and mutates only its own `cpu_index` slot.
unsafe impl<T> Sync for SyncTable<T> {}

static PER_CPU_GDT: SyncTable<[PerCpuGdtTss; MAX_CPUS]> = SyncTable(UnsafeCell::new(
    [const { PerCpuGdtTss::new() }; MAX_CPUS],
));

static STATIC_IST_STACKS: SyncTable<[IstStackPair; STATIC_IST_CPUS]> = SyncTable(UnsafeCell::new(
    [const { IstStackPair::new() }; STATIC_IST_CPUS],
));

/// Allocates or retrieves dedicated `(ist1_double_fault_top, ist2_nmi_top)` stack tops for `cpu_index`.
fn ist_stacks_for_cpu(cpu_index: usize) -> (u64, u64) {
    if cpu_index < STATIC_IST_CPUS {
        // Safety: Each CPU index owns a disjoint `IstStackPair`.
        let pair = unsafe { &(*STATIC_IST_STACKS.0.get())[cpu_index] };
        let df_top = (pair.df_stack.as_ptr() as u64 + IST_STACK_SIZE as u64) & !0xF;
        let nmi_top = (pair.nmi_stack.as_ptr() as u64 + IST_STACK_SIZE as u64) & !0xF;
        (df_top, nmi_top)
    } else {
        let df_buf = Box::leak(alloc::vec![0u8; IST_STACK_SIZE].into_boxed_slice());
        let nmi_buf = Box::leak(alloc::vec![0u8; IST_STACK_SIZE].into_boxed_slice());
        let df_top = (df_buf.as_ptr() as u64 + IST_STACK_SIZE as u64) & !0xF;
        let nmi_top = (nmi_buf.as_ptr() as u64 + IST_STACK_SIZE as u64) & !0xF;
        (df_top, nmi_top)
    }
}

/// Initializes and loads the GDT and TSS for the Bootstrap Processor (CPU 0).
///
/// `rsp0` is the Ring 0 kernel stack top used when transitioning from Ring 3.
pub fn init_bsp(rsp0: u64) {
    init_for_cpu(0, rsp0);
}

/// Initializes and loads the per-CPU GDT and TSS for `cpu_index` (`0..MAX_CPUS`).
///
/// Populates `RSP0`, `IST1` (Double Fault stack), and `IST2` (NMI stack), loads `GDTR`,
/// reloads `CS`/`DS`/`ES`/`FS`/`GS`/`SS`, and loads the Task Register (`LTR`).
pub fn init_for_cpu(cpu_index: usize, rsp0: u64) {
    assert!(cpu_index < MAX_CPUS, "cpu_index out of range");
    let (df_top, nmi_top) = ist_stacks_for_cpu(cpu_index);

    // Safety: Each CPU initializes its own dedicated per-CPU GDT/TSS slot.
    let slot = unsafe { &mut (*PER_CPU_GDT.0.get())[cpu_index] };
    slot.tss = TaskStateSegment::new();
    slot.tss.set_rsp0(rsp0);
    slot.tss.set_ist(IST_DOUBLE_FAULT, df_top);
    slot.tss.set_ist(IST_NMI, nmi_top);

    slot.gdt = GlobalDescriptorTable::new();
    slot.gdt.set_tss(&slot.tss);

    let gdtr = slot.gdt.pointer();
    unsafe {
        load_gdt(&gdtr);
        reload_segments(KERNEL_CODE_SELECTOR, KERNEL_DATA_SELECTOR);
        load_tss(TSS_SELECTOR);
    }
}

/// Updates `RSP0` in `cpu_index`'s TSS (typically called on thread context switch).
pub fn set_rsp0(cpu_index: usize, rsp0: u64) {
    if cpu_index < MAX_CPUS {
        // Safety: Caller updates only the running CPU's TSS slot.
        unsafe {
            (*PER_CPU_GDT.0.get())[cpu_index].tss.set_rsp0(rsp0);
        }
    }
}

/// Loads a Global Descriptor Table pointer (`LGDT`).
///
/// # Safety
/// `gdtr` must reference a valid, permanently mapped GDT.
#[inline]
pub unsafe fn load_gdt(gdtr: &DescriptorTablePointer) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "lgdt [{}]",
        in(reg) gdtr,
        options(readonly, nostack, preserves_flags),
    );
    #[cfg(not(target_arch = "x86_64"))]
    let _ = gdtr;
}

/// Reloads `CS` via a 64-bit far return (`retfq`) and sets `DS`, `ES`, `FS`, `GS`, `SS` to `data_sel`.
///
/// # Safety
/// `code_sel` and `data_sel` must be valid Ring 0 selectors in the currently loaded GDT.
#[inline]
pub unsafe fn reload_segments(code_sel: u16, data_sel: u16) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "push {code}",
        "lea {tmp}, [rip + 2f]",
        "push {tmp}",
        "retfq",
        "2:",
        "mov ds, {data:x}",
        "mov es, {data:x}",
        "mov fs, {data:x}",
        "mov gs, {data:x}",
        "mov ss, {data:x}",
        code = in(reg) code_sel as u64,
        data = in(reg) data_sel as u64,
        tmp = lateout(reg) _,
        options(preserves_flags),
    );
    #[cfg(not(target_arch = "x86_64"))]
    let _ = (code_sel, data_sel);
}

/// Loads the Task Register (`LTR`) with the 64-bit TSS selector.
///
/// # Safety
/// `tss_sel` must point to a valid Available 64-bit TSS descriptor in the active GDT.
#[inline]
pub unsafe fn load_tss(tss_sel: u16) {
    #[cfg(target_arch = "x86_64")]
    core::arch::asm!(
        "ltr {0:x}",
        in(reg) tss_sel,
        options(nomem, nostack, preserves_flags),
    );
    #[cfg(not(target_arch = "x86_64"))]
    let _ = tss_sel;
}
