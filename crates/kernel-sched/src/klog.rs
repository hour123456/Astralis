//! Ring-buffer kernel log (`dmesg`) readable by the Terminal `dmesg` command and Event Log Viewer.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use astralis_abi::SpinLock;

/// Default fixed ring capacity of the kernel `dmesg` buffer (512 entries).
pub const KLOG_CAPACITY: usize = 512;

/// Severity level for kernel log records.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum LogLevel {
    Debug = 0,
    #[default]
    Info = 1,
    Warn = 2,
    Error = 3,
}

impl LogLevel {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Debug => "DEBUG",
            Self::Info => "INFO",
            Self::Warn => "WARN",
            Self::Error => "ERROR",
        }
    }

    pub const fn short_tag(self) -> &'static str {
        match self {
            Self::Debug => "DBG",
            Self::Info => "INF",
            Self::Warn => "WRN",
            Self::Error => "ERR",
        }
    }
}

impl fmt::Display for LogLevel {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A single structured record stored in the kernel log ring buffer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub seq: u64,
    pub timestamp_ms: u64,
    pub level: LogLevel,
    pub subsystem: String,
    pub message: String,
}

impl LogEntry {
    /// Formats the entry as a canonical `dmesg` line (`[    1.234] [INFO ] [sched] message`).
    pub fn format_dmesg_line(&self) -> String {
        let secs = self.timestamp_ms / 1000;
        let millis = self.timestamp_ms % 1000;
        format!(
            "[{:5}.{:03}] [{:<5}] [{}] {}",
            secs,
            millis,
            self.level.as_str(),
            self.subsystem,
            self.message
        )
    }
}

/// Fixed-capacity circular buffer storing structured kernel log entries.
#[derive(Debug)]
pub struct KernelLog {
    capacity: usize,
    entries: Vec<Option<LogEntry>>,
    head: usize,
    len: usize,
    next_seq: u64,
    overwritten: u64,
}

impl KernelLog {
    /// Creates an empty `KernelLog` with the default 512-entry capacity (`const fn` for statics).
    pub const fn new() -> Self {
        Self::with_capacity(KLOG_CAPACITY)
    }

    /// Creates an empty `KernelLog` with a custom fixed ring capacity (clamped to `>= 1`).
    pub const fn with_capacity(capacity: usize) -> Self {
        let cap = if capacity == 0 { 1 } else { capacity };
        Self {
            capacity: cap,
            entries: Vec::new(),
            head: 0,
            len: 0,
            next_seq: 1,
            overwritten: 0,
        }
    }

    fn ensure_allocated(&mut self) {
        if self.entries.is_empty() {
            self.entries.resize_with(self.capacity, || None);
        }
    }

    /// Appends a log entry, overwriting the oldest entry when the ring buffer is full.
    ///
    /// Returns the monotonically increasing sequence number assigned to the record.
    pub fn push(
        &mut self,
        timestamp_ms: u64,
        level: LogLevel,
        subsystem: &str,
        message: impl Into<String>,
    ) -> u64 {
        self.ensure_allocated();

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);

        let entry = LogEntry {
            seq,
            timestamp_ms,
            level,
            subsystem: String::from(subsystem),
            message: message.into(),
        };

        if self.len < self.capacity {
            let idx = (self.head + self.len) % self.capacity;
            self.entries[idx] = Some(entry);
            self.len += 1;
        } else {
            // Ring wrap-around: overwrite oldest slot at `head` and advance `head`.
            self.entries[self.head] = Some(entry);
            self.head = (self.head + 1) % self.capacity;
            self.overwritten = self.overwritten.saturating_add(1);
        }

        seq
    }

    /// Returns the fixed maximum entry capacity of this ring buffer.
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// Returns the number of currently retained log entries (`<= capacity`).
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if no log entries are currently stored.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Returns the total number of entries ever logged (including overwritten ones).
    pub const fn total_logged(&self) -> u64 {
        self.next_seq.saturating_sub(1)
    }

    /// Returns how many oldest entries have been overwritten due to ring wrap-around.
    pub const fn overwritten_count(&self) -> u64 {
        self.overwritten
    }

    /// Returns all currently retained entries in chronological order (oldest first).
    pub fn entries(&self) -> Vec<LogEntry> {
        let mut out = Vec::with_capacity(self.len);
        for i in 0..self.len {
            let idx = (self.head + i) % self.capacity;
            if let Some(entry) = &self.entries[idx] {
                out.push(entry.clone());
            }
        }
        out
    }

    /// Returns entries with `entry.seq > after_seq` in chronological order (for incremental UI tailing).
    pub fn entries_since(&self, after_seq: u64) -> Vec<LogEntry> {
        let mut out = Vec::new();
        for i in 0..self.len {
            let idx = (self.head + i) % self.capacity;
            if let Some(entry) = &self.entries[idx] {
                if entry.seq > after_seq {
                    out.push(entry.clone());
                }
            }
        }
        out
    }

    /// Returns entries matching `entry.level >= min_level` and optional exact `subsystem` tag.
    pub fn entries_filtered(
        &self,
        min_level: LogLevel,
        subsystem: Option<&str>,
    ) -> Vec<LogEntry> {
        let mut out = Vec::new();
        for i in 0..self.len {
            let idx = (self.head + i) % self.capacity;
            if let Some(entry) = &self.entries[idx] {
                let level_ok = entry.level >= min_level;
                let sub_ok = match subsystem {
                    Some(tag) => entry.subsystem == tag,
                    None => true,
                };
                if level_ok && sub_ok {
                    out.push(entry.clone());
                }
            }
        }
        out
    }

    /// Returns up to the most recent `count` entries in chronological order.
    pub fn tail(&self, count: usize) -> Vec<LogEntry> {
        let take = self.len.min(count);
        let skip = self.len - take;
        let mut out = Vec::with_capacity(take);
        for i in skip..self.len {
            let idx = (self.head + i) % self.capacity;
            if let Some(entry) = &self.entries[idx] {
                out.push(entry.clone());
            }
        }
        out
    }

    /// Formats the full retained log buffer as newline-delimited `dmesg` text.
    pub fn format_dmesg(&self) -> String {
        let mut out = String::new();
        for i in 0..self.len {
            let idx = (self.head + i) % self.capacity;
            if let Some(entry) = &self.entries[idx] {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&entry.format_dmesg_line());
            }
        }
        out
    }

    /// Clears all buffered entries while preserving monotonic sequence numbering.
    pub fn clear(&mut self) {
        for slot in self.entries.iter_mut() {
            *slot = None;
        }
        self.head = 0;
        self.len = 0;
    }
}

impl Default for KernelLog {
    fn default() -> Self {
        Self::new()
    }
}

/// Global 512-entry kernel `dmesg` ring buffer protected by a `SpinLock`.
static GLOBAL_KLOG: SpinLock<KernelLog> = SpinLock::new(KernelLog::new());

/// Appends an entry to the global kernel `dmesg` ring buffer with an explicit timestamp.
pub fn log(
    timestamp_ms: u64,
    level: LogLevel,
    subsystem: &str,
    message: impl Into<String>,
) -> u64 {
    GLOBAL_KLOG
        .lock()
        .push(timestamp_ms, level, subsystem, message)
}

/// Appends a formatted message to the global kernel `dmesg` ring buffer.
pub fn log_fmt(
    timestamp_ms: u64,
    level: LogLevel,
    subsystem: &str,
    args: fmt::Arguments<'_>,
) -> u64 {
    let msg = format!("{args}");
    log(timestamp_ms, level, subsystem, msg)
}

/// Appends an entry using the scheduler's current uptime timestamp.
pub fn log_now(level: LogLevel, subsystem: &str, message: impl Into<String>) -> u64 {
    let now = crate::scheduler::uptime_ms();
    log(now, level, subsystem, message)
}

/// Convenience helper for logging a `LogLevel::Info` message.
pub fn info(subsystem: &str, message: &str) -> u64 {
    log_now(LogLevel::Info, subsystem, message)
}

/// Convenience helper for logging a `LogLevel::Warn` message.
pub fn warn(subsystem: &str, message: &str) -> u64 {
    log_now(LogLevel::Warn, subsystem, message)
}

/// Convenience helper for logging a `LogLevel::Error` message.
pub fn error(subsystem: &str, message: &str) -> u64 {
    log_now(LogLevel::Error, subsystem, message)
}

/// Convenience helper for logging a `LogLevel::Debug` message.
pub fn debug(subsystem: &str, message: &str) -> u64 {
    log_now(LogLevel::Debug, subsystem, message)
}

/// Reads all entries currently retained in the global `dmesg` buffer (oldest first).
pub fn read_dmesg() -> Vec<LogEntry> {
    GLOBAL_KLOG.lock().entries()
}

/// Reads entries logged after sequence number `after_seq`.
pub fn read_dmesg_since(after_seq: u64) -> Vec<LogEntry> {
    GLOBAL_KLOG.lock().entries_since(after_seq)
}

/// Reads entries filtered by minimum severity level and optional subsystem tag.
pub fn read_dmesg_filtered(min_level: LogLevel, subsystem: Option<&str>) -> Vec<LogEntry> {
    GLOBAL_KLOG.lock().entries_filtered(min_level, subsystem)
}

/// Reads up to the newest `count` entries from the global `dmesg` buffer.
pub fn read_dmesg_tail(count: usize) -> Vec<LogEntry> {
    GLOBAL_KLOG.lock().tail(count)
}

/// Renders the entire global `dmesg` buffer as newline-separated text.
pub fn format_dmesg() -> String {
    GLOBAL_KLOG.lock().format_dmesg()
}

/// Returns the current number of retained entries in the global `dmesg` buffer.
pub fn dmesg_len() -> usize {
    GLOBAL_KLOG.lock().len()
}

/// Clears all entries in the global `dmesg` ring buffer.
pub fn clear_dmesg() {
    GLOBAL_KLOG.lock().clear();
}

/// Logs an informational message to the global kernel `dmesg` ring buffer.
#[macro_export]
macro_rules! klog_info {
    ($sub:expr, $($arg:tt)*) => {
        $crate::klog::log_fmt(
            $crate::scheduler::uptime_ms(),
            $crate::klog::LogLevel::Info,
            $sub,
            core::format_args!($($arg)*),
        )
    };
}

/// Logs a warning message to the global kernel `dmesg` ring buffer.
#[macro_export]
macro_rules! klog_warn {
    ($sub:expr, $($arg:tt)*) => {
        $crate::klog::log_fmt(
            $crate::scheduler::uptime_ms(),
            $crate::klog::LogLevel::Warn,
            $sub,
            core::format_args!($($arg)*),
        )
    };
}

/// Logs an error message to the global kernel `dmesg` ring buffer.
#[macro_export]
macro_rules! klog_error {
    ($sub:expr, $($arg:tt)*) => {
        $crate::klog::log_fmt(
            $crate::scheduler::uptime_ms(),
            $crate::klog::LogLevel::Error,
            $sub,
            core::format_args!($($arg)*),
        )
    };
}

/// Logs a debug message to the global kernel `dmesg` ring buffer.
#[macro_export]
macro_rules! klog_debug {
    ($sub:expr, $($arg:tt)*) => {
        $crate::klog::log_fmt(
            $crate::scheduler::uptime_ms(),
            $crate::klog::LogLevel::Debug,
            $sub,
            core::format_args!($($arg)*),
        )
    };
}
