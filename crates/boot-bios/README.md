# `boot-bios` — Astralis OS Legacy BIOS Bootloader

100% pure Rust (`x86_64-unknown-none` + inline `core::arch::global_asm!`) Legacy BIOS bootloader supporting **both**:

1. **El Torito No-Emulation CD/ISO Boot (`bios_stage.bin`)**: loaded by BIOS at `0x0000:0x7C00`, reads `KERNEL.ELF` and `INITRD.IMG` via `INT 13h AH=0x42` in 32 KiB chunks using 2048-byte CD sectors (`max 16 sectors/read`).
2. **Installed HDD/SSD Boot (`mbr.bin` + `bios_stage.bin`)**:
   - `mbr.bin` (exact 512 bytes): relocates itself from `0x7C00` to `0x0600`, preserves boot drive `DL`, reads `bios_stage.bin` (default 64 sectors = 32 KiB) from `stage2_lba` (default LBA 34 = GPT BIOS Boot Partition) to `0x0000:0x7C00`, verifies `"ASTB"`, and jumps to `0x0000:0x7C00` with `DL` intact. Preserves disk signature (`0x1B8..0x1BE`), partition table (`0x1BE..0x1FE`), and `0x55AA` signature (`0x1FE..0x200`).

## Building Deterministic Raw Binaries

```bash
# Option 1: helper script (builds release + objcopy + verifies sizes & signatures)
CARGO_TARGET_DIR=/tmp/cargo-bios ./crates/boot-bios/build_bins.sh

# Option 2: manual Cargo + objcopy commands
cargo build --manifest-path crates/boot-bios/Cargo.toml \
    --target x86_64-unknown-none --release --bin bios_stage --bin mbr
objcopy -O binary <TARGET>/x86_64-unknown-none/release/bios_stage bios_stage.bin
objcopy -O binary <TARGET>/x86_64-unknown-none/release/mbr mbr.bin
```

## Patch Header Layouts (`tools/mkiso` & `aero-installer`)

### `BiosBootHeader` at offset `0x0008` in `bios_stage.bin` (60 bytes, `#[repr(C, packed)]`)

| File Offset | Size | Field | Description |
|---|---:|---|---|
| `0x0008` | 4 | `magic` | `b"ASTB"` |
| `0x000C` | 2 | `version` | `1` (u16 LE) |
| `0x000E` | 2 | `sector_size` | `2048` (ISO) or `512` (HDD/SSD) |
| `0x0010` | 1 | `boot_mode` | `1` = LiveInstaller, `2` = InstalledDisk, `3` = Recovery |
| `0x0011` | 1 | `active_slot` | `0` = Slot A, `1` = Slot B |
| `0x0012` | 1 | `pending_slot` | `0xFF` = none, `0` = Slot A, `1` = Slot B |
| `0x0013` | 1 | `boot_attempts` | Watchdog boot budget for `pending_slot` |
| `0x0014` | 8 | `slot_a_kernel_lba` | Slot A `KERNEL.ELF` starting LBA (u64 LE) |
| `0x001C` | 4 | `slot_a_kernel_bytes` | Slot A `KERNEL.ELF` byte length (u32 LE) |
| `0x0020` | 8 | `slot_a_initrd_lba` | Slot A `INITRD.IMG` starting LBA (u64 LE) |
| `0x0028` | 4 | `slot_a_initrd_bytes` | Slot A `INITRD.IMG` byte length (u32 LE) |
| `0x002C` | 8 | `slot_b_kernel_lba` | Slot B `KERNEL.ELF` starting LBA (u64 LE) |
| `0x0034` | 4 | `slot_b_kernel_bytes` | Slot B `KERNEL.ELF` byte length (u32 LE) |
| `0x0038` | 8 | `slot_b_initrd_lba` | Slot B `INITRD.IMG` starting LBA (u64 LE) |
| `0x0040` | 4 | `slot_b_initrd_bytes` | Slot B `INITRD.IMG` byte length (u32 LE) |

### `MbrPatchHeader` at offset `0x01A8` in `mbr.bin` (16 bytes, `#[repr(C, packed)]`)

| File Offset | Size | Field | Default |
|---|---:|---|---|
| `0x01A8` | 4 | `magic` | `b"AMBR"` |
| `0x01AC` | 8 | `stage2_lba` | `34` (GPT BIOS Boot Partition LBA) |
| `0x01B4` | 2 | `stage2_sectors` | `64` (32 KiB) |
| `0x01B6` | 2 | `reserved` | `0` |
