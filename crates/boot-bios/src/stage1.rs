//! Stage 1 Legacy BIOS bootstrap assembly:
//! 16-bit Real Mode -> A20 -> E820 -> VBE 32bpp -> Chunked INT 13h AH=0x42
//! (2048B El Torito CD & 512B HDD) with PM32 high-memory bounce copy ->
//! 4-level bootstrap paging (0..4 GiB 2 MiB pages) -> 64-bit Long Mode Rust.

use core::arch::global_asm;

global_asm!(
    r#"
    # =========================================================================
    # 0x7C00..0x7C08 : Exact 8-byte 16-bit Real Mode entry stub
    # Immediately followed by 60-byte `BiosBootHeader` at 0x7C08..0x7C44.
    # =========================================================================
    .section .bios_entry, "ax"
    .code16
    .global _start
    _start:
        .byte 0xFA                      # cli
        .byte 0xFC                      # cld
        .byte 0xEA                      # ljmp 0x0000:stage1_entry (normalizes CS:IP)
        .2byte stage1_entry
        .2byte 0x0000
        .byte 0x90                      # nop (total = 8 bytes exact)

    # =========================================================================
    # 0x7C44+ : 16-bit Real Mode Stage 1
    # =========================================================================
    .section .text16, "ax"
    .code16
    .global stage1_entry
    stage1_entry:
        # Preserve BIOS boot drive DL in BL before clearing segments & scratch RAM.
        movb %dl, %bl
        xorw %ax, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs
        movw %ax, %ss
        movl $0x00007C00, %esp

        # Zero Stage 1 scratch, handoff block (0x4FE0), E820 (0x5000), VBE (0x5800), DAP (0x5C00).
        movw $0x4F00, %di
        movw $0x06C0, %cx               # 0x4F00..0x5C80 = 0x0D80 bytes = 0x06C0 words
        rep stosw

        # Save BIOS boot drive into Stage1Handoff.boot_drive (0x4FE0).
        movb %bl, 0x4FE0

        # ---------------------------------------------------------------------
        # Step 2: Initialize COM1 (0x3F8, 115200 8N1) and print "[BIOS] Astralis"
        # ---------------------------------------------------------------------
        callw com1_init16
        movw $msg_banner, %si
        callw com1_puts16

        # ---------------------------------------------------------------------
        # Step 3: Enable A20 Gate (BIOS INT 15h AX=0x2401 + Fast A20 port 0x92)
        # ---------------------------------------------------------------------
        movw $0x2401, %ax
        int $0x15
        inb $0x92, %al
        testb $0x02, %al
        jnz 1f
        orb $0x02, %al
        andb $0xFE, %al                 # Never assert bit 0 (fast CPU reset)
        outb %al, $0x92
    1:
        movw $msg_a20, %si
        callw com1_puts16

        # ---------------------------------------------------------------------
        # Step 4: Query E820 Memory Map -> buffer at 0x5000, count at 0x4FF8
        # ---------------------------------------------------------------------
        xorl %ebx, %ebx
        movw $0x5000, %di
        xorw %bp, %bp
    .Le820_loop:
        movl $1, 20(%di)                # Default ACPI 3.0 extended attr = valid
        movl $0x0000E820, %eax
        movl $24, %ecx
        movl $0x534D4150, %edx          # "SMAP"
        int $0x15
        jc .Le820_done
        cmpl $0x534D4150, %eax
        jne .Le820_done
        cmpl $20, %ecx
        jb .Le820_next
        # Ignore entries with ACPI 3.0 bit 0 == 0 when ecx >= 24.
        cmpl $24, %ecx
        jb .Le820_check_len
        testb $1, 20(%di)
        jz .Le820_next
    .Le820_check_len:
        movl 8(%di), %eax
        orl 12(%di), %eax
        jz .Le820_next
        addw $24, %di
        incw %bp
        cmpw $85, %bp                   # Max 85 * 24 = 2040 bytes (0x5000..0x57F8)
        jae .Le820_done
    .Le820_next:
        testl %ebx, %ebx
        jnz .Le820_loop
    .Le820_done:
        movzwl %bp, %eax
        movl %eax, 0x4FF8               # E820 entry count at 0x4FF8
        movw $msg_e820, %si
        callw com1_puts16

        # ---------------------------------------------------------------------
        # Step 5: Probe VBE 32bpp LFB (prefer 1280x800, 1280x720, 1024x768, 800x600)
        # Saves winning VbeModeInfo at 0x5800 and sets 0x4FFC = 1 on success.
        # ---------------------------------------------------------------------
        callw probe_vbe16

        # ---------------------------------------------------------------------
        # Step 6: Resolve A/B slot from BiosBootHeader (0x7C08) & load ELF + Initrd
        # ---------------------------------------------------------------------
        callw select_slot_and_load16

        movw $msg_lm64, %si
        callw com1_puts16

        # ---------------------------------------------------------------------
        # Step 7: Enter 32-bit Protected Mode -> Bootstrap Paging -> 64-bit Long Mode
        # ---------------------------------------------------------------------
        cli
        lgdtl gdt_desc
        movl %cr0, %eax
        orl $0x00000001, %eax           # CR0.PE = 1
        movl %eax, %cr0
        .byte 0x66, 0xEA                # ljmpl $0x08, $stage1_pm32
        .4byte stage1_pm32
        .2byte 0x0008

    # =========================================================================
    # Helper: COM1 serial init & null-terminated string print (16-bit)
    # =========================================================================
    com1_init16:
        pushw %ax
        pushw %dx
        movw $0x3F9, %dx
        xorb %al, %al
        outb %al, %dx                   # IER = 0 (disable interrupts)
        movw $0x3FB, %dx
        movb $0x80, %al
        outb %al, %dx                   # LCR = DLAB
        movw $0x3F8, %dx
        movb $0x01, %al
        outb %al, %dx                   # DLL = 1 (115200 baud)
        movw $0x3F9, %dx
        xorb %al, %al
        outb %al, %dx                   # DLH = 0
        movw $0x3FB, %dx
        movb $0x03, %al
        outb %al, %dx                   # LCR = 8N1
        movw $0x3FA, %dx
        movb $0xC7, %al
        outb %al, %dx                   # FCR = enable/clear FIFO
        movw $0x3FC, %dx
        movb $0x0B, %al
        outb %al, %dx                   # MCR = RTS/DSR/OUT2
        popw %dx
        popw %ax
        retw

    com1_puts16:
        pushw %ax
        pushw %cx
        pushw %dx
    1:
        lodsb
        testb %al, %al
        jz 3f
        movb %al, %ah
        movw $0x3FD, %dx
        movw $0xFFFF, %cx
    2:
        inb %dx, %al
        testb $0x20, %al
        jnz 4f
        decw %cx
        jnz 2b
    4:
        movw $0x3F8, %dx
        movb %ah, %al
        outb %al, %dx
        jmp 1b
    3:
        popw %dx
        popw %cx
        popw %ax
        retw

    # =========================================================================
    # Helper: VBE 2.0+ 32bpp Linear Framebuffer Probe & Mode Set (16-bit)
    # =========================================================================
    probe_vbe16:
        movw $0xFFFF, 0x4F80            # vbe_best_mode = none
        movw $0, 0x4F82                 # vbe_best_score = 0
        movw $0, 0x4F88                 # vbe_iter_count = 0

        # Request VBE 2.0+ Controller Info into 0x5A00.
        movl $0x32454256, 0x5A00        # "VBE2"
        xorw %ax, %ax
        movw %ax, %es
        movw $0x5A00, %di
        movw $0x4F00, %ax
        int $0x10
        cmpw $0x004F, %ax
        jne .Lvbe_none
        cmpl $0x41534556, 0x5A00        # "VESA"
        jne .Lvbe_none

        # Save VideoModePtr (offset at 0x5A0E, segment at 0x5A10).
        movw 0x5A0E, %ax
        movw %ax, 0x4F84
        movw 0x5A10, %ax
        movw %ax, 0x4F86

    .Lvbe_loop:
        movw 0x4F88, %ax
        cmpw $512, %ax                  # Guard against malformed mode list
        jae .Lvbe_apply
        incw %ax
        movw %ax, 0x4F88

        movw 0x4F86, %ax
        movw %ax, %fs
        movw 0x4F84, %si
        movw %fs:(%si), %cx
        addw $2, %si
        movw %si, 0x4F84

        cmpw $0xFFFF, %cx
        je .Lvbe_apply

        # Query VbeModeInfo for mode CX into 0x5800.
        pushw %cx
        xorw %ax, %ax
        movw %ax, %es
        movw $0x5800, %di
        movw $0x4F01, %ax
        int $0x10
        popw %cx
        cmpw $0x004F, %ax
        jne .Lvbe_loop

        # Require: supported (0x01) | color (0x08) | graphics (0x10) | LFB (0x80) = 0x99.
        movw 0x5800, %ax
        andw $0x0099, %ax
        cmpw $0x0099, %ax
        jne .Lvbe_loop

        # Require 32bpp Direct Color (memory_model == 6) with non-zero LFB phys addr.
        cmpb $32, 0x5819
        jne .Lvbe_loop
        cmpb $6, 0x581B
        jne .Lvbe_loop
        cmpl $0, 0x5828
        je .Lvbe_loop

        # Score resolution: 1280x800 > 1280x720 > 1024x768 > 800x600 > other 800..1920x600..1080 > >=640x480
        movw 0x5812, %ax                # width
        movw 0x5814, %bx                # height
        xorw %dx, %dx                   # score

        cmpw $1280, %ax
        jne 1f
        cmpw $800, %bx
        jne 2f
        movw $1000, %dx
        jmp .Lvbe_score_cmp
    2:
        cmpw $720, %bx
        jne 1f
        movw $900, %dx
        jmp .Lvbe_score_cmp
    1:
        cmpw $1024, %ax
        jne 3f
        cmpw $768, %bx
        jne 3f
        movw $800, %dx
        jmp .Lvbe_score_cmp
    3:
        cmpw $800, %ax
        jne 4f
        cmpw $600, %bx
        jne 4f
        movw $700, %dx
        jmp .Lvbe_score_cmp
    4:
        cmpw $800, %ax
        jb 5f
        cmpw $1920, %ax
        ja 5f
        cmpw $600, %bx
        jb 5f
        cmpw $1080, %bx
        ja 5f
        movw %ax, %dx
        shrw $4, %dx
        addw $100, %dx
        jmp .Lvbe_score_cmp
    5:
        cmpw $640, %ax
        jb .Lvbe_loop
        cmpw $480, %bx
        jb .Lvbe_loop
        movw $50, %dx

    .Lvbe_score_cmp:
        cmpw 0x4F82, %dx
        jbe .Lvbe_loop
        movw %dx, 0x4F82
        movw %cx, 0x4F80
        jmp .Lvbe_loop

    .Lvbe_apply:
        movw 0x4F80, %cx
        cmpw $0xFFFF, %cx
        je .Lvbe_none

        # Re-populate 0x5800 with the exact VbeModeInfo of the winning mode!
        xorw %ax, %ax
        movw %ax, %es
        movw $0x5800, %di
        movw $0x4F01, %ax
        int $0x10
        cmpw $0x004F, %ax
        jne .Lvbe_none

        # Activate mode with Linear Framebuffer bit (bit 14 = 0x4000).
        movw $0x4F02, %ax
        movw 0x4F80, %bx
        orw $0x4000, %bx
        int $0x10
        cmpw $0x004F, %ax
        jne .Lvbe_none

        movl $1, 0x4FFC                 # Stage1Handoff.vbe_valid = 1
        movw $msg_vbe_ok, %si
        callw com1_puts16
        retw

    .Lvbe_none:
        movl $0, 0x4FFC
        movw $msg_vbe_none, %si
        callw com1_puts16
        retw

    # =========================================================================
    # Helper: A/B Slot Selection + Chunked INT 13h AH=0x42 Disk Loader
    # =========================================================================
    select_slot_and_load16:
        # Verify BiosBootHeader magic "ASTB" at 0x7C08.
        cmpl $0x42545341, 0x7C08        # "ASTB" little-endian
        jne .Lbad_header

        # Configure sector_size (2048 for ISO, 512 for HDD) and max sectors per 32 KiB read.
        movzwl 0x7C0E, %eax             # sector_size
        testl %eax, %eax
        jnz 1f
        movl $512, %eax
    1:
        movl %eax, 0x4F90               # disk_sector_size
        movw %ax, %cx
        movw $32768, %ax                # 32 KiB bounce buffer at 0x10000
        xorw %dx, %dx
        divw %cx                        # ax = 32768 / sector_size (16 for 2048B, 64 for 512B)
        testw %ax, %ax
        jnz 2f
        movw $1, %ax
    2:
        movw %ax, 0x4F94                # disk_max_sectors

        # Resolve active/pending slot & watchdog rollback matching BootSlotConfig.
        movb 0x7C11, %al                # active_slot
        cmpb $1, %al
        je 3f
        xorb %al, %al
    3:
        movb 0x7C12, %bl                # pending_slot (0xFF = none)
        xorb %bh, %bh                   # fallback_triggered = 0
        cmpb $0xFF, %bl
        je .Lslot_chosen
        cmpb $1, %bl
        ja .Lslot_chosen

        # pending_slot is 0 or 1: check boot_attempts at 0x7C13.
        movb 0x7C13, %cl
        testb %cl, %cl
        jz .Lslot_rollback
        decb %cl
        movb %cl, 0x7C13
        movb %bl, %al                   # Boot pending_slot
        jmp .Lslot_chosen
    .Lslot_rollback:
        movb $1, %bh                    # Rollback to active_slot; fallback_triggered = 1

    .Lslot_chosen:
        # Defensive check: if chosen slot has 0 kernel_bytes, try alternate slot.
        cmpb $1, %al
        je .Lcheck_slot_b
        cmpl $0, 0x7C1C                 # slot_a_kernel_bytes
        jne .Lslot_final
        cmpl $0, 0x7C34                 # slot_b_kernel_bytes
        je .Lslot_final
        movb $1, %al
        movb $1, %bh
        jmp .Lslot_final
    .Lcheck_slot_b:
        cmpl $0, 0x7C34                 # slot_b_kernel_bytes
        jne .Lslot_final
        cmpl $0, 0x7C1C                 # slot_a_kernel_bytes
        je .Lslot_final
        xorb %al, %al
        movb $1, %bh

    .Lslot_final:
        movb %al, 0x4FE4                # Stage1Handoff.selected_slot
        movb %bh, 0x4FE5                # Stage1Handoff.fallback_triggered

        # Point SI to slot descriptor: Slot A = 0x7C14, Slot B = 0x7C2C.
        # Layout at SI: +0 kernel_lba(8), +8 kernel_bytes(4), +12 initrd_lba(8), +20 initrd_bytes(4)
        movw $0x7C14, %si
        cmpb $1, %al
        jne 4f
        movw $0x7C2C, %si
    4:
        pushw %si

        # Load KERNEL.ELF -> 0x0020_0000 (2 MiB)
        movl 0(%si), %eax
        movl %eax, 0x4F98               # cur_lba_lo
        movl 4(%si), %eax
        movl %eax, 0x4F9C               # cur_lba_hi
        movl 8(%si), %eax               # kernel_bytes
        movl %eax, 0x4FE8               # Stage1Handoff.kernel_bytes (low32)
        movl $0, 0x4FEC                 # Stage1Handoff.kernel_bytes (high32)
        movl $0x00200000, 0x4FA4        # cur_dst_phys = 2 MiB
        callw load_file_to_high16

        # Load optional INITRD.IMG -> 0x0100_0000 (16 MiB)
        popw %si
        movl 12(%si), %eax
        movl %eax, 0x4F98               # cur_lba_lo
        movl 16(%si), %eax
        movl %eax, 0x4F9C               # cur_lba_hi
        movl 20(%si), %eax              # initrd_bytes
        movl %eax, 0x4FF0               # Stage1Handoff.initrd_bytes (low32)
        movl $0, 0x4FF4                 # Stage1Handoff.initrd_bytes (high32)
        movl $0x01000000, 0x4FA4        # cur_dst_phys = 16 MiB
        callw load_file_to_high16

        movw $msg_load_ok, %si
        callw com1_puts16
        retw

    .Lbad_header:
        movw $msg_err_hdr, %si
        callw com1_puts16
        jmp .Lhalt16

    # Input: EAX = total_bytes, [0x4F98..0x4FA0] = start_lba, [0x4FA4] = dst_phys
    load_file_to_high16:
        testl %eax, %eax
        jz .Lload_done

        # rem_sectors = ceil(total_bytes / sector_size)
        movl 0x4F90, %ecx               # sector_size
        decl %ecx
        addl %ecx, %eax
        incl %ecx
        xorl %edx, %edx
        divl %ecx                       # eax = total sectors
        movl %eax, 0x4FA0               # disk_rem_sectors

    .Lload_chunk_loop:
        movl 0x4FA0, %eax
        testl %eax, %eax
        jz .Lload_done

        movzwl 0x4F94, %ecx             # max_sectors (16 for CD, 64 for HDD)
        cmpl %ecx, %eax
        jbe 1f
        movl %ecx, %eax
    1:
        # EAX = chunk_sectors (fits in u16). Populate 16-byte DAP at 0x5C00.
        pushl %eax                      # Save chunk_sectors
        movw $3, %bp                    # Up to 3 INT 13h attempts per chunk
    .Ldisk_retry:
        movb $0x10, 0x5C00              # DAP size = 16
        movb $0x00, 0x5C01              # reserved = 0
        movw %ax, 0x5C02                # sector count
        movw $0x0000, 0x5C04            # buffer offset = 0x0000
        movw $0x1000, 0x5C06            # buffer segment = 0x1000 (phys 0x10000)
        movl 0x4F98, %edx
        movl %edx, 0x5C08               # LBA low 32
        movl 0x4F9C, %edx
        movl %edx, 0x5C0C               # LBA high 32

        pushw %ax
        movb 0x4FE0, %dl                # boot drive
        movw $0x5C00, %si
        movb $0x42, %ah                 # Extended Read Sectors
        sti
        int $0x13
        cli
        popw %ax
        jnc .Ldisk_read_ok

        # Reset drive and retry.
        pushw %ax
        xorb %ah, %ah
        movb 0x4FE0, %dl
        sti
        int $0x13
        cli
        popw %ax
        decw %bp
        jnz .Ldisk_retry

        movw $msg_err_disk, %si
        callw com1_puts16
        jmp .Lhalt16

    .Ldisk_read_ok:
        popl %eax                       # Restore chunk_sectors
        # chunk_bytes = chunk_sectors * sector_size
        movl %eax, %ecx                 # ecx = chunk_sectors
        imull 0x4F90, %ecx              # ecx = chunk_bytes (<= 32768)

        # Copy chunk_bytes from bounce 0x10000 -> cur_dst_phys in 32-bit PM.
        movl 0x4FA4, %edx
        movl %edx, 0x4FA8               # copy_dst_phys
        movl %ecx, %edx
        addl $3, %edx
        shrl $2, %edx
        movl %edx, 0x4FAC               # copy_len_dwords
        pushl %eax
        pushl %ecx
        callw copy_bounce_to_high16
        popl %ecx
        popl %eax

        # Advance cur_lba (64-bit), cur_dst_phys, rem_sectors.
        addl %eax, 0x4F98
        adcl $0, 0x4F9C
        addl %ecx, 0x4FA4
        subl %eax, 0x4FA0
        jmp .Lload_chunk_loop

    .Lload_done:
        retw

    # =========================================================================
    # Helper: Copy from 0x10000 -> [0x4FA8] ([0x4FAC] dwords) via PM32 & back
    # Immune to BIOSes that clobber Unreal Mode segment descriptor limits!
    # =========================================================================
    copy_bounce_to_high16:
        pushl %eax
        pushl %ecx
        pushl %esi
        pushl %edi
        cli
        lgdtl gdt_desc
        movl %cr0, %eax
        orl $0x00000001, %eax
        movl %eax, %cr0
        .byte 0x66, 0xEA                # ljmpl $0x08, $.Lpm32_copy
        .4byte .Lpm32_copy
        .2byte 0x0008

    .code32
    .Lpm32_copy:
        movw $0x10, %ax
        movw %ax, %ds
        movw %ax, %es
        movl $0x00010000, %esi
        movl 0x4FA8, %edi
        movl 0x4FAC, %ecx
        cld
        rep movsl
        .byte 0x66, 0xEA                # ljmpw $0x18, $.Lpm16_exit
        .2byte .Lpm16_exit
        .2byte 0x0018

    .code16
    .Lpm16_exit:
        movw $0x20, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs
        movw %ax, %ss
        movl %cr0, %eax
        andl $0xFFFFFFFE, %eax          # CR0.PE = 0
        movl %eax, %cr0
        .byte 0xEA                      # ljmpw $0x0000, $.Lrm16_done
        .2byte .Lrm16_done
        .2byte 0x0000

    .Lrm16_done:
        xorw %ax, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs
        movw %ax, %ss
        popl %edi
        popl %esi
        popl %ecx
        popl %eax
        retw

    .Lhalt16:
        cli
        hlt
        jmp .Lhalt16

    # =========================================================================
    # Stage 1 Strings & Shared GDT (kept below 64 KiB for Real Mode access)
    # =========================================================================
    msg_banner:   .asciz "[BIOS] Astralis\r\n[BIOS] "
    msg_a20:      .asciz "A20 "
    msg_e820:     .asciz "E820 "
    msg_vbe_ok:   .asciz "VBE "
    msg_vbe_none: .asciz "VBE(none) "
    msg_load_ok:  .asciz "LOAD "
    msg_lm64:     .asciz "LM64\r\n"
    msg_err_hdr:  .asciz "ERR:HDR\r\n"
    msg_err_disk: .asciz "ERR:INT13\r\n"

    .balign 8
    gdt_table:
        .8byte 0x0000000000000000       # 0x00: Null
        .8byte 0x00CF9A000000FFFF       # 0x08: 32-bit flat code
        .8byte 0x00CF92000000FFFF       # 0x10: 32-bit flat data
        .8byte 0x00009A000000FFFF       # 0x18: 16-bit real-compat code
        .8byte 0x000092000000FFFF       # 0x20: 16-bit real-compat data
        .8byte 0x00AF9A000000FFFF       # 0x28: 64-bit long mode code
        .8byte 0x00CF92000000FFFF       # 0x30: 64-bit long mode data
    gdt_end:

    gdt_desc:
        .2byte gdt_end - gdt_table - 1
        .4byte gdt_table

    # =========================================================================
    # 32-bit Protected Mode -> Bootstrap 4-Level Paging -> 64-bit Long Mode
    # =========================================================================
    .section .text32, "ax"
    .code32
    stage1_pm32:
        movw $0x10, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs
        movw %ax, %ss
        movl $0x00070000, %esp

        # Zero Stage 2 .bss section (_bss_start .. _bss_end).
        movl $_bss_start, %edi
        movl $_bss_end, %ecx
        subl %edi, %ecx
        xorl %eax, %eax
        cld
        rep stosb

        # Build bootstrap 4-level page tables at 0x20000..0x26000 (identity 0..4 GiB, 2 MiB pages).
        movl $0x00020000, %edi
        movl $0x00001800, %ecx          # 6 * 4096 / 4 = 6144 dwords (24 KiB)
        xorl %eax, %eax
        rep stosl

        # PML4[0] -> PDPT at 0x21000
        movl $0x00021003, 0x00020000
        # PDPT[0..3] -> PD0..PD3 at 0x22000..0x25000
        movl $0x00022003, 0x00021000
        movl $0x00023003, 0x00021008
        movl $0x00024003, 0x00021010
        movl $0x00025003, 0x00021018

        # Populate 2048 x 2 MiB identity pages covering 0 .. 4 GiB.
        movl $0x00022000, %edi
        movl $0x00000083, %eax          # phys=0 | PRESENT | WRITABLE | HUGE_2M
        movl $2048, %ecx
    .Lfill_pd:
        movl %eax, 0(%edi)
        movl $0, 4(%edi)
        addl $0x00200000, %eax
        addl $8, %edi
        decl %ecx
        jnz .Lfill_pd

        # Enable PAE (CR4.PAE = bit 5) and OSFXSR/OSXMMEXCPT (bits 9 & 10).
        movl %cr4, %eax
        orl $0x00000620, %eax
        movl %eax, %cr4

        # Clear CR0.EM (bit 2), set CR0.MP (bit 1).
        movl %cr0, %eax
        andl $0xFFFFFFFB, %eax
        orl $0x00000002, %eax
        movl %eax, %cr0

        # Load CR3 with bootstrap PML4 at 0x20000.
        movl $0x00020000, %eax
        movl %eax, %cr3

        # Probe CPUID 0x80000001 EDX bit 20 for NXE support.
        movl $0x80000000, %eax
        cpuid
        xorl %ebx, %ebx
        cmpl $0x80000001, %eax
        jb .Lset_efer
        movl $0x80000001, %eax
        cpuid
        testl $(1 << 20), %edx
        jz .Lset_efer
        movl $(1 << 11), %ebx           # IA32_EFER.NXE
        movb $1, 0x4FE6                 # Stage1Handoff.nx_supported = 1

    .Lset_efer:
        movl $0xC0000080, %ecx          # IA32_EFER
        rdmsr
        orl $(1 << 8), %eax             # LME = 1
        orl %ebx, %eax                  # NXE if supported
        wrmsr

        # Enable Paging (CR0.PG = bit 31).
        movl %cr0, %eax
        orl $0x80000000, %eax
        movl %eax, %cr0

        # Far jump to 64-bit Long Mode code segment 0x28.
        .byte 0xEA                      # ljmpl $0x28, $stage1_lm64
        .4byte stage1_lm64
        .2byte 0x0028

    # =========================================================================
    # 64-bit Long Mode Trampoline -> Pure Rust `bios_stage2_main()`
    # =========================================================================
    .code64
    stage1_lm64:
        movw $0x30, %ax
        movw %ax, %ds
        movw %ax, %es
        movw %ax, %fs
        movw %ax, %gs
        movw %ax, %ss
        movq $0x0000000000070000, %rsp  # 16-byte aligned before `call`
        xorq %rbp, %rbp
        call bios_stage2_main
    .Lhalt64:
        cli
        hlt
        jmp .Lhalt64
    "#,
    options(att_syntax)
);
