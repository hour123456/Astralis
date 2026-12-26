//! Built-in Aero desktop applications: File Explorer, Astralis Shell Terminal,
//! Task Manager, Device Manager, Control Panel / Updater, Notepad, and Calculator.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use aero_wm as _;
pub use astralis_abi::{HardwareInventory, Language, SystemAction};
use astralis_font as _;
use astralis_fs as _;
use astralis_updater as _;
