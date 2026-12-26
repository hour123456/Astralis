//! Bounded multi-producer/multi-consumer IPC channels and lock-free SPSC ring buffer
//! for kernel <-> driver <-> desktop/updater event passing.

use alloc::vec::Vec;
use core::cell::UnsafeCell;
use core::fmt;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use astralis_abi::{InputEvent, SpinLock, SystemAction, UpdateStatus};

/// Error returned when sending into a bounded [`Channel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChannelError<T> {
    /// Channel buffer is full (backpressure). Returns the unsent message.
    Full(T),
    /// Channel has been closed. Returns the unsent message.
    Closed(T),
}

impl<T> ChannelError<T> {
    /// Extracts the unsent payload returned by the failed send.
    pub fn into_inner(self) -> T {
        match self {
            Self::Full(v) | Self::Closed(v) => v,
        }
    }

    pub const fn is_full(&self) -> bool {
        matches!(self, Self::Full(_))
    }

    pub const fn is_closed(&self) -> bool {
        matches!(self, Self::Closed(_))
    }
}

impl<T> fmt::Display for ChannelError<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Full(_) => f.write_str("IPC channel is full"),
            Self::Closed(_) => f.write_str("IPC channel is closed"),
        }
    }
}

/// Snapshot statistics for an IPC [`Channel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ChannelStats {
    pub capacity: usize,
    pub len: usize,
    pub total_sent: u64,
    pub total_received: u64,
    pub total_dropped: u64,
    pub closed: bool,
}

struct RingInner<T> {
    buf: Vec<Option<T>>,
    head: usize,
    tail: usize,
    len: usize,
}

impl<T> RingInner<T> {
    const fn new() -> Self {
        Self {
            buf: Vec::new(),
            head: 0,
            tail: 0,
            len: 0,
        }
    }

    fn ensure_allocated(&mut self, capacity: usize) {
        if self.buf.is_empty() {
            self.buf.resize_with(capacity, || None);
        }
    }
}

/// Fast bounded FIFO MPMC IPC channel with `const fn` construction, zero post-init allocations,
/// backpressure on full buffers, and lock-free `len()` / empty-check fast paths.
pub struct Channel<T> {
    capacity: usize,
    count: AtomicUsize,
    closed: AtomicBool,
    total_sent: AtomicU64,
    total_received: AtomicU64,
    total_dropped: AtomicU64,
    inner: SpinLock<RingInner<T>>,
}

impl<T> Channel<T> {
    /// Creates a new bounded `Channel` with the requested `capacity` (clamped to `>= 1`).
    ///
    /// This constructor is `const fn`, allowing channels to be declared directly as `static`s.
    pub const fn new(capacity: usize) -> Self {
        let cap = if capacity == 0 { 1 } else { capacity };
        Self {
            capacity: cap,
            count: AtomicUsize::new(0),
            closed: AtomicBool::new(false),
            total_sent: AtomicU64::new(0),
            total_received: AtomicU64::new(0),
            total_dropped: AtomicU64::new(0),
            inner: SpinLock::new(RingInner::new()),
        }
    }

    /// Attempts to enqueue `msg` without blocking.
    ///
    /// Returns `Err(ChannelError::Full(msg))` when at capacity (backpressure) or
    /// `Err(ChannelError::Closed(msg))` when the channel has been closed.
    pub fn send(&self, msg: T) -> Result<(), ChannelError<T>> {
        if self.closed.load(Ordering::Acquire) {
            self.total_dropped.fetch_add(1, Ordering::Relaxed);
            return Err(ChannelError::Closed(msg));
        }

        let mut guard = self.inner.lock();
        if self.closed.load(Ordering::Acquire) {
            self.total_dropped.fetch_add(1, Ordering::Relaxed);
            return Err(ChannelError::Closed(msg));
        }

        if guard.len >= self.capacity {
            self.total_dropped.fetch_add(1, Ordering::Relaxed);
            return Err(ChannelError::Full(msg));
        }

        guard.ensure_allocated(self.capacity);
        let tail = guard.tail;
        guard.buf[tail] = Some(msg);
        guard.tail = (tail + 1) % self.capacity;
        guard.len += 1;
        self.count.store(guard.len, Ordering::Release);
        self.total_sent.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Alias for [`Channel::send`].
    #[inline]
    pub fn try_send(&self, msg: T) -> Result<(), ChannelError<T>> {
        self.send(msg)
    }

    /// Enqueues `msg`, evicting and returning the oldest buffered item if the channel is full.
    ///
    /// Useful for high-frequency pointer/telemetry streams where freshness beats keeping stale samples.
    pub fn send_overwrite(&self, msg: T) -> Result<Option<T>, ChannelError<T>> {
        if self.closed.load(Ordering::Acquire) {
            self.total_dropped.fetch_add(1, Ordering::Relaxed);
            return Err(ChannelError::Closed(msg));
        }

        let mut guard = self.inner.lock();
        if self.closed.load(Ordering::Acquire) {
            self.total_dropped.fetch_add(1, Ordering::Relaxed);
            return Err(ChannelError::Closed(msg));
        }

        guard.ensure_allocated(self.capacity);
        let evicted = if guard.len >= self.capacity {
            let head = guard.head;
            let old = guard.buf[head].take();
            guard.head = (head + 1) % self.capacity;
            guard.len -= 1;
            self.total_dropped.fetch_add(1, Ordering::Relaxed);
            old
        } else {
            None
        };

        let tail = guard.tail;
        guard.buf[tail] = Some(msg);
        guard.tail = (tail + 1) % self.capacity;
        guard.len += 1;
        self.count.store(guard.len, Ordering::Release);
        self.total_sent.fetch_add(1, Ordering::Relaxed);
        Ok(evicted)
    }

    /// Dequeues the oldest message in FIFO order, or returns `None` if empty.
    pub fn try_recv(&self) -> Option<T> {
        // Lock-free empty fast path for polling loops.
        if self.count.load(Ordering::Acquire) == 0 {
            return None;
        }

        let mut guard = self.inner.lock();
        if guard.len == 0 {
            return None;
        }

        let head = guard.head;
        let item = guard.buf[head].take();
        guard.head = (head + 1) % self.capacity;
        guard.len -= 1;
        self.count.store(guard.len, Ordering::Release);
        if item.is_some() {
            self.total_received.fetch_add(1, Ordering::Relaxed);
        }
        item
    }

    /// Drains up to `max` messages into `out` under a single lock acquisition.
    pub fn drain_into(&self, out: &mut Vec<T>, max: usize) -> usize {
        if max == 0 || self.count.load(Ordering::Acquire) == 0 {
            return 0;
        }

        let mut guard = self.inner.lock();
        let to_take = guard.len.min(max);
        if to_take == 0 {
            return 0;
        }

        out.reserve(to_take);
        let mut taken = 0usize;
        while taken < to_take {
            let head = guard.head;
            if let Some(item) = guard.buf[head].take() {
                out.push(item);
                taken += 1;
            }
            guard.head = (head + 1) % self.capacity;
            guard.len -= 1;
        }
        self.count.store(guard.len, Ordering::Release);
        self.total_received.fetch_add(taken as u64, Ordering::Relaxed);
        taken
    }

    /// Returns the current number of buffered messages (lock-free).
    #[inline]
    pub fn len(&self) -> usize {
        self.count.load(Ordering::Acquire)
    }

    /// Returns the fixed maximum capacity of this channel.
    #[inline]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns `true` if no messages are currently buffered.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns `true` if the channel is at full capacity.
    #[inline]
    pub fn is_full(&self) -> bool {
        self.len() >= self.capacity
    }

    /// Closes the channel so future sends fail with [`ChannelError::Closed`].
    /// Already-buffered items remain readable via [`Channel::try_recv`].
    pub fn close(&self) {
        self.closed.store(true, Ordering::Release);
    }

    /// Re-opens a closed channel (useful for driver resets or test cleanup).
    pub fn reopen(&self) {
        self.closed.store(false, Ordering::Release);
    }

    /// Returns `true` if the channel has been closed.
    #[inline]
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    /// Drops all currently queued messages in the channel.
    pub fn clear(&self) {
        let mut guard = self.inner.lock();
        for slot in guard.buf.iter_mut() {
            *slot = None;
        }
        guard.head = 0;
        guard.tail = 0;
        guard.len = 0;
        self.count.store(0, Ordering::Release);
    }

    /// Returns cumulative channel telemetry.
    pub fn stats(&self) -> ChannelStats {
        ChannelStats {
            capacity: self.capacity,
            len: self.len(),
            total_sent: self.total_sent.load(Ordering::Relaxed),
            total_received: self.total_received.load(Ordering::Relaxed),
            total_dropped: self.total_dropped.load(Ordering::Relaxed),
            closed: self.is_closed(),
        }
    }
}

impl<T> fmt::Debug for Channel<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Channel")
            .field("capacity", &self.capacity)
            .field("len", &self.len())
            .field("closed", &self.is_closed())
            .finish()
    }
}

/// Wait-free, lock-free single-producer/single-consumer (SPSC) ring buffer with power-of-two capacity `N`.
///
/// Ideal for zero-lock interrupt-handler to worker-thread streaming.
pub struct SpscChannel<T, const N: usize> {
    head: AtomicUsize,
    tail: AtomicUsize,
    slots: [UnsafeCell<MaybeUninit<T>>; N],
}

// SAFETY: With SPSC discipline (one writer using `send`, one reader using `try_recv`),
// Acquire/Release synchronization on `head`/`tail` guarantees disjoint slot ownership.
unsafe impl<T: Send, const N: usize> Sync for SpscChannel<T, N> {}
unsafe impl<T: Send, const N: usize> Send for SpscChannel<T, N> {}

impl<T, const N: usize> SpscChannel<T, N> {
    /// Creates a new empty lock-free SPSC ring buffer.
    ///
    /// Compile-time panics if `N < 2` or `N` is not a power of two.
    pub const fn new() -> Self {
        assert!(N >= 2 && (N & (N - 1)) == 0, "SpscChannel capacity N must be a power of two >= 2");
        Self {
            head: AtomicUsize::new(0),
            tail: AtomicUsize::new(0),
            slots: [const { UnsafeCell::new(MaybeUninit::uninit()) }; N],
        }
    }

    /// Fixed maximum number of items storable simultaneously.
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Returns the number of queued items.
    pub fn len(&self) -> usize {
        let tail = self.tail.load(Ordering::Acquire);
        let head = self.head.load(Ordering::Acquire);
        tail.wrapping_sub(head)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn is_full(&self) -> bool {
        self.len() >= N
    }

    /// Enqueues `value` without locking (must only be called by the single producer).
    pub fn send(&self, value: T) -> Result<(), ChannelError<T>> {
        let tail = self.tail.load(Ordering::Relaxed);
        let head = self.head.load(Ordering::Acquire);
        if tail.wrapping_sub(head) >= N {
            return Err(ChannelError::Full(value));
        }

        let idx = tail & (N - 1);
        // SAFETY: Producer exclusively owns slot `idx` while `tail - head < N`.
        unsafe {
            (*self.slots[idx].get()).write(value);
        }
        self.tail.store(tail.wrapping_add(1), Ordering::Release);
        Ok(())
    }

    /// Dequeues the oldest item without locking (must only be called by the single consumer).
    pub fn try_recv(&self) -> Option<T> {
        let head = self.head.load(Ordering::Relaxed);
        let tail = self.tail.load(Ordering::Acquire);
        if head == tail {
            return None;
        }

        let idx = head & (N - 1);
        // SAFETY: Slot `idx` was initialized by producer prior to the Release store to `tail`.
        let value = unsafe { (*self.slots[idx].get()).assume_init_read() };
        self.head.store(head.wrapping_add(1), Ordering::Release);
        Some(value)
    }
}

impl<T, const N: usize> Default for SpscChannel<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Drop for SpscChannel<T, N> {
    fn drop(&mut self) {
        while self.try_recv().is_some() {}
    }
}

/// Global IPC channel carrying hardware input events (`PS/2`, `USB HID`, `vmmouse`) to the UI layer.
pub static INPUT_CHANNEL: Channel<InputEvent> = Channel::new(256);

/// Global IPC channel carrying desktop/installer [`SystemAction`] requests back to the kernel.
pub static ACTION_CHANNEL: Channel<SystemAction> = Channel::new(64);

/// Global IPC channel carrying [`UpdateStatus`] progress notifications from the A/B updater.
pub static UPDATE_CHANNEL: Channel<UpdateStatus> = Channel::new(32);
