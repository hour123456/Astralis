//! Astralis OS Pure Rust UEFI Bootloader (`BOOTX64.EFI`) stub.

#![no_std]
#![no_main]

extern crate alloc;

use core::alloc::{GlobalAlloc, Layout};
use core::panic::PanicInfo;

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
pub extern "efiapi" fn efi_main(_image_handle: *mut core::ffi::c_void, _system_table: *mut core::ffi::c_void) -> usize {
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
