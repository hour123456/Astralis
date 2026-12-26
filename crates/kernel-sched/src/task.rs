//! Task, process, CPU context, FXSAVE state, and x86-64 context switching primitives.

use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::mem::{align_of, offset_of, size_of};
use core::sync::atomic::{AtomicU64, Ordering};

/// Default kernel stack size allocated for newly spawned kernel tasks (16 KiB).
pub const DEFAULT_KERNEL_STACK_SIZE: usize = 16 * 1024;

/// Default RFLAGS for newly created kernel tasks: reserved bit 1 set + interrupts enabled (`IF = 1`).
pub const DEFAULT_KERNEL_RFLAGS: u64 = 0x0000_0000_0000_0202;

/// Unique identifier for a schedulable thread/task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TaskId(pub u64);

impl TaskId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for TaskId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for TaskId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

/// Unique identifier for a process owning one or more tasks/threads.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct ProcessId(pub u64);

impl ProcessId {
    /// Reserved PID for the kernel idle / system pseudo-process.
    pub const KERNEL_IDLE: Self = Self(0);

    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

impl fmt::Display for ProcessId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl From<u64> for ProcessId {
    fn from(id: u64) -> Self {
        Self(id)
    }
}

/// Lifecycle state of a task within the scheduler.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaskState {
    #[default]
    Ready = 0,
    Running = 1,
    Blocked = 2,
    Sleeping = 3,
    Terminated = 4,
}

impl TaskState {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Ready => "Ready",
            Self::Running => "Running",
            Self::Blocked => "Blocked",
            Self::Sleeping => "Sleeping",
            Self::Terminated => "Terminated",
        }
    }
}

impl fmt::Display for TaskState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Scheduling priority class ordered from lowest (`Idle`) to highest (`Realtime`).
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Priority {
    Idle = 0,
    Low = 1,
    #[default]
    Normal = 2,
    High = 3,
    Realtime = 4,
}

impl Priority {
    /// Number of priority levels.
    pub const COUNT: usize = 5;

    /// All priority classes ordered from highest to lowest.
    pub const ALL_DESC: [Self; Self::COUNT] = [
        Self::Realtime,
        Self::High,
        Self::Normal,
        Self::Low,
        Self::Idle,
    ];

    /// Array index (`0..5`) corresponding to this priority level.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Priority-weighted time slice length in timer ticks.
    pub const fn time_slice_ticks(self) -> u32 {
        match self {
            Self::Realtime => 16,
            Self::High => 8,
            Self::Normal => 4,
            Self::Low => 2,
            Self::Idle => 1,
        }
    }

    /// Relative scheduling weight for fairness and telemetry calculations.
    pub const fn weight(self) -> u32 {
        self.time_slice_ticks()
    }

    /// Starvation-prevention aging threshold in ticks for non-realtime queues.
    pub const fn aging_threshold_ticks(self) -> Option<u32> {
        match self {
            Self::Normal => Some(16),
            Self::Low => Some(32),
            Self::Realtime | Self::High | Self::Idle => None,
        }
    }

    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Realtime => "Realtime",
            Self::High => "High",
            Self::Normal => "Normal",
            Self::Low => "Low",
            Self::Idle => "Idle",
        }
    }
}

impl fmt::Display for Priority {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// 16-byte-aligned 512-byte x86-64 x87/MMX/SSE `FXSAVE`/`FXRSTOR` state area.
#[repr(C, align(16))]
#[derive(Clone, Copy)]
pub struct FxSaveArea {
    pub bytes: [u8; 512],
}

impl FxSaveArea {
    /// Creates an all-zero `FXSAVE` buffer.
    pub const fn zeroed() -> Self {
        Self { bytes: [0u8; 512] }
    }

    /// Creates a valid architectural initial SSE/x87 state safe for `FXRSTOR`:
    /// - x87 FCW (`bytes[0..2]`) = `0x037F` (all exceptions masked, 64-bit precision)
    /// - SSE MXCSR (`bytes[24..28]`) = `0x1F80` (all SIMD exceptions masked, round-to-nearest)
    pub const fn default_sse_state() -> Self {
        let mut bytes = [0u8; 512];
        // FCW = 0x037F (little-endian)
        bytes[0] = 0x7F;
        bytes[1] = 0x03;
        // MXCSR = 0x0000_1F80 (little-endian)
        bytes[24] = 0x80;
        bytes[25] = 0x1F;
        bytes[26] = 0x00;
        bytes[27] = 0x00;
        Self { bytes }
    }

    /// Reads the x87 FPU Control Word (`FCW`) at offset 0.
    pub const fn fcw(&self) -> u16 {
        u16::from_le_bytes([self.bytes[0], self.bytes[1]])
    }

    /// Reads the SSE `MXCSR` register at offset 24.
    pub const fn mxcsr(&self) -> u32 {
        u32::from_le_bytes([
            self.bytes[24],
            self.bytes[25],
            self.bytes[26],
            self.bytes[27],
        ])
    }
}

impl Default for FxSaveArea {
    fn default() -> Self {
        Self::default_sse_state()
    }
}

impl PartialEq for FxSaveArea {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
    }
}

impl Eq for FxSaveArea {}

impl fmt::Debug for FxSaveArea {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FxSaveArea")
            .field("fcw", &format_args!("{:#06x}", self.fcw()))
            .field("mxcsr", &format_args!("{:#010x}", self.mxcsr()))
            .finish()
    }
}

/// Saved x86-64 callee-saved CPU execution context plus an optional 512-byte `FXSAVE` area.
///
/// The field layout and offsets are part of the assembly ABI consumed by [`context_switch`].
#[repr(C, align(16))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuContext {
    pub rbx: u64,
    pub rbp: u64,
    pub r12: u64,
    pub r13: u64,
    pub r14: u64,
    pub r15: u64,
    pub rsp: u64,
    pub rip: u64,
    pub rflags: u64,
    /// Non-zero when `fxsave` should be saved/restored across context switches.
    pub fxsave_enabled: u64,
    /// Optional 16-byte-aligned 512-byte SSE/x87 state buffer (offset `0x50`).
    pub fxsave: FxSaveArea,
}

// Compile-time verification that Rust's layout matches the assembly offsets in `astralis_context_switch`.
const _: () = {
    assert!(align_of::<CpuContext>() == 16);
    assert!(offset_of!(CpuContext, rbx) == 0x00);
    assert!(offset_of!(CpuContext, rbp) == 0x08);
    assert!(offset_of!(CpuContext, r12) == 0x10);
    assert!(offset_of!(CpuContext, r13) == 0x18);
    assert!(offset_of!(CpuContext, r14) == 0x20);
    assert!(offset_of!(CpuContext, r15) == 0x28);
    assert!(offset_of!(CpuContext, rsp) == 0x30);
    assert!(offset_of!(CpuContext, rip) == 0x38);
    assert!(offset_of!(CpuContext, rflags) == 0x40);
    assert!(offset_of!(CpuContext, fxsave_enabled) == 0x48);
    assert!(offset_of!(CpuContext, fxsave) == 0x50);
    assert!(size_of::<FxSaveArea>() == 512);
    assert!(size_of::<CpuContext>() == 0x50 + 512);
};

impl CpuContext {
    /// Creates a zeroed context with FXSAVE disabled.
    pub const fn zeroed() -> Self {
        Self {
            rbx: 0,
            rbp: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            rsp: 0,
            rip: 0,
            rflags: DEFAULT_KERNEL_RFLAGS,
            fxsave_enabled: 0,
            fxsave: FxSaveArea::default_sse_state(),
        }
    }

    /// Initializes a context ready to start executing `entry` on a kernel stack ending at `stack_top`.
    pub const fn new_kernel(entry: usize, stack_top: usize, enable_fxsave: bool) -> Self {
        // Align stack top down to 16 bytes; keep 8 bytes reserved for SysV AMD64 call frame alignment.
        let aligned_rsp = (stack_top & !0xF).saturating_sub(8) as u64;
        Self {
            rbx: 0,
            rbp: 0,
            r12: 0,
            r13: 0,
            r14: 0,
            r15: 0,
            rsp: aligned_rsp,
            rip: entry as u64,
            rflags: DEFAULT_KERNEL_RFLAGS,
            fxsave_enabled: if enable_fxsave { 1 } else { 0 },
            fxsave: FxSaveArea::default_sse_state(),
        }
    }

    /// Returns `true` if the 512-byte FXSAVE area is enabled for this context.
    pub const fn has_fxsave(&self) -> bool {
        self.fxsave_enabled != 0
    }

    /// Enables or disables saving/restoring the 512-byte FXSAVE area on context switch.
    pub fn set_fxsave_enabled(&mut self, enabled: bool) {
        self.fxsave_enabled = if enabled { 1 } else { 0 };
        if enabled && self.fxsave.fcw() == 0 && self.fxsave.mxcsr() == 0 {
            self.fxsave = FxSaveArea::default_sse_state();
        }
    }
}

impl Default for CpuContext {
    fn default() -> Self {
        Self::zeroed()
    }
}

/// Snapshot DTO describing a task/process for Task Manager and the `ps` shell command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskInfo {
    pub pid: ProcessId,
    pub tid: TaskId,
    pub name: String,
    pub state: TaskState,
    pub priority: Priority,
    pub cpu_ticks: u64,
    pub memory_kb: u64,
    pub core_id: usize,
}

/// Internal Task Control Block (TCB) owned by the scheduler.
#[derive(Debug)]
pub struct TaskControlBlock {
    pub pid: ProcessId,
    pub tid: TaskId,
    pub name: String,
    pub state: TaskState,
    pub priority: Priority,
    pub context: CpuContext,
    pub kernel_stack: Vec<u8>,
    pub cpu_ticks: u64,
    pub slice_remaining: u32,
    pub wait_ticks: u32,
    pub memory_kb: u64,
    pub core_id: usize,
    pub affinity_mask: u64,
    pub wake_at_ms: Option<u64>,
    pub is_idle: bool,
    pub exit_code: Option<i32>,
}

impl TaskControlBlock {
    /// Creates a new kernel task with a dedicated heap-backed kernel stack.
    pub fn new_kernel(
        pid: ProcessId,
        tid: TaskId,
        name: &str,
        priority: Priority,
        entry_addr: usize,
        stack_size: usize,
        core_id: usize,
        enable_fxsave: bool,
    ) -> Self {
        let actual_stack_size = stack_size.max(4096);
        let mut kernel_stack = vec![0u8; actual_stack_size];
        let stack_top = kernel_stack.as_ptr() as usize + kernel_stack.len();

        // Place a safe halt-loop return trampoline address at the top-of-stack slot
        // so that if a kernel task function returns normally, it lands cleanly.
        let aligned_rsp = (stack_top & !0xF).saturating_sub(8);
        let base_addr = kernel_stack.as_ptr() as usize;
        if aligned_rsp >= base_addr && aligned_rsp + 8 <= stack_top {
            let offset = aligned_rsp - base_addr;
            let exit_addr = kernel_task_return_trampoline as *const () as usize as u64;
            kernel_stack[offset..offset + 8].copy_from_slice(&exit_addr.to_le_bytes());
        }

        let context = CpuContext::new_kernel(entry_addr, stack_top, enable_fxsave);
        let memory_kb = ((actual_stack_size + 1023) / 1024) as u64;

        Self {
            pid,
            tid,
            name: String::from(name),
            state: TaskState::Ready,
            priority,
            context,
            kernel_stack,
            cpu_ticks: 0,
            slice_remaining: priority.time_slice_ticks(),
            wait_ticks: 0,
            memory_kb,
            core_id,
            affinity_mask: u64::MAX,
            wake_at_ms: None,
            is_idle: false,
            exit_code: None,
        }
    }

    /// Creates a per-core idle task pinned strictly to `core_id`.
    pub fn new_idle(core_id: usize) -> Self {
        let mut name = String::from("idle/");
        push_usize_dec(&mut name, core_id);
        let affinity_mask = if core_id < 64 { 1u64 << core_id } else { u64::MAX };

        Self {
            pid: ProcessId::KERNEL_IDLE,
            tid: TaskId::new(core_id as u64),
            name,
            state: TaskState::Running,
            priority: Priority::Idle,
            context: CpuContext::zeroed(),
            kernel_stack: Vec::new(),
            cpu_ticks: 0,
            slice_remaining: Priority::Idle.time_slice_ticks(),
            wait_ticks: 0,
            memory_kb: 0,
            core_id,
            affinity_mask,
            wake_at_ms: None,
            is_idle: true,
            exit_code: None,
        }
    }

    /// Returns `true` if this task is permitted to run on `core_id`.
    pub const fn can_run_on(&self, core_id: usize) -> bool {
        core_id < 64 && (self.affinity_mask & (1u64 << core_id)) != 0
    }

    /// Produces a [`TaskInfo`] snapshot suitable for Task Manager and `ps`.
    pub fn snapshot(&self) -> TaskInfo {
        TaskInfo {
            pid: self.pid,
            tid: self.tid,
            name: self.name.clone(),
            state: self.state,
            priority: self.priority,
            cpu_ticks: self.cpu_ticks,
            memory_kb: self.memory_kb,
            core_id: self.core_id,
        }
    }
}

fn push_usize_dec(out: &mut String, mut val: usize) {
    if val == 0 {
        out.push('0');
        return;
    }
    let mut digits = [0u8; 20];
    let mut len = 0;
    while val > 0 {
        digits[len] = b'0' + (val % 10) as u8;
        val /= 10;
        len += 1;
    }
    while len > 0 {
        len -= 1;
        out.push(digits[len] as char);
    }
}

extern "C" fn kernel_task_return_trampoline() -> ! {
    loop {
        #[cfg(all(target_arch = "x86_64", not(test)))]
        unsafe {
            core::arch::asm!("hlt", options(nomem, nostack, preserves_flags));
        }
        #[cfg(any(test, not(target_arch = "x86_64")))]
        core::hint::spin_loop();
    }
}

/// Global counter tracking total executed context switches (both hardware and test mock).
static CONTEXT_SWITCH_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Returns the total number of [`context_switch`] calls executed.
pub fn context_switch_count() -> u64 {
    CONTEXT_SWITCH_COUNTER.load(Ordering::Relaxed)
}

#[cfg(all(target_arch = "x86_64", not(test)))]
core::arch::global_asm!(
    ".pushsection .text.astralis_context_switch,\"ax\",@progbits",
    ".p2align 4",
    ".global astralis_context_switch",
    "astralis_context_switch:",
    // Save callee-saved GPRs into `old` (rdi)
    "mov [rdi + 0x00], rbx",
    "mov [rdi + 0x08], rbp",
    "mov [rdi + 0x10], r12",
    "mov [rdi + 0x18], r13",
    "mov [rdi + 0x20], r14",
    "mov [rdi + 0x28], r15",
    // Save return RIP and caller RSP
    "mov rax, [rsp]",
    "mov [rdi + 0x38], rax",
    "lea rax, [rsp + 8]",
    "mov [rdi + 0x30], rax",
    // Save RFLAGS
    "pushfq",
    "pop rax",
    "mov [rdi + 0x40], rax",
    // Save optional 512-byte FXSAVE area if enabled
    "cmp qword ptr [rdi + 0x48], 0",
    "je 2f",
    "fxsave64 [rdi + 0x50]",
    "2:",
    // Restore optional 512-byte FXSAVE area from `new` (rsi) if enabled
    "cmp qword ptr [rsi + 0x48], 0",
    "je 3f",
    "fxrstor64 [rsi + 0x50]",
    "3:",
    // Switch stack to `new.rsp`
    "mov rsp, [rsi + 0x30]",
    // Restore callee-saved GPRs from `new` (rsi)
    "mov rbx, [rsi + 0x00]",
    "mov rbp, [rsi + 0x08]",
    "mov r12, [rsi + 0x10]",
    "mov r13, [rsi + 0x18]",
    "mov r14, [rsi + 0x20]",
    "mov r15, [rsi + 0x28]",
    // Stage target RIP before restoring RFLAGS
    "mov rcx, [rsi + 0x38]",
    // Restore RFLAGS using the new stack (leaves rsp intact)
    "mov rax, [rsi + 0x40]",
    "push rax",
    "popfq",
    // Jump directly to `new.rip`
    "jmp rcx",
    ".popsection",
);

#[cfg(all(target_arch = "x86_64", not(test)))]
extern "C" {
    fn astralis_context_switch(old: *mut CpuContext, new: *const CpuContext);
}

/// Switches CPU execution from `old` to `new`.
///
/// On bare-metal `x86_64` builds (`not(test)`), executes the `global_asm!` context switch saving
/// `rbx, rbp, r12..r15, rsp, rip, rflags` (and optional 512-byte `FXSAVE` area) into `old` and
/// restoring from `new`. Under host `#[cfg(test)]` (or non-x86_64 targets), executes a clean mock
/// stub so scheduler unit tests run safely on the host OS without clobbering test runner stacks.
///
/// # Safety
/// - `old` must be null or point to a valid, writable, 16-byte-aligned [`CpuContext`].
/// - `new` must be null or point to a valid, initialized, 16-byte-aligned [`CpuContext`] whose
///   `rsp` and `rip` refer to a valid stack and executable entry/resume point.
/// - Callers must release any scheduler spinlocks prior to invoking this function on bare metal.
#[inline(never)]
pub unsafe fn context_switch(old: *mut CpuContext, new: *const CpuContext) {
    if old.is_null() || new.is_null() || core::ptr::eq(old as *const CpuContext, new) {
        return;
    }

    CONTEXT_SWITCH_COUNTER.fetch_add(1, Ordering::Relaxed);

    #[cfg(all(target_arch = "x86_64", not(test)))]
    {
        astralis_context_switch(old, new);
    }

    #[cfg(any(test, not(target_arch = "x86_64")))]
    {
        // Clean host-test mock stub: touch pointers to verify validity without mutating real CPU state.
        let _old_rip = (*old).rip;
        let _new_rip = (*new).rip;
    }
}
