//! Windows Vista/7 Aero Desktop environment: login screen, desktop icons, glossy taskbar,
//! Astralis Start Orb, 2-column searchable Start Menu, Aero Peek, and system tray.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

use aero_apps as _;
use aero_wm as _;
pub use astralis_abi::{AeroThemeColor, Language, SystemAction, SystemTime};
use astralis_font as _;
