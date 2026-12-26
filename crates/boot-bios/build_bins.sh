#!/usr/bin/env bash
# Deterministic build script producing raw Legacy BIOS binaries:
#   - `mbr.bin`        (exact 512 bytes, ending in 0x55 0xAA at offset 510)
#   - `bios_stage.bin` (<= 32 KiB, "ASTB" BiosBootHeader magic at offset 8)
#
# Usage:
#   ./build_bins.sh [OUT_DIR]
#
# Defaults:
#   CARGO_TARGET_DIR -> crates/boot-bios/target (unless overridden in env)
#   OUT_DIR          -> ${CARGO_TARGET_DIR}/x86_64-unknown-none/release

set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
TARGET_DIR="${CARGO_TARGET_DIR:-${SCRIPT_DIR}/target}"
RELEASE_DIR="${TARGET_DIR}/x86_64-unknown-none/release"
OUT_DIR="${1:-${RELEASE_DIR}}"

mkdir -p "${OUT_DIR}"

CARGO_TARGET_DIR="${TARGET_DIR}" \
    cargo build \
    --manifest-path "${SCRIPT_DIR}/Cargo.toml" \
    --target x86_64-unknown-none \
    --release \
    --bin bios_stage \
    --bin mbr

objcopy -O binary "${RELEASE_DIR}/bios_stage" "${OUT_DIR}/bios_stage.bin"
objcopy -O binary "${RELEASE_DIR}/mbr" "${OUT_DIR}/mbr.bin"

MBR_SIZE="$(stat -c %s "${OUT_DIR}/mbr.bin")"
STAGE_SIZE="$(stat -c %s "${OUT_DIR}/bios_stage.bin")"
MBR_SIG="$(xxd -p -s 510 -l 2 "${OUT_DIR}/mbr.bin" 2>/dev/null || od -An -tx1 -j 510 -N 2 "${OUT_DIR}/mbr.bin" | tr -d ' \n')"
STAGE_MAGIC="$(dd if="${OUT_DIR}/bios_stage.bin" bs=1 skip=8 count=4 2>/dev/null)"

if [[ "${MBR_SIZE}" -ne 512 ]]; then
    echo "ERROR: mbr.bin must be exactly 512 bytes (got ${MBR_SIZE})" >&2
    exit 1
fi
if [[ "${MBR_SIG}" != "55aa" ]]; then
    echo "ERROR: mbr.bin missing 55aa signature at offset 510 (got ${MBR_SIG})" >&2
    exit 1
fi
if [[ "${STAGE_SIZE}" -gt 32768 ]]; then
    echo "ERROR: bios_stage.bin exceeds 32 KiB limit (got ${STAGE_SIZE} bytes)" >&2
    exit 1
fi
if [[ "${STAGE_MAGIC}" != "ASTB" ]]; then
    echo "ERROR: bios_stage.bin missing ASTB magic at offset 8 (got '${STAGE_MAGIC}')" >&2
    exit 1
fi

echo "Built Legacy BIOS bootloaders cleanly:"
echo "  mbr.bin        : ${OUT_DIR}/mbr.bin (${MBR_SIZE} bytes, sig=0x${MBR_SIG})"
echo "  bios_stage.bin : ${OUT_DIR}/bios_stage.bin (${STAGE_SIZE} bytes, magic=${STAGE_MAGIC} @ +8)"
