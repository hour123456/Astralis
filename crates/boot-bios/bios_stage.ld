/* Linker script for Astralis OS Legacy BIOS Stage 1+2 (`bios_stage.bin`).
 *
 * Loaded at physical 0x0000:0x7C00 by either:
 *   - BIOS El Torito No-Emulation boot (CD/ISO, 2048-byte sectors)
 *   - Astralis MBR (`mbr.bin`, HDD/SSD, 512-byte sectors)
 *
 * Layout:
 *   0x7C00..0x7C08 : 8-byte 16-bit Real Mode far-jump stub over BiosBootHeader
 *   0x7C08..0x7C44 : 60-byte `BiosBootHeader` (magic "ASTB")
 *   0x7C44..       : 16-bit Real Mode Stage 1 -> 32-bit PM -> 64-bit Rust Stage 2
 *   0x28000..      : NOLOAD `.bss` (zeroed by Stage 1 before calling `bios_stage2_main`)
 */

ENTRY(_start)

SECTIONS {
    . = 0x7C00;

    .bios_entry 0x7C00 : {
        KEEP(*(.bios_entry .bios_entry.*))
    }

    .bios_header 0x7C08 : {
        KEEP(*(.bios_header .bios_header.*))
    }

    ASSERT(ADDR(.bios_entry) == 0x7C00, "bios_entry must start at 0x7C00")
    ASSERT(ADDR(.bios_header) == 0x7C08, "BiosBootHeader must be at offset 0x08 (0x7C08)")
    ASSERT(SIZEOF(.bios_header) == 60, "BiosBootHeader must be exactly 60 bytes")

    .text16 : ALIGN(8) {
        KEEP(*(.text16 .text16.*))
    }

    .text32 : ALIGN(16) {
        KEEP(*(.text32 .text32.*))
    }

    .text : ALIGN(16) {
        *(.text .text.*)
    }

    .rodata : ALIGN(16) {
        *(.rodata .rodata.*)
        *(.got .got.*)
    }

    .data : ALIGN(16) {
        *(.data .data.*)
    }

    _bios_stage_end = .;
    ASSERT(_bios_stage_end - 0x7C00 <= 32768, "bios_stage.bin must fit within 32 KiB (below 0x10000 bounce buffer)")

    .bss 0x28000 (NOLOAD) : ALIGN(16) {
        _bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        . = ALIGN(16);
        _bss_end = .;
    }

    ASSERT(_bss_end <= 0x30000, "bios_stage .bss must fit in 0x28000..0x30000")

    /DISCARD/ : {
        *(.eh_frame*)
        *(.note*)
        *(.comment*)
        *(.debug*)
    }
}
