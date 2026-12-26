//! Astralis OS 64-bit Kernel ELF binary entry stub.

#![no_std]
#![no_main]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::panic::PanicInfo;

use aero_apps as _;
use aero_desktop as _;
use aero_installer as _;
use aero_wm as _;
use astralis_abi::BootInfo;
use astralis_font as _;
use astralis_fs as _;
use astralis_updater as _;
use drivers_audio as _;
use drivers_gpu as _;
use drivers_net as _;
use drivers_platform as _;
use drivers_storage as _;
use kernel_arch as _;
use kernel_mm as _;
use kernel_sched as _;

struct StubAllocator;

unsafe impl GlobalAlloc for StubAllocator {
    unsafe fn alloc(&self, _layout: Layout) -> *mut u8 {
        core::ptr::null_mut()
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOCATOR: StubAllocator = StubAllocator;

#[no_mangle]
pub extern "C" fn _start(_boot_info: *const BootInfo) -> ! {
    let _ = astralis_abi::BOOT_INFO_MAGIC;
    loop {
        core::hint::spin_loop();
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        core::hint::spin_loop();
    }
}
