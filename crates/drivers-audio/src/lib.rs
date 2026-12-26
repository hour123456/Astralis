//! Intel HD Audio (`04:03`) controller/codec driver and system alert audio output.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{AudioDevice, AudioDeviceInfo};
use drivers_platform as _;
use kernel_arch as _;
use kernel_mm as _;
