//! Multi-core preemptive SMP scheduler with per-CPU priority runqueues, priority-weighted
//! round-robin preemption with starvation-free aging, work-stealing load balancing,
//! millisecond sleep queue, and real-time per-core CPU utilization telemetry.

use alloc::boxed::Box;
use alloc::collections::{BTreeMap, BTreeSet, VecDeque};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};

use astralis_abi::SpinLock;

use crate::task::{
    context_switch, CpuContext, Priority, ProcessId, TaskControlBlock, TaskId, TaskInfo, TaskState,
    DEFAULT_KERNEL_STACK_SIZE,
};

/// Maximum number of logical CPU cores supported by the SMP scheduler.
pub const MAX_CPUS: usize = 64;

/// Number of rolling samples retained per CPU core for Task Manager's live CPU graph.
pub const CPU_HISTORY_LEN: usize = 60;

/// Default interval in milliseconds between consecutive CPU utilization history samples.
pub const DEFAULT_SAMPLE_INTERVAL_MS: u64 = 1000;

/// Number of timer ticks on core 0 between active multi-core load-balance passes.
const REBALANCE_INTERVAL_TICKS: u64 = 16;

/// Deferred context-switch descriptor returned by scheduler transitions so callers can
/// drop scheduler locks before executing [`SwitchPlan::execute`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SwitchPlan {
    pub core_id: usize,
    /// Outgoing task ID (`None` if switching away from the core's idle task).
    pub from_tid: Option<TaskId>,
    /// Incoming task ID (`None` if switching to the core's idle task).
    pub to_tid: Option<TaskId>,
    pub old_ctx: *mut CpuContext,
    pub new_ctx: *const CpuContext,
}

// SAFETY: `old_ctx` and `new_ctx` point to stable heap-allocated `Box<TaskControlBlock>`
// contexts owned by the scheduler.
unsafe impl Send for SwitchPlan {}

impl SwitchPlan {
    /// Executes the hardware (or test-mock) context switch described by this plan.
    ///
    /// # Safety
    /// Caller must ensure no scheduler spinlock is currently held on this CPU and that
    /// `old_ctx` / `new_ctx` remain live until the switch completes.
    #[inline]
    pub unsafe fn execute(self) {
        context_switch(self.old_ctx, self.new_ctx);
    }
}

/// Snapshot of real-time per-core CPU utilization and scheduling counters for Task Manager.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoreTelemetrySnapshot {
    pub core_id: usize,
    pub usage_percent: u8,
    pub history: [u8; CPU_HISTORY_LEN],
    pub samples_recorded: u64,
    pub total_ticks: u64,
    pub busy_ticks: u64,
    pub idle_ticks: u64,
    pub context_switches: u64,
    pub runnable_count: usize,
    pub current_tid: Option<TaskId>,
}

/// Rolling per-core CPU utilization tracker (60-sample circular history buffer).
#[derive(Debug, Clone)]
struct CoreTelemetry {
    sample_interval_ms: u64,
    last_sample_ms: u64,
    window_busy_ticks: u64,
    window_total_ticks: u64,
    last_usage_percent: u8,
    history: [u8; CPU_HISTORY_LEN],
    history_head: usize,
    samples_recorded: u64,
    total_ticks: u64,
    busy_ticks: u64,
    idle_ticks: u64,
    context_switches: u64,
}

impl CoreTelemetry {
    fn new(sample_interval_ms: u64) -> Self {
        Self {
            sample_interval_ms: sample_interval_ms.max(1),
            last_sample_ms: 0,
            window_busy_ticks: 0,
            window_total_ticks: 0,
            last_usage_percent: 0,
            history: [0u8; CPU_HISTORY_LEN],
            history_head: 0,
            samples_recorded: 0,
            total_ticks: 0,
            busy_ticks: 0,
            idle_ticks: 0,
            context_switches: 0,
        }
    }

    fn record_tick(&mut self, busy: bool, now_ms: u64) {
        self.total_ticks = self.total_ticks.saturating_add(1);
        self.window_total_ticks = self.window_total_ticks.saturating_add(1);
        if busy {
            self.busy_ticks = self.busy_ticks.saturating_add(1);
            self.window_busy_ticks = self.window_busy_ticks.saturating_add(1);
        } else {
            self.idle_ticks = self.idle_ticks.saturating_add(1);
        }

        if now_ms.saturating_sub(self.last_sample_ms) >= self.sample_interval_ms {
            self.commit_sample(now_ms);
        }
    }

    fn commit_sample(&mut self, now_ms: u64) -> u8 {
        let pct = if self.window_total_ticks > 0 {
            compute_percent(self.window_busy_ticks, self.window_total_ticks)
        } else {
            self.last_usage_percent
        };
        self.last_usage_percent = pct;
        self.history[self.history_head] = pct;
        self.history_head = (self.history_head + 1) % CPU_HISTORY_LEN;
        self.samples_recorded = self.samples_recorded.saturating_add(1);
        self.window_busy_ticks = 0;
        self.window_total_ticks = 0;
        self.last_sample_ms = now_ms;
        pct
    }

    /// Returns live CPU usage percentage (`0..=100`), incorporating the in-progress sample window.
    fn current_usage_percent(&self) -> u8 {
        if self.window_total_ticks > 0 {
            compute_percent(self.window_busy_ticks, self.window_total_ticks)
        } else {
            self.last_usage_percent
        }
    }

    /// Returns the 60-sample rolling history ordered chronologically (`[0]` = oldest, `[59]` = newest).
    fn history_chronological(&self) -> [u8; CPU_HISTORY_LEN] {
        let mut out = [0u8; CPU_HISTORY_LEN];
        let mut i = 0;
        while i < CPU_HISTORY_LEN {
            out[i] = self.history[(self.history_head + i) % CPU_HISTORY_LEN];
            i += 1;
        }
        out
    }
}

#[inline]
fn compute_percent(busy: u64, total: u64) -> u8 {
    if total == 0 {
        return 0;
    }
    let rounded = (busy.saturating_mul(100).saturating_add(total / 2)) / total;
    rounded.min(100) as u8
}

/// Per-CPU runqueue state, idle thread, and telemetry counters.
struct PerCpuRunQueue {
    core_id: usize,
    idle_task: Box<TaskControlBlock>,
    /// Currently running non-idle task (`None` means `idle_task` is executing).
    current: Option<TaskId>,
    /// Effective priority of `current` for the active quantum (elevated during anti-starvation boost).
    current_effective_priority: Priority,
    /// FIFO queues indexed by `Priority::index()` (`Idle` slot unused; `Low..=Realtime` active).
    queues: [VecDeque<TaskId>; Priority::COUNT],
    telemetry: CoreTelemetry,
}

impl PerCpuRunQueue {
    fn new(core_id: usize, sample_interval_ms: u64) -> Self {
        Self {
            core_id,
            idle_task: Box::new(TaskControlBlock::new_idle(core_id)),
            current: None,
            current_effective_priority: Priority::Idle,
            queues: [
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
                VecDeque::new(),
            ],
            telemetry: CoreTelemetry::new(sample_interval_ms),
        }
    }

    fn queued_len(&self) -> usize {
        self.queues.iter().map(VecDeque::len).sum()
    }

    /// Total runnable load on this core (queued ready tasks + 1 if currently running a non-idle task).
    fn load(&self) -> usize {
        self.queued_len() + usize::from(self.current.is_some())
    }

    fn push_ready(&mut self, tid: TaskId, priority: Priority) {
        let q = &mut self.queues[priority.index()];
        if !q.contains(&tid) {
            q.push_back(tid);
        }
    }

    fn remove_from_queues(&mut self, tid: TaskId) -> bool {
        for q in &mut self.queues {
            if let Some(pos) = q.iter().position(|&id| id == tid) {
                q.remove(pos);
                return true;
            }
        }
        false
    }

    fn highest_ready_priority(&self) -> Option<Priority> {
        for &prio in &Priority::ALL_DESC {
            if prio == Priority::Idle {
                continue;
            }
            if !self.queues[prio.index()].is_empty() {
                return Some(prio);
            }
        }
        None
    }
}

/// Multi-core preemptive SMP scheduler managing up to 64 CPUs, task lifecycles,
/// sleep deadlines, work-stealing load balancing, and real-time CPU utilization graphs.
pub struct Scheduler {
    cpus: Vec<PerCpuRunQueue>,
    tasks: BTreeMap<TaskId, Box<TaskControlBlock>>,
    /// Min-ordered sleep deadlines `(wake_at_ms, tid)`.
    sleep_queue: BTreeSet<(u64, TaskId)>,
    next_pid: u64,
    next_tid: u64,
    uptime_ms: u64,
    work_steals: u64,
    rebalance_migrations: u64,
    default_fxsave: bool,
    sample_interval_ms: u64,
}

impl Scheduler {
    /// Creates a new multi-core scheduler initialized for `core_count` logical CPUs (`1..=64`).
    pub fn new(core_count: usize) -> Self {
        let count = core_count.clamp(1, MAX_CPUS);
        let mut cpus = Vec::with_capacity(count);
        for core_id in 0..count {
            cpus.push(PerCpuRunQueue::new(core_id, DEFAULT_SAMPLE_INTERVAL_MS));
        }

        Self {
            cpus,
            tasks: BTreeMap::new(),
            sleep_queue: BTreeSet::new(),
            next_pid: 1,
            next_tid: 1,
            uptime_ms: 0,
            work_steals: 0,
            rebalance_migrations: 0,
            default_fxsave: true,
            sample_interval_ms: DEFAULT_SAMPLE_INTERVAL_MS,
        }
    }

    /// Re-initializes the scheduler in-place for `core_count` CPUs.
    pub fn init(&mut self, core_count: usize) {
        *self = Self::new(core_count);
    }

    /// Returns the number of online logical CPU cores managed by this scheduler.
    pub fn core_count(&self) -> usize {
        self.cpus.len()
    }

    /// Returns the latest monotonic kernel uptime timestamp observed via timer ticks.
    pub const fn uptime_ms(&self) -> u64 {
        self.uptime_ms
    }

    /// Returns total work-stealing transfers performed across cores.
    pub const fn work_steals(&self) -> u64 {
        self.work_steals
    }

    /// Returns total tasks migrated during periodic rebalancing passes.
    pub const fn rebalance_migrations(&self) -> u64 {
        self.rebalance_migrations
    }

    /// Configures whether newly spawned kernel tasks enable 512-byte FXSAVE context preservation.
    pub fn set_default_fxsave(&mut self, enabled: bool) {
        self.default_fxsave = enabled;
    }

    /// Configures the per-core CPU utilization history sampling period in milliseconds.
    pub fn set_sample_interval_ms(&mut self, interval_ms: u64) {
        let clamped = interval_ms.max(1);
        self.sample_interval_ms = clamped;
        for cpu in &mut self.cpus {
            cpu.telemetry.sample_interval_ms = clamped;
        }
    }

    /// Spawns a new kernel process + primary thread and places it onto the least-loaded core.
    pub fn spawn_kernel_task(&mut self, name: &str, priority: Priority, entry: fn()) -> TaskId {
        let entry_addr = entry as usize;
        self.spawn_task_with_options(
            name,
            None,
            priority,
            entry_addr,
            DEFAULT_KERNEL_STACK_SIZE,
            u64::MAX,
        )
    }

    /// Spawns an additional kernel thread inside an existing `ProcessId`.
    pub fn spawn_thread(
        &mut self,
        pid: ProcessId,
        name: &str,
        priority: Priority,
        entry: fn(),
    ) -> TaskId {
        let entry_addr = entry as usize;
        self.spawn_task_with_options(
            name,
            Some(pid),
            priority,
            entry_addr,
            DEFAULT_KERNEL_STACK_SIZE,
            u64::MAX,
        )
    }

    /// Spawns a task with explicit process ID, raw entry address, stack size, and CPU affinity mask.
    pub fn spawn_task_with_options(
        &mut self,
        name: &str,
        existing_pid: Option<ProcessId>,
        priority: Priority,
        entry_addr: usize,
        stack_size: usize,
        affinity_mask: u64,
    ) -> TaskId {
        let effective_priority = if priority == Priority::Idle {
            Priority::Low
        } else {
            priority
        };
        let pid = existing_pid.unwrap_or_else(|| {
            let p = ProcessId::new(self.next_pid);
            self.next_pid = self.next_pid.saturating_add(1);
            p
        });
        let tid = TaskId::new(self.next_tid);
        self.next_tid = self.next_tid.saturating_add(1);

        let mask = if affinity_mask == 0 { u64::MAX } else { affinity_mask };
        let target_core = self.select_least_loaded_core(mask);

        let mut tcb = Box::new(TaskControlBlock::new_kernel(
            pid,
            tid,
            name,
            effective_priority,
            entry_addr,
            stack_size,
            target_core,
            self.default_fxsave,
        ));
        tcb.affinity_mask = mask;

        self.tasks.insert(tid, tcb);
        self.cpus[target_core].push_ready(tid, effective_priority);
        tid
    }

    /// Updates a task's tracked memory footprint in KiB (e.g., when mapping heap/user pages).
    pub fn set_task_memory_kb(&mut self, tid: TaskId, memory_kb: u64) -> bool {
        if let Some(task) = self.tasks.get_mut(&tid) {
            task.memory_kb = memory_kb;
            true
        } else {
            false
        }
    }

    /// Restricts a task's CPU affinity bitmask (bit `i` allows core `i`).
    pub fn set_task_affinity(&mut self, tid: TaskId, affinity_mask: u64) -> bool {
        if affinity_mask == 0 {
            return false;
        }
        let Some(task) = self.tasks.get_mut(&tid) else {
            return false;
        };
        task.affinity_mask = affinity_mask;
        let current_core = task.core_id;
        let state = task.state;
        let prio = task.priority;

        // If the task is Ready on a core no longer permitted by the new mask, migrate immediately.
        if state == TaskState::Ready && !task.can_run_on(current_core) {
            self.cpus[current_core].remove_from_queues(tid);
            let new_core = self.select_least_loaded_core(affinity_mask);
            if let Some(t) = self.tasks.get_mut(&tid) {
                t.core_id = new_core;
            }
            self.cpus[new_core].push_ready(tid, prio);
        }
        true
    }

    /// Dispatches the highest-priority ready task onto an idle core immediately without waiting
    /// for a timer tick.
    pub fn dispatch_core(&mut self, core_id: usize) -> Option<SwitchPlan> {
        if core_id >= self.cpus.len() || self.cpus[core_id].current.is_some() {
            return None;
        }
        let (next_tid, eff_prio) = self.pick_next_for_core(core_id)?;
        Some(self.activate_task(core_id, None, Some((next_tid, eff_prio))))
    }

    /// Handles a periodic hardware timer tick on `core_id` at monotonic timestamp `now_ms`.
    ///
    /// Performs sleeper wakeups, tick & CPU utilization accounting, anti-starvation aging,
    /// priority preemption, round-robin quantum rotation, and work-stealing load balance.
    /// Returns `Some(SwitchPlan)` if `core_id` should switch execution contexts.
    pub fn on_timer_tick(&mut self, core_id: usize, now_ms: u64) -> Option<SwitchPlan> {
        if core_id >= self.cpus.len() {
            return None;
        }

        if now_ms > self.uptime_ms {
            self.uptime_ms = now_ms;
        }

        // 1. Wake any sleeping tasks whose deadline has elapsed.
        self.wake_expired_sleepers(now_ms);

        // 2. Account the tick that just elapsed on this core.
        let current_tid = self.cpus[core_id].current;
        let is_busy = current_tid.is_some();
        self.cpus[core_id].telemetry.record_tick(is_busy, now_ms);

        if let Some(tid) = current_tid {
            if let Some(task) = self.tasks.get_mut(&tid) {
                task.cpu_ticks = task.cpu_ticks.saturating_add(1);
                task.slice_remaining = task.slice_remaining.saturating_sub(1);
            }
        } else {
            self.cpus[core_id].idle_task.cpu_ticks =
                self.cpus[core_id].idle_task.cpu_ticks.saturating_add(1);
        }

        // 3. Age waiting Normal/Low tasks on this core to guarantee starvation freedom.
        self.age_waiting_tasks(core_id);

        // 4. Periodically rebalance queued load across cores on core 0.
        if core_id == 0
            && self.cpus.len() > 1
            && self.cpus[0].telemetry.total_ticks % REBALANCE_INTERVAL_TICKS == 0
        {
            self.rebalance();
        }

        // 5. Select the next task to run on `core_id`.
        match current_tid {
            None => {
                // Currently idle: check local queues or steal work from another core.
                let next = self.pick_next_for_core(core_id)?;
                Some(self.activate_task(core_id, None, Some(next)))
            }
            Some(cur_tid) => {
                let (cur_state, cur_prio, cur_slice) = match self.tasks.get(&cur_tid) {
                    Some(t) => (t.state, t.priority, t.slice_remaining),
                    None => (TaskState::Terminated, Priority::Idle, 0),
                };

                // If the running task was terminated, blocked, or put to sleep externally, switch out.
                if cur_state != TaskState::Running {
                    let next = self.pick_next_for_core(core_id);
                    return Some(self.activate_task(core_id, Some(cur_tid), next));
                }

                let cur_eff_prio = self.cpus[core_id].current_effective_priority;
                let highest_ready = self.cpus[core_id].highest_ready_priority();

                // Immediate preemption if a strictly higher-priority task is waiting.
                let higher_preempt = highest_ready.is_some_and(|p| p > cur_eff_prio);
                let quantum_expired = cur_slice == 0;

                if !higher_preempt && !quantum_expired {
                    return None;
                }

                // Re-enqueue the outgoing task at the back of its own priority queue.
                if let Some(task) = self.tasks.get_mut(&cur_tid) {
                    task.state = TaskState::Ready;
                    task.wait_ticks = 0;
                    task.slice_remaining = cur_prio.time_slice_ticks();
                }
                self.cpus[core_id].push_ready(cur_tid, cur_prio);
                self.cpus[core_id].current = None;

                let next = self.pick_next_for_core(core_id);
                match next {
                    Some((next_tid, eff_prio)) if next_tid == cur_tid => {
                        // Same task selected again: resume without context-switch overhead.
                        if let Some(task) = self.tasks.get_mut(&cur_tid) {
                            task.state = TaskState::Running;
                            task.wait_ticks = 0;
                            task.slice_remaining = task.priority.time_slice_ticks();
                        }
                        self.cpus[core_id].current = Some(cur_tid);
                        self.cpus[core_id].current_effective_priority = eff_prio;
                        None
                    }
                    other => Some(self.activate_task(core_id, Some(cur_tid), other)),
                }
            }
        }
    }

    /// Cooperatively yields the currently running task on `core_id`, rotating it to the tail
    /// of its priority queue and selecting the next runnable task.
    pub fn yield_core(&mut self, core_id: usize) -> Option<SwitchPlan> {
        if core_id >= self.cpus.len() {
            return None;
        }

        let Some(cur_tid) = self.cpus[core_id].current else {
            return self.dispatch_core(core_id);
        };

        let cur_prio = match self.tasks.get_mut(&cur_tid) {
            Some(task) => {
                if task.state != TaskState::Running {
                    let next = self.pick_next_for_core(core_id);
                    return Some(self.activate_task(core_id, Some(cur_tid), next));
                }
                let p = task.priority;
                task.state = TaskState::Ready;
                task.wait_ticks = 0;
                task.slice_remaining = p.time_slice_ticks();
                p
            }
            None => {
                self.cpus[core_id].current = None;
                return self.dispatch_core(core_id);
            }
        };

        self.cpus[core_id].push_ready(cur_tid, cur_prio);
        self.cpus[core_id].current = None;

        let next = self.pick_next_for_core(core_id);
        match next {
            Some((next_tid, eff_prio)) if next_tid == cur_tid => {
                if let Some(task) = self.tasks.get_mut(&cur_tid) {
                    task.state = TaskState::Running;
                    task.slice_remaining = task.priority.time_slice_ticks();
                }
                self.cpus[core_id].current = Some(cur_tid);
                self.cpus[core_id].current_effective_priority = eff_prio;
                None
            }
            other => Some(self.activate_task(core_id, Some(cur_tid), other)),
        }
    }

    /// Puts the currently running task on `core_id` to sleep until `wake_ms` (monotonic ms).
    ///
    /// Returns `Some(SwitchPlan)` if the core transitions to another task or its idle thread.
    pub fn sleep_until_ms(&mut self, core_id: usize, wake_ms: u64) -> Option<SwitchPlan> {
        if core_id >= self.cpus.len() {
            return None;
        }
        let cur_tid = self.cpus[core_id].current?;
        if wake_ms <= self.uptime_ms {
            return self.yield_core(core_id);
        }

        if let Some(task) = self.tasks.get_mut(&cur_tid) {
            task.state = TaskState::Sleeping;
            task.wake_at_ms = Some(wake_ms);
            task.wait_ticks = 0;
        } else {
            return None;
        }

        self.sleep_queue.insert((wake_ms, cur_tid));
        self.cpus[core_id].current = None;
        let next = self.pick_next_for_core(core_id);
        Some(self.activate_task(core_id, Some(cur_tid), next))
    }

    /// Puts a specific task (`Ready` or `Running`) to sleep until `wake_ms`.
    ///
    /// Returns `true` if the task transitioned to [`TaskState::Sleeping`].
    pub fn sleep_task_until_ms(&mut self, tid: TaskId, wake_ms: u64) -> bool {
        if wake_ms <= self.uptime_ms {
            return false;
        }

        let (state, core_id) = match self.tasks.get(&tid) {
            Some(t) if !t.is_idle && t.state != TaskState::Terminated => (t.state, t.core_id),
            _ => return false,
        };

        if state == TaskState::Sleeping {
            if let Some(old_wake) = self.tasks.get(&tid).and_then(|t| t.wake_at_ms) {
                self.sleep_queue.remove(&(old_wake, tid));
            }
        } else if state == TaskState::Ready {
            if core_id < self.cpus.len() {
                self.cpus[core_id].remove_from_queues(tid);
            }
        } else if state == TaskState::Running {
            if core_id < self.cpus.len() && self.cpus[core_id].current == Some(tid) {
                self.cpus[core_id].current = None;
            }
        }

        if let Some(task) = self.tasks.get_mut(&tid) {
            task.state = TaskState::Sleeping;
            task.wake_at_ms = Some(wake_ms);
            task.wait_ticks = 0;
        }
        self.sleep_queue.insert((wake_ms, tid));

        if state == TaskState::Running && core_id < self.cpus.len() {
            let next = self.pick_next_for_core(core_id);
            let _ = self.activate_task(core_id, Some(tid), next);
        }
        true
    }

    /// Transitions a task into [`TaskState::Blocked`] (e.g., waiting on IPC or mutex).
    pub fn block_task(&mut self, tid: TaskId) -> bool {
        let (state, core_id) = match self.tasks.get(&tid) {
            Some(t)
                if !t.is_idle
                    && t.state != TaskState::Terminated
                    && t.state != TaskState::Blocked =>
            {
                (t.state, t.core_id)
            }
            _ => return false,
        };

        if state == TaskState::Sleeping {
            if let Some(wake_ms) = self.tasks.get(&tid).and_then(|t| t.wake_at_ms) {
                self.sleep_queue.remove(&(wake_ms, tid));
            }
        } else if state == TaskState::Ready && core_id < self.cpus.len() {
            self.cpus[core_id].remove_from_queues(tid);
        } else if state == TaskState::Running
            && core_id < self.cpus.len()
            && self.cpus[core_id].current == Some(tid)
        {
            self.cpus[core_id].current = None;
        }

        if let Some(task) = self.tasks.get_mut(&tid) {
            task.state = TaskState::Blocked;
            task.wake_at_ms = None;
            task.wait_ticks = 0;
        }

        if state == TaskState::Running && core_id < self.cpus.len() {
            let next = self.pick_next_for_core(core_id);
            let _ = self.activate_task(core_id, Some(tid), next);
        }
        true
    }

    /// Wakes a [`TaskState::Blocked`] or [`TaskState::Sleeping`] task and enqueues it as `Ready`.
    pub fn unblock_task(&mut self, tid: TaskId) -> bool {
        let (prio, preferred_core, affinity, old_wake) = match self.tasks.get(&tid) {
            Some(t)
                if matches!(t.state, TaskState::Blocked | TaskState::Sleeping) && !t.is_idle =>
            {
                (t.priority, t.core_id, t.affinity_mask, t.wake_at_ms)
            }
            _ => return false,
        };

        if let Some(w) = old_wake {
            self.sleep_queue.remove(&(w, tid));
        }

        let target_core = self.choose_wakeup_core(preferred_core, affinity);
        if let Some(task) = self.tasks.get_mut(&tid) {
            task.state = TaskState::Ready;
            task.wake_at_ms = None;
            task.wait_ticks = 0;
            task.slice_remaining = prio.time_slice_ticks();
            task.core_id = target_core;
        }
        self.cpus[target_core].push_ready(tid, prio);
        true
    }

    /// Terminates all tasks belonging to `pid`, removing them from runqueues and sleep queues.
    ///
    /// Returns `true` if at least one live task matching `pid` was terminated.
    /// PID 0 (kernel idle process) is protected and cannot be killed.
    pub fn kill_task(&mut self, pid: ProcessId) -> bool {
        if pid == ProcessId::KERNEL_IDLE {
            return false;
        }

        let target_tids: Vec<TaskId> = self
            .tasks
            .values()
            .filter(|t| t.pid == pid && !t.is_idle && t.state != TaskState::Terminated)
            .map(|t| t.tid)
            .collect();

        if target_tids.is_empty() {
            return false;
        }

        for tid in target_tids {
            self.terminate_tid_internal(tid, -9);
        }
        true
    }

    /// Terminates a single thread identified by `tid`.
    pub fn terminate_task(&mut self, tid: TaskId, exit_code: i32) -> bool {
        match self.tasks.get(&tid) {
            Some(t) if !t.is_idle && t.state != TaskState::Terminated => {
                self.terminate_tid_internal(tid, exit_code);
                true
            }
            _ => false,
        }
    }

    fn terminate_tid_internal(&mut self, tid: TaskId, exit_code: i32) {
        let (state, core_id, wake_at) = match self.tasks.get(&tid) {
            Some(t) => (t.state, t.core_id, t.wake_at_ms),
            None => return,
        };

        if let Some(w) = wake_at {
            self.sleep_queue.remove(&(w, tid));
        }

        if state == TaskState::Ready {
            for cpu in &mut self.cpus {
                cpu.remove_from_queues(tid);
            }
        }

        if let Some(task) = self.tasks.get_mut(&tid) {
            task.state = TaskState::Terminated;
            task.wake_at_ms = None;
            task.exit_code = Some(exit_code);
        }

        if state == TaskState::Running
            && core_id < self.cpus.len()
            && self.cpus[core_id].current == Some(tid)
        {
            self.cpus[core_id].current = None;
            let next = self.pick_next_for_core(core_id);
            let _ = self.activate_task(core_id, Some(tid), next);
        }
    }

    /// Frees memory/TCBs of all [`TaskState::Terminated`] tasks not currently active on any CPU.
    pub fn reap_terminated(&mut self) -> usize {
        let mut to_remove = Vec::new();
        for (&tid, task) in &self.tasks {
            if task.state == TaskState::Terminated {
                let in_use = self.cpus.iter().any(|c| c.current == Some(tid));
                if !in_use {
                    to_remove.push(tid);
                }
            }
        }
        let count = to_remove.len();
        for tid in to_remove {
            self.tasks.remove(&tid);
        }
        count
    }

    /// Actively migrates queued tasks from overloaded cores to underloaded cores.
    ///
    /// Returns the number of tasks migrated.
    pub fn rebalance(&mut self) -> usize {
        if self.cpus.len() < 2 {
            return 0;
        }

        let mut migrated = 0usize;
        let max_iters = self.cpus.len();

        for _ in 0..max_iters {
            let (busiest_idx, busiest_load) = self
                .cpus
                .iter()
                .enumerate()
                .filter(|(_, c)| c.queued_len() > 0)
                .max_by_key(|(_, c)| (c.load(), c.queued_len()))
                .map(|(i, c)| (i, c.load()))
                .unwrap_or((0, 0));

            let (idlest_idx, idlest_load) = self
                .cpus
                .iter()
                .enumerate()
                .min_by_key(|(_, c)| c.load())
                .map(|(i, c)| (i, c.load()))
                .unwrap_or((0, 0));

            if busiest_idx == idlest_idx || busiest_load < idlest_load + 2 {
                break;
            }

            if let Some((tid, prio)) = self.pop_stealable_from(busiest_idx, idlest_idx) {
                if let Some(task) = self.tasks.get_mut(&tid) {
                    task.core_id = idlest_idx;
                }
                self.cpus[idlest_idx].push_ready(tid, prio);
                self.rebalance_migrations = self.rebalance_migrations.saturating_add(1);
                migrated += 1;
            } else {
                break;
            }
        }

        migrated
    }

    /// Returns a snapshot of all live (non-terminated) tasks ordered by `(pid, tid)` for Task Manager & `ps`.
    pub fn list_tasks(&self) -> Vec<TaskInfo> {
        let mut list: Vec<TaskInfo> = self
            .tasks
            .values()
            .filter(|t| t.state != TaskState::Terminated)
            .map(|t| t.snapshot())
            .collect();
        list.sort_by_key(|info| (info.pid, info.tid));
        list
    }

    /// Returns a snapshot of all live tasks plus per-core idle tasks.
    pub fn list_tasks_with_idle(&self) -> Vec<TaskInfo> {
        let mut list = Vec::with_capacity(self.cpus.len() + self.tasks.len());
        for cpu in &self.cpus {
            list.push(cpu.idle_task.snapshot());
        }
        list.extend(self.list_tasks());
        list
    }

    /// Looks up a single task's snapshot (including `Terminated` tasks prior to reaping).
    pub fn task_info(&self, tid: TaskId) -> Option<TaskInfo> {
        self.tasks.get(&tid).map(|t| t.snapshot())
    }

    /// Returns the `ProcessId` owning `tid`.
    pub fn task_pid(&self, tid: TaskId) -> Option<ProcessId> {
        self.tasks.get(&tid).map(|t| t.pid)
    }

    /// Returns the currently executing non-idle task on `core_id` (`None` if running idle).
    pub fn current_task_id(&self, core_id: usize) -> Option<TaskId> {
        self.cpus.get(core_id).and_then(|c| c.current)
    }

    /// Returns live CPU utilization percentage (`0..=100`) for `core_id`.
    pub fn core_usage_percent(&self, core_id: usize) -> u8 {
        self.cpus
            .get(core_id)
            .map(|c| c.telemetry.current_usage_percent())
            .unwrap_or(0)
    }

    /// Returns the rolling 60-sample CPU utilization history (`[0]` oldest .. `[59]` newest) for `core_id`.
    pub fn core_usage_history(&self, core_id: usize) -> [u8; CPU_HISTORY_LEN] {
        self.cpus
            .get(core_id)
            .map(|c| c.telemetry.history_chronological())
            .unwrap_or([0u8; CPU_HISTORY_LEN])
    }

    /// Forces an immediate utilization sample commit across all cores at `now_ms`.
    pub fn sample_all_cores(&mut self, now_ms: u64) {
        if now_ms > self.uptime_ms {
            self.uptime_ms = now_ms;
        }
        for cpu in &mut self.cpus {
            cpu.telemetry.commit_sample(now_ms);
        }
    }

    /// Returns aggregate CPU utilization (`0..=100`) averaged across all online cores.
    pub fn total_usage_percent(&self) -> u8 {
        if self.cpus.is_empty() {
            return 0;
        }
        let sum: u64 = self
            .cpus
            .iter()
            .map(|c| c.telemetry.current_usage_percent() as u64)
            .sum();
        ((sum + (self.cpus.len() as u64) / 2) / self.cpus.len() as u64).min(100) as u8
    }

    /// Returns aggregate 60-sample CPU utilization history averaged across all online cores.
    pub fn total_usage_history(&self) -> [u8; CPU_HISTORY_LEN] {
        let mut out = [0u8; CPU_HISTORY_LEN];
        let count = self.cpus.len() as u64;
        if count == 0 {
            return out;
        }
        let per_core: Vec<[u8; CPU_HISTORY_LEN]> = self
            .cpus
            .iter()
            .map(|c| c.telemetry.history_chronological())
            .collect();

        let mut i = 0;
        while i < CPU_HISTORY_LEN {
            let sum: u64 = per_core.iter().map(|h| h[i] as u64).sum();
            out[i] = ((sum + count / 2) / count).min(100) as u8;
            i += 1;
        }
        out
    }

    /// Returns a full telemetry snapshot for `core_id`.
    pub fn core_telemetry(&self, core_id: usize) -> Option<CoreTelemetrySnapshot> {
        let cpu = self.cpus.get(core_id)?;
        Some(CoreTelemetrySnapshot {
            core_id: cpu.core_id,
            usage_percent: cpu.telemetry.current_usage_percent(),
            history: cpu.telemetry.history_chronological(),
            samples_recorded: cpu.telemetry.samples_recorded,
            total_ticks: cpu.telemetry.total_ticks,
            busy_ticks: cpu.telemetry.busy_ticks,
            idle_ticks: cpu.telemetry.idle_ticks,
            context_switches: cpu.telemetry.context_switches,
            runnable_count: cpu.load(),
            current_tid: cpu.current,
        })
    }

    fn wake_expired_sleepers(&mut self, now_ms: u64) {
        while let Some(&(wake_ms, tid)) = self.sleep_queue.first() {
            if wake_ms > now_ms {
                break;
            }
            self.sleep_queue.pop_first();

            let wake_info = match self.tasks.get(&tid) {
                Some(t) if t.state == TaskState::Sleeping && t.wake_at_ms == Some(wake_ms) => {
                    Some((t.priority, t.core_id, t.affinity_mask))
                }
                _ => None,
            };

            if let Some((prio, preferred_core, affinity)) = wake_info {
                let target_core = self.choose_wakeup_core(preferred_core, affinity);
                if let Some(task) = self.tasks.get_mut(&tid) {
                    task.state = TaskState::Ready;
                    task.wake_at_ms = None;
                    task.wait_ticks = 0;
                    task.slice_remaining = prio.time_slice_ticks();
                    task.core_id = target_core;
                }
                self.cpus[target_core].push_ready(tid, prio);
            }
        }
    }

    fn age_waiting_tasks(&mut self, core_id: usize) {
        for prio in [Priority::Normal, Priority::Low] {
            let len = self.cpus[core_id].queues[prio.index()].len();
            for i in 0..len {
                let tid = self.cpus[core_id].queues[prio.index()][i];
                if let Some(task) = self.tasks.get_mut(&tid) {
                    task.wait_ticks = task.wait_ticks.saturating_add(1);
                }
            }
        }
    }

    fn pick_next_for_core(&mut self, core_id: usize) -> Option<(TaskId, Priority)> {
        // 1. Strictly prefer Realtime tasks above all else.
        while let Some(tid) = self.cpus[core_id].queues[Priority::Realtime.index()].pop_front() {
            if self.is_runnable_ready(tid) {
                return Some((tid, Priority::Realtime));
            }
        }

        // 2. Anti-starvation aging: if a waiting Normal/Low task exceeded its wait threshold,
        // boost it for one quantum (still strictly below Realtime).
        for prio in [Priority::Normal, Priority::Low] {
            if let Some(threshold) = prio.aging_threshold_ticks() {
                while let Some(&front_tid) = self.cpus[core_id].queues[prio.index()].front() {
                    if !self.is_runnable_ready(front_tid) {
                        self.cpus[core_id].queues[prio.index()].pop_front();
                        continue;
                    }
                    let waited = self
                        .tasks
                        .get(&front_tid)
                        .map(|t| t.wait_ticks)
                        .unwrap_or(0);
                    if waited >= threshold {
                        self.cpus[core_id].queues[prio.index()].pop_front();
                        return Some((front_tid, Priority::High));
                    }
                    break;
                }
            }
        }

        // 3. Standard priority-ordered FIFO pop (High -> Normal -> Low).
        for prio in [Priority::High, Priority::Normal, Priority::Low] {
            while let Some(tid) = self.cpus[core_id].queues[prio.index()].pop_front() {
                if self.is_runnable_ready(tid) {
                    return Some((tid, prio));
                }
            }
        }

        // 4. Local queues empty: attempt work-stealing from the busiest peer core.
        self.steal_task_for_core(core_id)
    }

    fn is_runnable_ready(&self, tid: TaskId) -> bool {
        self.tasks
            .get(&tid)
            .is_some_and(|t| t.state == TaskState::Ready && !t.is_idle)
    }

    fn steal_task_for_core(&mut self, core_id: usize) -> Option<(TaskId, Priority)> {
        if self.cpus.len() <= 1 {
            return None;
        }

        // Rank candidate victims by highest queued runnable count.
        let mut victims: Vec<(usize, usize)> = self
            .cpus
            .iter()
            .enumerate()
            .filter(|&(idx, cpu)| idx != core_id && cpu.queued_len() > 0)
            .map(|(idx, cpu)| (idx, cpu.queued_len()))
            .collect();
        victims.sort_by(|a, b| b.1.cmp(&a.1));

        for (victim_idx, _) in victims {
            if let Some((tid, prio)) = self.pop_stealable_from(victim_idx, core_id) {
                if let Some(task) = self.tasks.get_mut(&tid) {
                    task.core_id = core_id;
                }
                self.work_steals = self.work_steals.saturating_add(1);
                return Some((tid, prio));
            }
        }

        None
    }

    /// Steals one affinity-compatible ready task from the back of the highest non-empty queue on `victim`.
    fn pop_stealable_from(&mut self, victim: usize, dst_core: usize) -> Option<(TaskId, Priority)> {
        for prio in [Priority::Realtime, Priority::High, Priority::Normal, Priority::Low] {
            let q = &mut self.cpus[victim].queues[prio.index()];
            let mut found_pos = None;
            for idx in (0..q.len()).rev() {
                let tid = q[idx];
                if let Some(task) = self.tasks.get(&tid) {
                    if task.state == TaskState::Ready && !task.is_idle && task.can_run_on(dst_core) {
                        found_pos = Some(idx);
                        break;
                    }
                }
            }
            if let Some(pos) = found_pos {
                if let Some(tid) = q.remove(pos) {
                    return Some((tid, prio));
                }
            }
        }
        None
    }

    fn activate_task(
        &mut self,
        core_id: usize,
        from_tid: Option<TaskId>,
        next: Option<(TaskId, Priority)>,
    ) -> SwitchPlan {
        let old_ctx = self.context_ptr_mut(core_id, from_tid);

        let (to_tid, new_ctx) = match next {
            Some((next_tid, eff_prio)) => {
                self.cpus[core_id].idle_task.state = TaskState::Ready;
                if let Some(task) = self.tasks.get_mut(&next_tid) {
                    task.state = TaskState::Running;
                    task.core_id = core_id;
                    task.wait_ticks = 0;
                    task.slice_remaining = task.priority.time_slice_ticks();
                }
                self.cpus[core_id].current = Some(next_tid);
                self.cpus[core_id].current_effective_priority = eff_prio;
                let ptr = self.context_ptr_const(core_id, Some(next_tid));
                (Some(next_tid), ptr)
            }
            None => {
                self.cpus[core_id].idle_task.state = TaskState::Running;
                self.cpus[core_id].current = None;
                self.cpus[core_id].current_effective_priority = Priority::Idle;
                let ptr = self.context_ptr_const(core_id, None);
                (None, ptr)
            }
        };

        if from_tid != to_tid {
            self.cpus[core_id].telemetry.context_switches =
                self.cpus[core_id].telemetry.context_switches.saturating_add(1);
        }

        SwitchPlan {
            core_id,
            from_tid,
            to_tid,
            old_ctx,
            new_ctx,
        }
    }

    fn context_ptr_mut(&mut self, core_id: usize, tid: Option<TaskId>) -> *mut CpuContext {
        match tid {
            Some(id) => self
                .tasks
                .get_mut(&id)
                .map(|t| &mut t.context as *mut CpuContext)
                .unwrap_or(&mut self.cpus[core_id].idle_task.context as *mut CpuContext),
            None => &mut self.cpus[core_id].idle_task.context as *mut CpuContext,
        }
    }

    fn context_ptr_const(&self, core_id: usize, tid: Option<TaskId>) -> *const CpuContext {
        match tid {
            Some(id) => self
                .tasks
                .get(&id)
                .map(|t| &t.context as *const CpuContext)
                .unwrap_or(&self.cpus[core_id].idle_task.context as *const CpuContext),
            None => &self.cpus[core_id].idle_task.context as *const CpuContext,
        }
    }

    fn select_least_loaded_core(&self, affinity_mask: u64) -> usize {
        let mut best_core = 0usize;
        let mut best_load = usize::MAX;
        for cpu in &self.cpus {
            let allowed = cpu.core_id < 64 && (affinity_mask & (1u64 << cpu.core_id)) != 0;
            if !allowed {
                continue;
            }
            let load = cpu.load();
            if load < best_load {
                best_load = load;
                best_core = cpu.core_id;
            }
        }
        best_core
    }

    fn choose_wakeup_core(&self, preferred_core: usize, affinity_mask: u64) -> usize {
        let least_core = self.select_least_loaded_core(affinity_mask);
        if preferred_core < self.cpus.len()
            && preferred_core < 64
            && (affinity_mask & (1u64 << preferred_core)) != 0
        {
            let pref_load = self.cpus[preferred_core].load();
            let least_load = self.cpus[least_core].load();
            // Keep cache affinity on the previous core unless another core is meaningfully emptier.
            if pref_load <= least_load + 1 {
                return preferred_core;
            }
        }
        least_core
    }
}

// ============================================================================
// Global Singleton Scheduler API
// ============================================================================

static GLOBAL_SCHEDULER: SpinLock<Option<Scheduler>> = SpinLock::new(None);
static CURRENT_CORE_FN: SpinLock<Option<fn() -> usize>> = SpinLock::new(None);
static GLOBAL_UPTIME_MS: AtomicU64 = AtomicU64::new(0);

fn with_scheduler<R>(f: impl FnOnce(&mut Scheduler) -> R) -> R {
    let mut guard = GLOBAL_SCHEDULER.lock();
    let sched = guard.get_or_insert_with(|| Scheduler::new(1));
    f(sched)
}

/// Registers an architecture-specific callback returning the current logical CPU index
/// (e.g., mapped from LAPIC ID). Defaults to core `0` if unregistered.
pub fn set_current_core_fn(f: fn() -> usize) {
    *CURRENT_CORE_FN.lock() = Some(f);
}

/// Returns the current logical CPU core index.
pub fn current_core_id() -> usize {
    if let Some(f) = *CURRENT_CORE_FN.lock() {
        f()
    } else {
        0
    }
}

/// Initializes the global multi-core scheduler for `core_count` logical CPUs (`1..=64`).
pub fn init(core_count: usize) {
    let mut guard = GLOBAL_SCHEDULER.lock();
    *guard = Some(Scheduler::new(core_count));
    GLOBAL_UPTIME_MS.store(0, Ordering::Release);
}

/// Spawns a new kernel task in the global scheduler.
pub fn spawn_kernel_task(name: &str, priority: Priority, entry: fn()) -> TaskId {
    with_scheduler(|s| s.spawn_kernel_task(name, priority, entry))
}

/// Spawns a new kernel thread under an existing `ProcessId` in the global scheduler.
pub fn spawn_thread(pid: ProcessId, name: &str, priority: Priority, entry: fn()) -> TaskId {
    with_scheduler(|s| s.spawn_thread(pid, name, priority, entry))
}

/// Processes a timer tick on `core_id` at monotonic `now_ms`, returning a [`SwitchPlan`]
/// if a context switch should be performed after releasing scheduler locks.
pub fn on_timer_tick(core_id: usize, now_ms: u64) -> Option<SwitchPlan> {
    GLOBAL_UPTIME_MS.fetch_max(now_ms, Ordering::AcqRel);
    with_scheduler(|s| s.on_timer_tick(core_id, now_ms))
}

/// Processes a timer tick on `core_id` and executes the resulting [`context_switch`]
/// immediately after dropping the global scheduler spinlock.
///
/// # Safety
/// Must be called from a valid bare-metal preemption point (after LAPIC EOI) with interrupts
/// masked on this CPU.
pub unsafe fn on_timer_tick_preempt(core_id: usize, now_ms: u64) -> bool {
    let plan = on_timer_tick(core_id, now_ms);
    if let Some(p) = plan {
        p.execute();
        true
    } else {
        false
    }
}

/// Cooperatively yields the current task on the active core.
pub fn yield_now() -> Option<SwitchPlan> {
    let core = current_core_id();
    with_scheduler(|s| s.yield_core(core))
}

/// Cooperatively yields and immediately performs the hardware context switch if needed.
///
/// # Safety
/// Must be called on a valid kernel task stack with scheduler lock unheld.
pub unsafe fn yield_and_switch() -> bool {
    if let Some(plan) = yield_now() {
        plan.execute();
        true
    } else {
        false
    }
}

/// Puts the currently running task on the active core to sleep until `wake_ms`.
pub fn sleep_until_ms(wake_ms: u64) -> Option<SwitchPlan> {
    let core = current_core_id();
    with_scheduler(|s| s.sleep_until_ms(core, wake_ms))
}

/// Puts the specified task `tid` to sleep until `wake_ms`.
pub fn sleep_task_until_ms(tid: TaskId, wake_ms: u64) -> bool {
    with_scheduler(|s| s.sleep_task_until_ms(tid, wake_ms))
}

/// Returns a sorted snapshot of all active tasks for Task Manager and `ps`.
pub fn list_tasks() -> Vec<TaskInfo> {
    with_scheduler(|s| s.list_tasks())
}

/// Terminates all tasks belonging to `pid` in the global scheduler.
pub fn kill_task(pid: ProcessId) -> bool {
    with_scheduler(|s| s.kill_task(pid))
}

/// Returns live CPU utilization percentage (`0..=100`) for `core_id`.
pub fn core_usage_percent(core_id: usize) -> u8 {
    with_scheduler(|s| s.core_usage_percent(core_id))
}

/// Returns the rolling 60-sample CPU utilization history for `core_id` (`[0]` oldest .. `[59]` newest).
pub fn core_usage_history(core_id: usize) -> [u8; CPU_HISTORY_LEN] {
    with_scheduler(|s| s.core_usage_history(core_id))
}

/// Returns aggregate CPU utilization (`0..=100`) across all online cores.
pub fn total_usage_percent() -> u8 {
    with_scheduler(|s| s.total_usage_percent())
}

/// Returns aggregate 60-sample CPU utilization history across all online cores.
pub fn total_usage_history() -> [u8; CPU_HISTORY_LEN] {
    with_scheduler(|s| s.total_usage_history())
}

/// Returns a complete telemetry snapshot for `core_id`.
pub fn core_telemetry(core_id: usize) -> Option<CoreTelemetrySnapshot> {
    with_scheduler(|s| s.core_telemetry(core_id))
}

/// Returns the number of logical CPU cores initialized in the global scheduler.
pub fn core_count() -> usize {
    with_scheduler(|s| s.core_count())
}

/// Returns the latest monotonic kernel uptime in milliseconds (lock-free).
pub fn uptime_ms() -> u64 {
    GLOBAL_UPTIME_MS.load(Ordering::Acquire)
}

/// Returns the currently executing non-idle task on `core_id`, if any.
pub fn current_task_id(core_id: usize) -> Option<TaskId> {
    with_scheduler(|s| s.current_task_id(core_id))
}
