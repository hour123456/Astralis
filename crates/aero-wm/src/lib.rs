//! Windows Vista/7 AeroDWM compositor: SIMD frosted glass blur, glass chrome, Aero Snap,
//! dirty-rect compositing, Korean 2-beolsik IME, and procedural Aurora wallpapers.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{AeroThemeColor, DirtyRect, InputEvent, Language};
use astralis_font as _;
