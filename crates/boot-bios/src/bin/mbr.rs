//! Astralis OS Legacy BIOS 512-byte MBR (`mbr.bin`) for Installed HDD/SSD Boot.
//!
//! # Execution Flow
//! 1. BIOS loads this 512-byte sector at `0x0000:0x7C00` with boot drive in `DL`.
//! 2. Immediately relocates all 512 bytes from `0x7C00` to `0x0600` while preserving `DL`.
//! 3. Reads `stage2_sectors` (default `64` = 32 KiB) from `stage2_lba` (default LBA `34`,
//!    GPT BIOS Boot Partition) to `0x0000:0x7C00` via BIOS `INT 13h AH=0x42`.
//! 4. Verifies `"ASTB"` magic at `0x7C08` (`BiosBootHeader`).
//! 5. Restores `DL` and jumps to `0x0000:0x7C00`.
//!
//! # Preserved Standard MBR Regions
//! - `0x01A8..0x01B8`: `MbrPatchHeader` (`b"AMBR"`, `stage2_lba: u64`, `stage2_sectors: u16`)
//! - `0x01B8..0x01BE`: 6-byte disk signature (untouched by code)
//! - `0x01BE..0x01FE`: 64-byte 4-entry MBR partition table (untouched by code)
//! - `0x01FE..0x0200`: `0x55 0xAA` MBR boot signature

#![no_std]
#![no_main]

use core::alloc::{GlobalAlloc, Layout};
use core::arch::global_asm;
use core::panic::PanicInfo;

use boot_bios::header::MbrPatchHeader;

struct StubAllocator;

unsafe impl GlobalAlloc for StubAllocator {
    unsafe fn alloc(&self, _layout: Layout) -> *mut u8 {
        core::ptr::null_mut()
    }
    unsafe fn dealloc(&self, _ptr: *mut u8, _layout: Layout) {}
}

#[global_allocator]
static ALLOCATOR: StubAllocator = StubAllocator;

/// Patchable Stage 2 LBA & sector count header at fixed offset `0x01A8`.
#[used]
#[no_mangle]
#[link_section = ".mbr_patch"]
pub static MBR_PATCH_HEADER: MbrPatchHeader = MbrPatchHeader::default_gpt();

/// Disk signature (`0x1B8..0x1BE`) + standard 64-byte partition table (`0x1BE..0x1FE`).
#[used]
#[no_mangle]
#[link_section = ".mbr_part_table"]
pub static MBR_PART_TABLE_AREA: [u8; 70] = [0u8; 70];

/// Standard Legacy BIOS MBR boot signature at `0x01FE..0x0200`.
#[used]
#[no_mangle]
#[link_section = ".mbr_sig"]
pub static MBR_BOOT_SIG: [u8; 2] = [0x55, 0xAA];

global_asm!(
    r#"
    .section .mbr_code, "ax"
    .code16
    .global _start
    _start:
        # Step 1: Relocate MBR from 0x0000:0x7C00 -> 0x0000:0x0600 (DL untouched!).
        cli
        cld
        xorw %ax, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %ss
        movw $0x7C00, %sp
        movw $0x7C00, %si
        movw $0x0600, %di
        movw $256, %cx
        rep movsw
        ljmp $0x0000, $mbr_relocated

    mbr_relocated:
        # Save BIOS boot drive DL in low scratch 0x0500.
        movb %dl, 0x0500

        # Minimal COM1 (0x3F8) banner "[MBR] " so headless QEMU logs MBR handoff.
        movw $0x3F9, %dx
        xorb %al, %al
        outb %al, %dx
        movw $0x3FB, %dx
        movb $0x80, %al
        outb %al, %dx
        movw $0x3F8, %dx
        movb $0x01, %al
        outb %al, %dx
        movw $0x3F9, %dx
        xorb %al, %al
        outb %al, %dx
        movw $0x3FB, %dx
        movb $0x03, %al
        outb %al, %dx
        movw $mbr_msg_ok, %si
        callw mbr_puts

        # Read stage2_sectors (offset 0x01B4 -> 0x07B4) and stage2_lba (0x01AC -> 0x07AC).
        # Load in chunks of up to 32 sectors (16 KiB) starting at 0x07C0:0x0000 (phys 0x7C00).
        movw 0x07B4, %bx                # remaining sectors (default 64 = 32 KiB)
        testw %bx, %bx
        jnz 1f
        movw $64, %bx
    1:
        movl 0x07AC, %eax               # cur_lba low32 -> scratch 0x0504
        movl %eax, 0x0504
        movl 0x07B0, %eax               # cur_lba high32 -> scratch 0x0508
        movl %eax, 0x0508
        movw $0x07C0, %di               # dest_seg (0x07C0:0x0000 = phys 0x7C00)

    .Lmbr_read_loop:
        testw %bx, %bx
        jz .Lmbr_loaded

        movw %bx, %cx
        cmpw $32, %cx
        jbe 2f
        movw $32, %cx                   # Max 32 sectors (16 KiB) per INT 13h call
    2:
        # Build 16-byte DAP at 0x0510.
        movb $0x10, 0x0510
        movb $0x00, 0x0511
        movw %cx, 0x0512                # count
        movw $0x0000, 0x0514            # offset
        movw %di, 0x0516                # segment
        movl 0x0504, %eax
        movl %eax, 0x0518               # lba low
        movl 0x0508, %eax
        movl %eax, 0x051C               # lba high

        pushw %bx
        pushw %cx
        pushw %di
        movb 0x0500, %dl                # boot drive
        movw $0x0510, %si
        movb $0x42, %ah                 # INT 13h Extended Read
        sti
        int $0x13
        cli
        popw %di
        popw %cx
        popw %bx
        jc .Lmbr_err

        # Advance cur_lba += CX, dest_seg += CX * 32 (512 / 16), rem -= CX.
        movzwl %cx, %eax
        addl %eax, 0x0504
        adcl $0, 0x0508
        movw %cx, %ax
        shlw $5, %ax
        addw %ax, %di
        subw %cx, %bx
        jmp .Lmbr_read_loop

    .Lmbr_loaded:
        # Verify "ASTB" magic at 0x7C08 before transferring control.
        cmpl $0x42545341, 0x7C08
        jne .Lmbr_err

        # Restore boot drive DL and jump to bios_stage.bin at 0x0000:0x7C00!
        movb 0x0500, %dl
        xorw %ax, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %ss
        movw $0x7C00, %sp
        ljmp $0x0000, $0x7C00

    .Lmbr_err:
        movw $mbr_msg_err, %si
        callw mbr_puts
    .Lmbr_halt:
        cli
        hlt
        jmp .Lmbr_halt

    mbr_puts:
        lodsb
        testb %al, %al
        jz 2f
        movb %al, %ah
        movw $0x3FD, %dx
        movw $0x4000, %cx
    1:
        inb %dx, %al
        testb $0x20, %al
        jnz 3f
        decw %cx
        jnz 1b
    3:
        movw $0x3F8, %dx
        movb %ah, %al
        outb %al, %dx
        jmp mbr_puts
    2:
        retw

    mbr_msg_ok:  .asciz "[MBR] "
    mbr_msg_err: .asciz "ERR\r\n"
    "#,
    options(att_syntax)
);

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    loop {
        unsafe {
            core::arch::asm!("cli; hlt", options(nomem, nostack));
        }
    }
}
