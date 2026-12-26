//! Preemptive SMP scheduler, process/thread management, IPC channels, software timers,
//! and kernel `dmesg` ring buffer for Astralis OS.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod ipc;
pub mod klog;
pub mod scheduler;
pub mod task;
pub mod timer;

pub use astralis_abi::SpinLock;
use kernel_arch as _;
use kernel_mm as _;

pub use ipc::{
    Channel, ChannelError, ChannelStats, SpscChannel, ACTION_CHANNEL, INPUT_CHANNEL,
    UPDATE_CHANNEL,
};
pub use klog::{
    clear_dmesg, dmesg_len, format_dmesg, read_dmesg, read_dmesg_filtered, read_dmesg_since,
    read_dmesg_tail, KernelLog, LogEntry, LogLevel, KLOG_CAPACITY,
};
pub use scheduler::{
    core_count, core_telemetry, core_usage_history, core_usage_percent, current_core_id,
    current_task_id, init, kill_task, list_tasks, on_timer_tick, on_timer_tick_preempt,
    set_current_core_fn, sleep_task_until_ms, sleep_until_ms, spawn_kernel_task, spawn_thread,
    total_usage_history, total_usage_percent, uptime_ms, yield_and_switch, yield_now,
    CoreTelemetrySnapshot, Scheduler, SwitchPlan, CPU_HISTORY_LEN, DEFAULT_SAMPLE_INTERVAL_MS,
    MAX_CPUS,
};
pub use task::{
    context_switch, context_switch_count, CpuContext, FxSaveArea, Priority, ProcessId,
    TaskControlBlock, TaskId, TaskInfo, TaskState, DEFAULT_KERNEL_RFLAGS,
    DEFAULT_KERNEL_STACK_SIZE,
};
pub use timer::{ExpiredTimer, TimerId, TimerManager};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::format;
    use alloc::vec::Vec;
    use astralis_abi::{InputEvent, KeyCode, Modifiers, SystemAction, UpdateStatus};

    fn dummy_task_entry() {}

    #[test]
    fn cpu_context_layout_fxsave_and_mock_switch() {
        let mut ctx_a = CpuContext::new_kernel(0xFFFF_FFFF_8000_1000, 0xFFFF_8000_0020_0000, true);
        let ctx_b = CpuContext::new_kernel(0xFFFF_FFFF_8000_2000, 0xFFFF_8000_0020_4000, false);

        assert!(ctx_a.has_fxsave());
        assert!(!ctx_b.has_fxsave());
        assert_eq!(ctx_a.fxsave.fcw(), 0x037F);
        assert_eq!(ctx_a.fxsave.mxcsr(), 0x1F80);
        assert_eq!(ctx_a.rsp % 16, 8);
        assert_eq!(ctx_a.rflags, DEFAULT_KERNEL_RFLAGS);

        let before = context_switch_count();
        unsafe {
            context_switch(&mut ctx_a as *mut CpuContext, &ctx_b as *const CpuContext);
        }
        assert_eq!(context_switch_count(), before + 1);

        // Self-switch or null pointer must be a safe no-op.
        unsafe {
            context_switch(&mut ctx_a as *mut CpuContext, &ctx_a as *const CpuContext);
            context_switch(core::ptr::null_mut(), &ctx_b as *const CpuContext);
        }
        assert_eq!(context_switch_count(), before + 1);
    }

    #[test]
    fn priority_ordering_and_starvation_free_weighted_preemption() {
        let mut sched = Scheduler::new(1);

        let low = sched.spawn_kernel_task("low", Priority::Low, dummy_task_entry);
        let normal = sched.spawn_kernel_task("normal", Priority::Normal, dummy_task_entry);
        let high = sched.spawn_kernel_task("high", Priority::High, dummy_task_entry);

        // First tick must dispatch the highest-priority task first (`High`).
        let first_plan = sched.on_timer_tick(0, 10).expect("should dispatch high");
        assert_eq!(first_plan.to_tid, Some(high));
        assert_eq!(sched.current_task_id(0), Some(high));

        // Run 120 ticks: High should dominate, Normal > Low, and zero starvation!
        for tick in 2..=120u64 {
            let _ = sched.on_timer_tick(0, tick * 10);
        }

        let high_ticks = sched.task_info(high).unwrap().cpu_ticks;
        let normal_ticks = sched.task_info(normal).unwrap().cpu_ticks;
        let low_ticks = sched.task_info(low).unwrap().cpu_ticks;

        assert!(high_ticks > normal_ticks, "high={high_ticks} <= normal={normal_ticks}");
        assert!(normal_ticks > low_ticks, "normal={normal_ticks} <= low={low_ticks}");
        assert!(low_ticks > 0, "low priority task must not starve");

        // Now spawn a Realtime task: it must immediately preempt on the very next tick!
        let rt = sched.spawn_kernel_task("audio-rt", Priority::Realtime, dummy_task_entry);
        let plan = sched.on_timer_tick(0, 1210).expect("realtime must preempt immediately");
        assert_eq!(plan.to_tid, Some(rt));
        assert_eq!(sched.current_task_id(0), Some(rt));
    }

    #[test]
    fn round_robin_fairness_equal_priority() {
        let mut sched = Scheduler::new(1);
        let a = sched.spawn_kernel_task("worker-a", Priority::Normal, dummy_task_entry);
        let b = sched.spawn_kernel_task("worker-b", Priority::Normal, dummy_task_entry);
        let c = sched.spawn_kernel_task("worker-c", Priority::Normal, dummy_task_entry);

        // Run 121 ticks (1 dispatch tick + 120 execution ticks = 40 ticks each).
        for tick in 1..=121u64 {
            let _ = sched.on_timer_tick(0, tick * 10);
        }

        let ta = sched.task_info(a).unwrap().cpu_ticks;
        let tb = sched.task_info(b).unwrap().cpu_ticks;
        let tc = sched.task_info(c).unwrap().cpu_ticks;

        assert_eq!(ta + tb + tc, 120);
        assert_eq!(ta, 40);
        assert_eq!(tb, 40);
        assert_eq!(tc, 40);
    }

    #[test]
    fn multicore_distribution_work_stealing_and_fairness() {
        let mut sched = Scheduler::new(4);

        // Spawn 8 equal-priority tasks across 4 cores -> 2 per core initially.
        let mut tids = Vec::new();
        for i in 0..8 {
            let name = format!("task-{i}");
            tids.push(sched.spawn_kernel_task(&name, Priority::Normal, dummy_task_entry));
        }

        // Run 81 timer ticks per core across all 4 cores.
        for tick in 1..=81u64 {
            for core in 0..4 {
                let _ = sched.on_timer_tick(core, tick * 10);
            }
        }

        for tid in &tids {
            let info = sched.task_info(*tid).unwrap();
            assert_eq!(info.cpu_ticks, 40, "task {} had unfair ticks {}", info.name, info.cpu_ticks);
        }

        // Now test explicit work-stealing: pin 4 new tasks to core 0 initially (by spawning
        // while core 0 is empty, or forcing imbalance via core-pinned wakeups).
        let mut steal_sched = Scheduler::new(4);
        // Spawn 6 tasks with full affinity, then manually block/kill on cores 1..3 or
        // test stealing when core 1..3 go idle while core 0 still has queued tasks.
        let pinned_0 = steal_sched.spawn_task_with_options(
            "pinned-0",
            None,
            Priority::Normal,
            dummy_task_entry as *const () as usize,
            DEFAULT_KERNEL_STACK_SIZE,
            0b0001, // core 0 only
        );
        // Place 3 stealable tasks on core 0 by initially setting affinity to core 0, then relaxing to all cores.
        let mut stealable = Vec::new();
        for i in 0..3 {
            let t = steal_sched.spawn_task_with_options(
                &format!("steal-{i}"),
                None,
                Priority::Normal,
                dummy_task_entry as *const () as usize,
                DEFAULT_KERNEL_STACK_SIZE,
                0b0001,
            );
            stealable.push(t);
        }
        // Relax affinity of the 3 stealable tasks to all 4 cores while they sit in core 0's runqueue.
        for &t in &stealable {
            assert!(steal_sched.set_task_affinity(t, u64::MAX));
        }
        assert_eq!(steal_sched.work_steals(), 0);

        // Core 0 picks up pinned_0; cores 1, 2, 3 are idle and must steal all 3 stealable tasks!
        let _ = steal_sched.on_timer_tick(0, 10);
        assert_eq!(steal_sched.current_task_id(0), Some(pinned_0));

        for core in 1..4 {
            let plan = steal_sched
                .on_timer_tick(core, 10)
                .expect("idle peer core should steal ready task from core 0");
            assert!(plan.to_tid.is_some());
        }
        assert_eq!(steal_sched.work_steals(), 3);

        // Verify pinned_0 stayed on core 0 and all 3 stealable tasks are now running on cores 1..3.
        assert_eq!(steal_sched.task_info(pinned_0).unwrap().core_id, 0);
        let mut running_cores: Vec<usize> = stealable
            .iter()
            .map(|&t| steal_sched.task_info(t).unwrap().core_id)
            .collect();
        running_cores.sort();
        assert_eq!(running_cores, alloc::vec![1, 2, 3]);
    }

    #[test]
    fn sleep_queue_wakeup_and_kill_lifecycle() {
        let mut sched = Scheduler::new(2);
        let sleeper = sched.spawn_kernel_task("sleeper", Priority::High, dummy_task_entry);
        let bg = sched.spawn_kernel_task("background", Priority::Normal, dummy_task_entry);

        // Dispatch both tasks onto cores 0 and 1.
        let _ = sched.on_timer_tick(0, 10);
        let _ = sched.on_timer_tick(1, 10);
        assert_eq!(sched.current_task_id(0), Some(sleeper));
        assert_eq!(sched.current_task_id(1), Some(bg));

        // Put `sleeper` to sleep until 150ms.
        let sleep_plan = sched.sleep_until_ms(0, 150).expect("core 0 should switch to idle");
        assert_eq!(sleep_plan.from_tid, Some(sleeper));
        assert_eq!(sleep_plan.to_tid, None);
        assert_eq!(sched.task_info(sleeper).unwrap().state, TaskState::Sleeping);

        // Advance time to 140ms: must still be sleeping.
        for ms in (20..=140).step_by(20) {
            let _ = sched.on_timer_tick(0, ms);
            assert_eq!(sched.task_info(sleeper).unwrap().state, TaskState::Sleeping);
            assert_eq!(sched.current_task_id(0), None);
        }

        // At 150ms: sleeper must wake up and immediately resume on core 0!
        let wake_plan = sched.on_timer_tick(0, 150).expect("sleeper must wake at 150ms");
        assert_eq!(wake_plan.to_tid, Some(sleeper));
        assert_eq!(sched.task_info(sleeper).unwrap().state, TaskState::Running);

        // Kill `sleeper` by its PID; it disappears from `list_tasks()` and transitions to Terminated.
        let sleeper_pid = sched.task_pid(sleeper).unwrap();
        assert!(!sched.kill_task(ProcessId::KERNEL_IDLE));
        assert!(sched.kill_task(sleeper_pid));
        assert_eq!(sched.task_info(sleeper).unwrap().state, TaskState::Terminated);
        assert_eq!(sched.current_task_id(0), None);

        let active = sched.list_tasks();
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].tid, bg);

        assert_eq!(sched.reap_terminated(), 1);
        assert!(sched.task_info(sleeper).is_none());
    }

    #[test]
    fn cpu_utilization_sampling_and_60_sample_rolling_history() {
        let mut sched = Scheduler::new(2);
        sched.set_sample_interval_ms(100);

        let busy_task = sched.spawn_task_with_options(
            "compute",
            None,
            Priority::Normal,
            dummy_task_entry as *const () as usize,
            DEFAULT_KERNEL_STACK_SIZE,
            0b0001, // pin strictly to core 0 so core 1 remains 0% idle
        );
        // Dispatch busy_task on core 0 immediately.
        assert!(sched.dispatch_core(0).is_some());
        assert_eq!(sched.current_task_id(0), Some(busy_task));

        // Simulate 65 sampling intervals (6500 ms) at 10ms/tick:
        // - Core 0 stays 100% busy for intervals 1..=60, then 50% busy for intervals 61..=65.
        // - Core 1 stays 0% busy throughout.
        let mut now_ms = 0u64;
        for interval in 1..=65u64 {
            if interval >= 61 {
                for step in 1..=10u64 {
                    now_ms += 10;
                    if step == 6 {
                        assert!(sched.sleep_task_until_ms(busy_task, now_ms + 50));
                    }
                    let _ = sched.on_timer_tick(0, now_ms);
                    let _ = sched.on_timer_tick(1, now_ms);
                }
            } else {
                for _ in 0..10 {
                    now_ms += 10;
                    let _ = sched.on_timer_tick(0, now_ms);
                    let _ = sched.on_timer_tick(1, now_ms);
                }
            }
        }

        let hist0 = sched.core_usage_history(0);
        let hist1 = sched.core_usage_history(1);
        let total_hist = sched.total_usage_history();

        // First 55 slots in the 60-sample window correspond to intervals 6..=60 (100% busy on core 0).
        for &v in &hist0[0..55] {
            assert_eq!(v, 100);
        }
        // Final 5 slots correspond to intervals 61..=65 (~50% busy on core 0).
        for &v in &hist0[55..60] {
            assert!((40..=60).contains(&v), "expected ~50% usage, got {v}");
        }
        // Core 1 was completely idle (0%) across all 60 samples.
        assert!(hist1.iter().all(|&v| v == 0));
        // Total average history should be 50% during the 100%/0% phase.
        assert_eq!(total_hist[0], 50);

        let telem0 = sched.core_telemetry(0).unwrap();
        assert_eq!(telem0.samples_recorded, 65);
        assert_eq!(telem0.total_ticks, 650);
    }

    #[test]
    fn sixty_four_core_smp_scale_and_affinity() {
        let mut sched = Scheduler::new(128);
        assert_eq!(sched.core_count(), MAX_CPUS);
        assert_eq!(MAX_CPUS, 64);

        // Spawn a task pinned exclusively to core 63 (highest bit of u64 affinity mask).
        let core63_task = sched.spawn_task_with_options(
            "core63-worker",
            None,
            Priority::High,
            dummy_task_entry as *const () as usize,
            DEFAULT_KERNEL_STACK_SIZE,
            1u64 << 63,
        );
        assert_eq!(sched.task_info(core63_task).unwrap().core_id, 63);

        // Spawn 63 more tasks; they should spread across cores 0..63.
        for i in 0..63 {
            sched.spawn_kernel_task(&format!("smp-{i}"), Priority::Normal, dummy_task_entry);
        }

        for core in 0..64 {
            let _ = sched.on_timer_tick(core, 10);
            let _ = sched.on_timer_tick(core, 20);
        }

        assert_eq!(sched.current_task_id(63), Some(core63_task));
        assert_eq!(sched.total_usage_percent(), 50);
    }

    #[test]
    fn multithreaded_process_kill_block_unblock_and_yield() {
        let mut sched = Scheduler::new(2);
        let main_t = sched.spawn_kernel_task("browser", Priority::Normal, dummy_task_entry);
        let browser_pid = sched.task_pid(main_t).unwrap();
        let helper_t = sched.spawn_thread(browser_pid, "browser-io", Priority::Normal, dummy_task_entry);
        let other_t = sched.spawn_kernel_task("shell", Priority::Normal, dummy_task_entry);

        // Block and unblock helper_t.
        assert!(sched.block_task(helper_t));
        assert_eq!(sched.task_info(helper_t).unwrap().state, TaskState::Blocked);
        assert!(sched.unblock_task(helper_t));
        assert_eq!(sched.task_info(helper_t).unwrap().state, TaskState::Ready);

        // Dispatch on core 0 and test cooperative yield rotation.
        assert!(sched.dispatch_core(0).is_some());
        let first = sched.current_task_id(0).unwrap();
        let yield_plan = sched.yield_core(0);
        if let Some(plan) = yield_plan {
            assert_eq!(plan.from_tid, Some(first));
            assert_ne!(plan.to_tid, Some(first));
        }

        // Killing browser_pid must terminate BOTH main_t and helper_t while keeping shell alive.
        assert!(sched.kill_task(browser_pid));
        assert_eq!(sched.task_info(main_t).unwrap().state, TaskState::Terminated);
        assert_eq!(sched.task_info(helper_t).unwrap().state, TaskState::Terminated);
        assert_ne!(sched.task_info(other_t).unwrap().state, TaskState::Terminated);
        assert_eq!(sched.list_tasks().len(), 1);
        assert_eq!(sched.list_tasks()[0].tid, other_t);
    }

    #[test]
    fn ipc_channel_fifo_backpressure_overwrite_and_spsc() {
        let ch: Channel<u32> = Channel::new(4);
        assert_eq!(ch.capacity(), 4);
        assert!(ch.is_empty());
        assert_eq!(ch.len(), 0);
        assert_eq!(ch.try_recv(), None);

        // Fill up to bounded capacity.
        for i in 1..=4 {
            assert_eq!(ch.send(i), Ok(()));
            assert_eq!(ch.len(), i as usize);
        }
        assert!(ch.is_full());

        // Backpressure: 5th send must fail returning the unsent payload.
        assert_eq!(ch.send(5), Err(ChannelError::Full(5)));
        assert_eq!(ch.len(), 4);
        assert_eq!(ch.stats().total_dropped, 1);

        // Overwrite mode evicts oldest (`1`) and keeps newest (`5`).
        assert_eq!(ch.send_overwrite(5), Ok(Some(1)));
        assert_eq!(ch.len(), 4);

        // Strict FIFO order for remaining items: 2, 3, 4, 5.
        assert_eq!(ch.try_recv(), Some(2));
        assert_eq!(ch.try_recv(), Some(3));

        // Batch drain remaining items.
        let mut batch = Vec::new();
        assert_eq!(ch.drain_into(&mut batch, 10), 2);
        assert_eq!(batch, alloc::vec![4, 5]);
        assert!(ch.is_empty());

        // Closing prevents further sends while allowing draining of queued items.
        assert_eq!(ch.send(99), Ok(()));
        ch.close();
        assert_eq!(ch.send(100), Err(ChannelError::Closed(100)));
        assert_eq!(ch.try_recv(), Some(99));
        assert_eq!(ch.try_recv(), None);

        // Verify typed ABI payloads work cleanly across IPC channels.
        let input_ch: Channel<InputEvent> = Channel::new(8);
        let ev = InputEvent::KeyDown {
            code: KeyCode::Enter,
            ch: Some('\n'),
            modifiers: Modifiers::default(),
        };
        assert_eq!(input_ch.send(ev), Ok(()));
        assert_eq!(input_ch.try_recv(), Some(ev));

        let action_ch: Channel<SystemAction> = Channel::new(4);
        assert_eq!(action_ch.send(SystemAction::CheckForUpdates), Ok(()));
        assert_eq!(action_ch.try_recv(), Some(SystemAction::CheckForUpdates));

        let upd_ch: Channel<UpdateStatus> = Channel::new(4);
        assert_eq!(upd_ch.send(UpdateStatus::Checking), Ok(()));
        assert_eq!(upd_ch.try_recv(), Some(UpdateStatus::Checking));

        // Verify wait-free lock-free SpscChannel FIFO + backpressure + wrap-around.
        let spsc: SpscChannel<u64, 4> = SpscChannel::new();
        for round in 0..5u64 {
            for k in 0..4u64 {
                assert_eq!(spsc.send(round * 10 + k), Ok(()));
            }
            assert_eq!(spsc.send(999), Err(ChannelError::Full(999)));
            for k in 0..4u64 {
                assert_eq!(spsc.try_recv(), Some(round * 10 + k));
            }
            assert_eq!(spsc.try_recv(), None);
        }
    }

    #[test]
    fn ipc_multithreaded_concurrent_mpmc_and_spsc_stress() {
        use std::sync::Arc;
        use std::thread;

        let mpmc = Arc::new(Channel::<u64>::new(64));
        let mut producers = Vec::new();
        for p in 0..4u64 {
            let ch = Arc::clone(&mpmc);
            producers.push(thread::spawn(move || {
                for i in 0..500u64 {
                    let val = p * 1000 + i;
                    while ch.send(val).is_err() {
                        thread::yield_now();
                    }
                }
            }));
        }

        let consumer_ch = Arc::clone(&mpmc);
        let consumer = thread::spawn(move || {
            let mut got = Vec::with_capacity(2000);
            while got.len() < 2000 {
                if let Some(v) = consumer_ch.try_recv() {
                    got.push(v);
                } else {
                    thread::yield_now();
                }
            }
            got
        });

        for h in producers {
            h.join().unwrap();
        }
        let mut received = consumer.join().unwrap();
        received.sort();
        assert_eq!(received.len(), 2000);
        assert_eq!(mpmc.len(), 0);

        // Lock-free SPSC concurrent producer/consumer FIFO ordering check.
        let spsc = Arc::new(SpscChannel::<u64, 32>::new());
        let s_prod = Arc::clone(&spsc);
        let prod = thread::spawn(move || {
            for i in 0..5000u64 {
                while s_prod.send(i).is_err() {
                    thread::yield_now();
                }
            }
        });
        let s_cons = Arc::clone(&spsc);
        let cons = thread::spawn(move || {
            for expected in 0..5000u64 {
                loop {
                    if let Some(v) = s_cons.try_recv() {
                        assert_eq!(v, expected);
                        break;
                    }
                    thread::yield_now();
                }
            }
        });
        prod.join().unwrap();
        cons.join().unwrap();
        assert!(spsc.is_empty());
    }

    #[test]
    fn klog_ring_buffer_wrap_around_and_filtering() {
        let mut klog = KernelLog::new();
        assert_eq!(klog.capacity(), KLOG_CAPACITY);
        assert_eq!(KLOG_CAPACITY, 512);
        assert!(klog.is_empty());

        // Push 700 entries into the 512-entry ring buffer to force wrap-around.
        for i in 1..=700u64 {
            let level = match i % 4 {
                0 => LogLevel::Error,
                1 => LogLevel::Debug,
                2 => LogLevel::Info,
                _ => LogLevel::Warn,
            };
            let sub = if i % 2 == 0 { "sched" } else { "pci" };
            let seq = klog.push(i * 5, level, sub, format!("event #{i}"));
            assert_eq!(seq, i);
        }

        assert_eq!(klog.len(), 512);
        assert_eq!(klog.total_logged(), 700);
        assert_eq!(klog.overwritten_count(), 188);

        let all = klog.entries();
        assert_eq!(all.len(), 512);
        // Entries 1..=188 were overwritten; retained entries must be strictly 189..=700 in order!
        assert_eq!(all.first().unwrap().seq, 189);
        assert_eq!(all.first().unwrap().message, "event #189");
        assert_eq!(all.last().unwrap().seq, 700);
        assert_eq!(all.last().unwrap().message, "event #700");

        for (idx, entry) in all.iter().enumerate() {
            assert_eq!(entry.seq, 189 + idx as u64);
        }

        // Incremental tailing since seq 695 -> 5 entries (696..=700).
        let recent = klog.entries_since(695);
        assert_eq!(recent.len(), 5);
        assert_eq!(recent[0].seq, 696);
        assert_eq!(recent[4].seq, 700);

        // Filtering by level (Error only) & subsystem ("sched").
        let sched_errors = klog.entries_filtered(LogLevel::Error, Some("sched"));
        assert!(!sched_errors.is_empty());
        assert!(sched_errors
            .iter()
            .all(|e| e.level == LogLevel::Error && e.subsystem == "sched"));

        // Formatting sanity check for Terminal `dmesg`.
        let line = all.last().unwrap().format_dmesg_line();
        assert!(line.contains("[ERROR]"));
        assert!(line.contains("[sched]"));
        assert!(line.contains("event #700"));
    }

    #[test]
    fn software_timer_oneshot_periodic_and_cancel() {
        let mut tm = TimerManager::new();
        let once = tm.schedule_once(50, 100);
        let periodic = tm.schedule_periodic(40, 30, 200);
        let canceled = tm.schedule_once(20, 300);

        assert!(tm.cancel(canceled));
        assert!(!tm.cancel(canceled));
        assert_eq!(tm.next_deadline_ms(), Some(40));

        assert!(tm.poll_expired(39).is_empty());

        let e1 = tm.poll_expired(55);
        assert_eq!(e1.len(), 2);
        assert_eq!(e1[0].id, periodic);
        assert_eq!(e1[0].tag, 200);
        assert_eq!(e1[1].id, once);
        assert_eq!(e1[1].tag, 100);

        // One-shot removed; periodic rescheduled to 40 + 30 = 70ms.
        assert_eq!(tm.len(), 1);
        assert_eq!(tm.next_deadline_ms(), Some(70));

        let e2 = tm.poll_expired(70);
        assert_eq!(e2.len(), 1);
        assert_eq!(e2[0].id, periodic);
        assert_eq!(tm.next_deadline_ms(), Some(100));
    }

    #[test]
    fn global_api_smoke_test() {
        init(2);
        assert_eq!(core_count(), 2);
        let t1 = spawn_kernel_task("init", Priority::High, dummy_task_entry);
        let _ = on_timer_tick(0, 100);
        // Out-of-order older timestamp on core 1 must not regress monotonic uptime_ms().
        let _ = on_timer_tick(1, 50);
        assert_eq!(uptime_ms(), 100);
        assert_eq!(current_task_id(0), Some(t1));
        assert_eq!(list_tasks().len(), 1);

        let _ = yield_now();
        clear_dmesg();
        let seq = klog_info!("sched", "booted {} cores", core_count());
        let _ = klog_warn!("sched", "warn test {}", 1);
        let _ = klog_error!("sched", "err test {}", 2);
        let _ = klog_debug!("sched", "dbg test {}", 3);
        assert!(seq >= 1);
        assert_eq!(dmesg_len(), 4);
        assert!(format_dmesg().contains("booted 2 cores"));

        INPUT_CHANNEL.clear();
        ACTION_CHANNEL.clear();
        UPDATE_CHANNEL.clear();
        assert_eq!(
            INPUT_CHANNEL.send(InputEvent::Tick { uptime_ms: 100 }),
            Ok(())
        );
        assert_eq!(
            INPUT_CHANNEL.try_recv(),
            Some(InputEvent::Tick { uptime_ms: 100 })
        );
        assert_eq!(ACTION_CHANNEL.send(SystemAction::ConfirmBootSlot), Ok(()));
        assert_eq!(
            ACTION_CHANNEL.try_recv(),
            Some(SystemAction::ConfirmBootSlot)
        );
        assert_eq!(UPDATE_CHANNEL.send(UpdateStatus::Verifying), Ok(()));
        assert_eq!(UPDATE_CHANNEL.try_recv(), Some(UpdateStatus::Verifying));

        let pid = list_tasks()[0].pid;
        assert!(kill_task(pid));
        assert!(list_tasks().is_empty());
    }
}
