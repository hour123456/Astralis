/* Linker script for Astralis OS Legacy BIOS 512-byte MBR (`mbr.bin`).
 *
 * BIOS loads MBR at 0x0000:0x7C00; the entry stub immediately relocates itself
 * to 0x0000:0x0600 so `bios_stage.bin` can be loaded cleanly to 0x0000:0x7C00.
 *
 * Layout (exact 512 bytes):
 *   0x000..0x1A8 : MBR bootstrap code (424 bytes max)
 *   0x1A8..0x1B8 : 16-byte `MbrPatchHeader` ("AMBR", stage2_lba, stage2_sectors)
 *   0x1B8..0x1FE : 6-byte disk signature + 64-byte partition table (0x1BE..0x1FE)
 *   0x1FE..0x200 : 0x55 0xAA MBR boot signature
 */

ENTRY(_start)

SECTIONS {
    . = 0x0600;

    .mbr_code 0x0600 : {
        KEEP(*(.mbr_code .mbr_code.*))
        *(.text .text.*)
        *(.rodata .rodata.*)
        *(.data .data.*)
    }

    ASSERT(. <= 0x0600 + 0x01A8, "MBR bootstrap code must fit before offset 0x01A8")

    .mbr_patch 0x0600 + 0x01A8 : {
        KEEP(*(.mbr_patch .mbr_patch.*))
    }

    ASSERT(ADDR(.mbr_patch) == 0x0600 + 0x01A8, "MbrPatchHeader must be at offset 0x01A8")
    ASSERT(SIZEOF(.mbr_patch) == 16, "MbrPatchHeader must be exactly 16 bytes")

    .mbr_part_table 0x0600 + 0x01B8 : {
        KEEP(*(.mbr_part_table .mbr_part_table.*))
    }

    ASSERT(ADDR(.mbr_part_table) == 0x0600 + 0x01B8, "MBR disk sig / partition table must start at 0x01B8")
    ASSERT(SIZEOF(.mbr_part_table) == 70, "MBR disk sig + partition table must be 70 bytes (0x1B8..0x1FE)")

    .mbr_sig 0x0600 + 0x01FE : {
        KEEP(*(.mbr_sig .mbr_sig.*))
    }

    _mbr_end = .;
    ASSERT(ADDR(.mbr_sig) == 0x0600 + 0x01FE, "MBR signature must be at offset 0x01FE")
    ASSERT(_mbr_end - 0x0600 == 512, "mbr.bin must be exactly 512 bytes")

    /DISCARD/ : {
        *(.eh_frame*)
        *(.note*)
        *(.comment*)
        *(.debug*)
    }
}
