//! Global Rust heap allocator backed by UEFI Boot Services `AllocatePool` / `FreePool`.
//!
//! UEFI `AllocatePool` only guarantees 8-byte alignment; this wrapper supports
//! arbitrary power-of-two alignments by over-allocating and storing the raw
//! pool pointer immediately before the aligned user pointer.
//!
//! `disable()` MUST be called prior to `ExitBootServices` so no code can ever
//! invoke Boot Services memory functions after firmware handover.

use core::alloc::{GlobalAlloc, Layout};
use core::ffi::c_void;
use core::ptr;
use core::sync::atomic::{AtomicPtr, Ordering};

use crate::uefi::{is_error, BootServices, MemoryType};

static BOOT_SERVICES: AtomicPtr<BootServices> = AtomicPtr::new(ptr::null_mut());

/// Registers the active UEFI `BootServices` table for heap allocations.
pub fn init(bs: *mut BootServices) {
    BOOT_SERVICES.store(bs, Ordering::Release);
}

/// Disables pool allocations/deallocations prior to calling `ExitBootServices`.
pub fn disable() {
    BOOT_SERVICES.store(ptr::null_mut(), Ordering::Release);
}

pub struct UefiPoolAllocator;

unsafe impl GlobalAlloc for UefiPoolAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let bs = BOOT_SERVICES.load(Ordering::Acquire);
        if bs.is_null() {
            return ptr::null_mut();
        }

        let size = layout.size().max(1);
        let align = layout.align().max(core::mem::align_of::<*mut c_void>());

        // Allocate space for: [padding .. raw_ptr (usize) | aligned payload (size)]
        let header_size = core::mem::size_of::<*mut c_void>();
        let Some(total_size) = size.checked_add(align).and_then(|v| v.checked_add(header_size))
        else {
            return ptr::null_mut();
        };

        let mut raw_ptr: *mut c_void = ptr::null_mut();
        let status = ((*bs).allocate_pool)(MemoryType::LoaderData, total_size, &mut raw_ptr);
        if is_error(status) || raw_ptr.is_null() {
            return ptr::null_mut();
        }

        let base_addr = raw_ptr as usize + header_size;
        let aligned_addr = (base_addr + align - 1) & !(align - 1);
        let stored_raw_slot = (aligned_addr - header_size) as *mut *mut c_void;
        stored_raw_slot.write(raw_ptr);

        aligned_addr as *mut u8
    }

    unsafe fn dealloc(&self, ptr: *mut u8, _layout: Layout) {
        if ptr.is_null() {
            return;
        }
        let bs = BOOT_SERVICES.load(Ordering::Acquire);
        if bs.is_null() {
            return;
        }

        let header_size = core::mem::size_of::<*mut c_void>();
        let stored_raw_slot = (ptr as usize - header_size) as *const *mut c_void;
        let raw_ptr = stored_raw_slot.read();
        let _ = ((*bs).free_pool)(raw_ptr);
    }
}

#[global_allocator]
static ALLOCATOR: UefiPoolAllocator = UefiPoolAllocator;
