//! x86-64 `SYSCALL`/`SYSRET` fast system-call setup (`IA32_STAR`, `IA32_LSTAR`, `IA32_FMASK`),
//! per-CPU `SWAPGS` kernel stack scratchpad, assembly entry stub, and lock-free syscall
//! dispatch table.

use crate::cpu::{self, EFER_SCE, IA32_EFER_MSR};
use crate::gdt::{KERNEL_CODE_SELECTOR, MAX_CPUS, SYSRET_USER_BASE_SELECTOR};
use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicUsize, Ordering};

// ============================================================================
// SYSCALL / SYSRET MSR Addresses & Masks
// ============================================================================

/// Ring 0/Ring 3 CS & SS segment selector base MSR (`IA32_STAR`).
pub const IA32_STAR_MSR: u32 = 0xC000_0081;
/// 64-bit `SYSCALL` target RIP entry MSR (`IA32_LSTAR`).
pub const IA32_LSTAR_MSR: u32 = 0xC000_0082;
/// 32-bit compatibility-mode `SYSCALL` entry MSR (`IA32_CSTAR`).
pub const IA32_CSTAR_MSR: u32 = 0xC000_0083;
/// `RFLAGS` bits cleared by CPU upon `SYSCALL` (`IA32_FMASK`).
pub const IA32_FMASK_MSR: u32 = 0xC000_0084;
/// Active `GS` segment base MSR (`IA32_GS_BASE`).
pub const IA32_GS_BASE_MSR: u32 = 0xC000_0101;
/// Swapped kernel `GS` segment base MSR loaded by `SWAPGS` (`IA32_KERNEL_GS_BASE`).
pub const IA32_KERNEL_GS_BASE_MSR: u32 = 0xC000_0102;

/// `RFLAGS` mask cleared on `SYSCALL`: `TF` (bit 8), `IF` (bit 9), `DF` (bit 10), `AC` (bit 18).
pub const SYSCALL_FMASK: u64 = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 18);

/// Maximum number of entries in the kernel syscall dispatch table.
pub const MAX_SYSCALLS: usize = 256;

/// Standard POSIX/Astralis error code for an unimplemented syscall number.
pub const ENOSYS: i64 = -38;

/// Standard Astralis OS syscall numbers.
pub const SYS_EXIT: usize = 0;
pub const SYS_WRITE: usize = 1;
pub const SYS_READ: usize = 2;
pub const SYS_YIELD: usize = 3;
pub const SYS_GETPID: usize = 4;
pub const SYS_UPTIME_MS: usize = 5;
pub const SYS_SLEEP_MS: usize = 6;

/// Highest canonical lower-half user-space virtual address on 4-level x86-64 paging.
pub const MAX_CANONICAL_USER_ADDR: u64 = 0x0000_7FFF_FFFF_FFFF;

/// Encodes `IA32_STAR` from `kernel_cs` (bits `47:32`) and `user_base` (bits `63:48`).
///
/// Hardware semantics:
/// - On `SYSCALL`: `CS = kernel_cs`, `SS = kernel_cs + 8`.
/// - On 64-bit `SYSRET`: `SS = (user_base + 8) | 3`, `CS = (user_base + 16) | 3`.
pub const fn encode_star(kernel_cs: u16, user_base: u16) -> u64 {
    ((user_base as u64) << 48) | ((kernel_cs as u64) << 32)
}

/// Pre-encoded `IA32_STAR` matching [`crate::gdt`]'s segment descriptor order.
pub const ASTRALIS_STAR_VALUE: u64 =
    encode_star(KERNEL_CODE_SELECTOR, SYSRET_USER_BASE_SELECTOR);

/// Returns `true` if `addr` is a canonical Ring 3 lower-half address safe for `SYSRETQ`
/// (prevents non-canonical `#GP` in Ring 0 per CVE-2012-0217).
pub const fn is_canonical_user_addr(addr: u64) -> bool {
    addr <= MAX_CANONICAL_USER_ADDR
}

// ============================================================================
// Per-CPU SYSCALL Scratchpad (`GS` Base) & Register Frame
// ============================================================================

/// Per-CPU scratchpad pointed to by `IA32_KERNEL_GS_BASE` during Ring 3 execution.
///
/// Assembly offsets in `__astralis_syscall_entry`:
/// - `gs:[0]`: `kernel_rsp`
/// - `gs:[8]`: `user_rsp`
/// - `gs:[16]`: `cpu_index`
#[repr(C, align(64))]
#[derive(Debug, Clone, Copy)]
pub struct SyscallPerCpu {
    pub kernel_rsp: u64,
    pub user_rsp: u64,
    pub cpu_index: u64,
}

impl SyscallPerCpu {
    const fn new() -> Self {
        Self {
            kernel_rsp: 0,
            user_rsp: 0,
            cpu_index: 0,
        }
    }
}

struct SyncPerCpu(UnsafeCell<[SyscallPerCpu; MAX_CPUS]>);
// Safety: Each CPU owns and accesses exclusively its own `cpu_index` slot.
unsafe impl Sync for SyncPerCpu {}

static PER_CPU_SYSCALL: SyncPerCpu = SyncPerCpu(UnsafeCell::new(
    [const { SyscallPerCpu::new() }; MAX_CPUS],
));

/// Full register frame pushed onto the kernel stack by `__astralis_syscall_entry`.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default)]
pub struct SyscallFrame {
    pub rax: u64,
    pub rdi: u64,
    pub rsi: u64,
    pub rdx: u64,
    pub r10: u64,
    pub r8: u64,
    pub r9: u64,
    pub r15: u64,
    pub r14: u64,
    pub r13: u64,
    pub r12: u64,
    pub rbx: u64,
    pub rbp: u64,
    pub user_rip: u64,
    pub user_rflags: u64,
    pub user_rsp: u64,
}

/// Decoded x86-64 SysV/Linux-style 6-argument syscall invocation parameters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SyscallArgs {
    pub nr: u64,
    pub arg0: u64,
    pub arg1: u64,
    pub arg2: u64,
    pub arg3: u64,
    pub arg4: u64,
    pub arg5: u64,
}

impl SyscallArgs {
    pub const fn from_frame(frame: &SyscallFrame) -> Self {
        Self {
            nr: frame.rax,
            arg0: frame.rdi,
            arg1: frame.rsi,
            arg2: frame.rdx,
            arg3: frame.r10,
            arg4: frame.r8,
            arg5: frame.r9,
        }
    }
}

/// Function pointer type for registered kernel syscall handlers.
pub type SyscallHandler = fn(&SyscallArgs) -> i64;

/// Lock-free atomic syscall handler table indexed by syscall number (`0..256`).
static SYSCALL_TABLE: [AtomicUsize; MAX_SYSCALLS] = [const { AtomicUsize::new(0) }; MAX_SYSCALLS];

/// Registers a handler for syscall number `nr` (`0..MAX_SYSCALLS`).
pub fn register_syscall(nr: usize, handler: SyscallHandler) -> bool {
    if nr >= MAX_SYSCALLS {
        return false;
    }
    SYSCALL_TABLE[nr].store(handler as usize, Ordering::Release);
    true
}

/// Unregisters a previously installed syscall handler.
pub fn unregister_syscall(nr: usize) -> bool {
    if nr >= MAX_SYSCALLS {
        return false;
    }
    SYSCALL_TABLE[nr].store(0, Ordering::Release);
    true
}

/// Dispatches a syscall argument bundle through the registered table, returning [`ENOSYS`]
/// when no handler is installed for `args.nr`.
pub fn dispatch_syscall(args: &SyscallArgs) -> i64 {
    let nr = args.nr as usize;
    if nr >= MAX_SYSCALLS {
        return ENOSYS;
    }
    let raw = SYSCALL_TABLE[nr].load(Ordering::Acquire);
    if raw == 0 {
        return ENOSYS;
    }
    // Safety: Only valid `SyscallHandler` function pointers are stored in `SYSCALL_TABLE`.
    let handler: SyscallHandler = unsafe { core::mem::transmute(raw) };
    handler(args)
}

/// Updates the kernel syscall stack top (`gs:[0]`) for `cpu_index` (e.g. on context switch).
pub fn set_kernel_stack(cpu_index: usize, kernel_rsp: u64) {
    if cpu_index < MAX_CPUS {
        // Safety: Each CPU updates its own per-CPU entry.
        unsafe {
            (*PER_CPU_SYSCALL.0.get())[cpu_index].kernel_rsp = kernel_rsp & !0xF;
        }
    }
}

/// Configures `IA32_EFER.SCE`, `IA32_STAR`, `IA32_LSTAR`, `IA32_CSTAR`, `IA32_FMASK`, and
/// `IA32_KERNEL_GS_BASE` on `cpu_index` (CPU 0 for BSP, `1..` for APs).
pub fn init_for_cpu(cpu_index: usize, kernel_rsp: u64) {
    assert!(cpu_index < MAX_CPUS, "cpu_index out of range");

    let slot_ptr = unsafe {
        let slot = &mut (*PER_CPU_SYSCALL.0.get())[cpu_index];
        slot.kernel_rsp = kernel_rsp & !0xF;
        slot.user_rsp = 0;
        slot.cpu_index = cpu_index as u64;
        slot as *const SyscallPerCpu as u64
    };

    unsafe {
        let efer = cpu::rdmsr(IA32_EFER_MSR);
        cpu::wrmsr(IA32_EFER_MSR, efer | EFER_SCE);
        cpu::wrmsr(IA32_STAR_MSR, ASTRALIS_STAR_VALUE);
        cpu::wrmsr(IA32_LSTAR_MSR, syscall_entry_addr());
        cpu::wrmsr(IA32_CSTAR_MSR, 0);
        cpu::wrmsr(IA32_FMASK_MSR, SYSCALL_FMASK);
        cpu::wrmsr(IA32_KERNEL_GS_BASE_MSR, slot_ptr);
        cpu::wrmsr(IA32_GS_BASE_MSR, 0);
    }
}

/// Convenience helper to initialize `SYSCALL`/`SYSRET` on the Bootstrap Processor (CPU 0).
pub fn init_bsp(kernel_rsp: u64) {
    init_for_cpu(0, kernel_rsp);
}

/// Rust dispatcher called by `__astralis_syscall_entry` with `rdi = &mut SyscallFrame`.
#[no_mangle]
pub extern "C" fn astralis_syscall_dispatch(frame: &mut SyscallFrame) -> i64 {
    if !is_canonical_user_addr(frame.user_rip) {
        return -14; // EFAULT: guard against non-canonical SYSRET RIP
    }
    let args = SyscallArgs::from_frame(frame);
    dispatch_syscall(&args)
}

// ============================================================================
// `SYSCALL` / `SYSRETQ` Assembly Entry Stub
// ============================================================================

#[cfg(target_arch = "x86_64")]
core::arch::global_asm!(
    r#"
    .section .text
    .balign 16
    .global __astralis_syscall_entry
    __astralis_syscall_entry:
        swapgs
        mov qword ptr gs:[8], rsp
        mov rsp, qword ptr gs:[0]

        push qword ptr gs:[8]   // user_rsp
        push r11                // user_rflags
        push rcx                // user_rip
        push rbp
        push rbx
        push r12
        push r13
        push r14
        push r15
        push r9
        push r8
        push r10
        push rdx
        push rsi
        push rdi
        push rax

        cld
        mov rdi, rsp
        call {dispatch}

        add rsp, 8              // keep return value in rax
        pop rdi
        pop rsi
        pop rdx
        pop r10
        pop r8
        pop r9
        pop r15
        pop r14
        pop r13
        pop r12
        pop rbx
        pop rbp
        pop rcx                 // restore user_rip
        pop r11                 // restore user_rflags

        cli
        pop rsp                 // restore user_rsp
        swapgs
        sysretq
    "#,
    dispatch = sym astralis_syscall_dispatch,
);

#[cfg(target_arch = "x86_64")]
extern "C" {
    fn __astralis_syscall_entry();
}

/// Returns the virtual address of the `__astralis_syscall_entry` assembly stub loaded into `LSTAR`.
pub fn syscall_entry_addr() -> u64 {
    #[cfg(target_arch = "x86_64")]
    {
        __astralis_syscall_entry as *const () as usize as u64
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        0
    }
}
