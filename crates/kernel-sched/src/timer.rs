//! Kernel software timer subsystem supporting one-shot and periodic millisecond deadlines.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;

/// Unique identifier for a registered software timer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct TimerId(pub u64);

impl TimerId {
    pub const fn new(id: u64) -> Self {
        Self(id)
    }

    pub const fn as_u64(self) -> u64 {
        self.0
    }
}

/// Description of an expired timer event returned by [`TimerManager::poll_expired`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExpiredTimer {
    pub id: TimerId,
    pub tag: u64,
    pub deadline_ms: u64,
    pub fired_at_ms: u64,
    pub periodic: bool,
}

#[derive(Debug, Clone, Copy)]
struct TimerEntry {
    deadline_ms: u64,
    interval_ms: Option<u64>,
    tag: u64,
}

/// Deterministic software timer manager for kernel subsystems, drivers, and watchdogs.
#[derive(Debug, Default)]
pub struct TimerManager {
    next_id: u64,
    timers: BTreeMap<TimerId, TimerEntry>,
}

impl TimerManager {
    /// Creates an empty [`TimerManager`].
    pub const fn new() -> Self {
        Self {
            next_id: 1,
            timers: BTreeMap::new(),
        }
    }

    /// Schedules a one-shot timer firing when `now_ms >= deadline_ms`.
    pub fn schedule_once(&mut self, deadline_ms: u64, tag: u64) -> TimerId {
        let id = TimerId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.timers.insert(
            id,
            TimerEntry {
                deadline_ms,
                interval_ms: None,
                tag,
            },
        );
        id
    }

    /// Schedules a periodic timer firing at `first_deadline_ms` and every `interval_ms` thereafter.
    pub fn schedule_periodic(
        &mut self,
        first_deadline_ms: u64,
        interval_ms: u64,
        tag: u64,
    ) -> TimerId {
        let id = TimerId(self.next_id);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        let period = interval_ms.max(1);
        self.timers.insert(
            id,
            TimerEntry {
                deadline_ms: first_deadline_ms,
                interval_ms: Some(period),
                tag,
            },
        );
        id
    }

    /// Cancels an active timer. Returns `true` if the timer existed.
    pub fn cancel(&mut self, id: TimerId) -> bool {
        self.timers.remove(&id).is_some()
    }

    /// Returns the number of active timers.
    pub fn len(&self) -> usize {
        self.timers.len()
    }

    /// Returns `true` if no timers are armed.
    pub fn is_empty(&self) -> bool {
        self.timers.is_empty()
    }

    /// Returns the earliest pending deadline in milliseconds, if any timer is armed.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.timers.values().map(|e| e.deadline_ms).min()
    }

    /// Collects all timers with `deadline_ms <= now_ms`, removing one-shot timers and
    /// advancing periodic timers cleanly without drift.
    pub fn poll_expired(&mut self, now_ms: u64) -> Vec<ExpiredTimer> {
        let mut expired = Vec::new();
        let mut to_remove = Vec::new();

        for (&id, entry) in self.timers.iter_mut() {
            if entry.deadline_ms <= now_ms {
                let original_deadline = entry.deadline_ms;
                expired.push(ExpiredTimer {
                    id,
                    tag: entry.tag,
                    deadline_ms: original_deadline,
                    fired_at_ms: now_ms,
                    periodic: entry.interval_ms.is_some(),
                });

                if let Some(period) = entry.interval_ms {
                    // Advance past `now_ms` without accumulating catch-up bursts.
                    let behind = now_ms.saturating_sub(original_deadline);
                    let steps = (behind / period).saturating_add(1);
                    entry.deadline_ms = original_deadline.saturating_add(steps.saturating_mul(period));
                } else {
                    to_remove.push(id);
                }
            }
        }

        for id in to_remove {
            self.timers.remove(&id);
        }

        expired.sort_by_key(|e| (e.deadline_ms, e.id));
        expired
    }
}
