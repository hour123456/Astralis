//! Preemptive SMP scheduler, per-CPU runqueues, processes, threads, IPC, timers, and `dmesg` ring buffer.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::SpinLock;
use kernel_arch as _;
use kernel_mm as _;
