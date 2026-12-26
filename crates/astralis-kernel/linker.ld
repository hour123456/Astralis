/* Astralis OS 64-bit Higher-Half Kernel Linker Script
 *
 * Linked at 0xFFFFFFFF80000000 (KERNEL_VIRT_BASE) with 4 KiB-aligned, strictly
 * separated W^X PT_LOAD program headers:
 *   - .text   (PF_R | PF_X)
 *   - .rodata (PF_R)
 *   - .data   (PF_R | PF_W)
 *   - .bss    (PF_R | PF_W)
 *
 * Compatible with both `boot-uefi` and `boot-bios` ELF64 segment loaders.
 */

OUTPUT_FORMAT(elf64-x86-64)
OUTPUT_ARCH(i386:x86-64)
ENTRY(_start)

KERNEL_VIRT_BASE = 0xFFFFFFFF80000000;

PHDRS
{
    text   PT_LOAD FLAGS((1 << 0) | (1 << 2)); /* PF_X | PF_R */
    rodata PT_LOAD FLAGS((1 << 2));            /* PF_R */
    data   PT_LOAD FLAGS((1 << 1) | (1 << 2)); /* PF_W | PF_R */
    bss    PT_LOAD FLAGS((1 << 1) | (1 << 2)); /* PF_W | PF_R */
}

SECTIONS
{
    . = KERNEL_VIRT_BASE;
    __kernel_start = .;

    .text ALIGN(4K) :
    {
        __text_start = .;
        KEEP(*(.text._start))
        *(.text .text.*)
        __text_end = .;
    } :text

    . = ALIGN(4K);

    .rodata ALIGN(4K) :
    {
        __rodata_start = .;
        *(.rodata .rodata.*)
        __rodata_end = .;
    } :rodata

    . = ALIGN(4K);

    .data ALIGN(4K) :
    {
        __data_start = .;
        *(.data .data.*)
        *(.got .got.*)
        __data_end = .;
    } :data

    . = ALIGN(4K);

    .bss ALIGN(4K) (NOLOAD) :
    {
        __bss_start = .;
        *(.bss .bss.*)
        *(COMMON)
        __bss_end = .;
    } :bss

    . = ALIGN(4K);
    __kernel_end = .;

    /DISCARD/ :
    {
        *(.eh_frame*)
        *(.gcc_except_table*)
        *(.note .note.*)
        *(.comment)
        *(.interp)
    }
}
