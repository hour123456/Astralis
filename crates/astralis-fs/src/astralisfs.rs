//! AstralisFS — Native Rust Journaled Extent Filesystem for Astralis OS (`/`).
//!
//! # On-disk Layout (4096-byte blocks)
//! - Block `0`: Primary Superblock (`magic = b"ASTRFS01"`, version 1, IEEE CRC-32)
//! - Block `1`: Backup Superblock (automatically used if Block 0 is damaged)
//! - Blocks `[journal_start .. journal_start + journal_blocks]`:
//!   Write-Ahead Metadata Journal (`JournalHeader` + Descriptor/Data/Commit records)
//! - Blocks `[bitmap_start .. bitmap_start + bitmap_blocks]`:
//!   Block Allocation Bitmap (1 bit per 4096-byte block)
//! - Blocks `[inode_table_start .. inode_table_start + inode_table_blocks]`:
//!   Fixed 256-byte Extent-Based Inodes (16 inodes per block, root = inode 1)
//! - Blocks `[data_start .. total_blocks]`:
//!   File Data, Indirect Extent Blocks, and Hierarchical Directory Streams
//!
//! # Crash Safety
//! All metadata mutations (superblock, block bitmap, inode table, indirect extent blocks,
//! and directory blocks) are written atomically through an ordered Write-Ahead Log (WAL)
//! with monotonic sequence numbers and CRC-32 commit records. On [`AstralisFs::mount`],
//! any committed-but-uncheckpointed transactions are automatically replayed, while
//! uncommitted or torn transactions are safely discarded.

use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use astralis_abi::BlockDevice;

use crate::crc32::{crc32, Crc32};
use crate::vfs::{
    normalize_path, path_components, split_parent_name, validate_entry_name, DirEntry, FileSystem,
    FsError, FsStats,
};

/// Native AstralisFS block size in bytes (8 x 512-byte sectors).
pub const ASTRALIS_BLOCK_SIZE: usize = 4096;

/// Superblock magic identifier (`"ASTRFS01"`).
pub const SUPERBLOCK_MAGIC: [u8; 8] = *b"ASTRFS01";

/// Current on-disk format version.
pub const SUPERBLOCK_VERSION: u32 = 1;

const JOURNAL_HDR_MAGIC: [u8; 8] = *b"ASTRJRNL";
const JOURNAL_DESC_MAGIC: [u8; 8] = *b"ASTRJTXD";
const JOURNAL_COMMIT_MAGIC: [u8; 8] = *b"ASTRJTXC";
const EXTENT_BLOCK_MAGIC: [u8; 4] = *b"AEXT";

const INODE_SIZE: usize = 256;
const INODES_PER_BLOCK: usize = ASTRALIS_BLOCK_SIZE / INODE_SIZE;
const DIRECT_EXTENTS: usize = 12;
const INDIRECT_EXTENTS_PER_BLOCK: usize = 254;
const MAX_DESCRIPTOR_BLOCKS: usize = 508;

const ROOT_INODE: u32 = 1;
const INODE_FREE: u16 = 0;
const INODE_FILE: u16 = 1;
const INODE_DIR: u16 = 2;

const DIR_TYPE_FILE: u8 = 1;
const DIR_TYPE_DIR: u8 = 2;

/// Minimum volume size in 4096-byte blocks (64 blocks = 256 KiB).
pub const MIN_VOLUME_BLOCKS: u64 = 64;

/// On-disk AstralisFS superblock (stored in Block 0 with backup in Block 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Superblock {
    pub magic: [u8; 8],
    pub version: u32,
    pub block_size: u32,
    pub total_blocks: u64,
    pub free_blocks: u64,
    pub journal_start: u64,
    pub journal_blocks: u64,
    pub bitmap_start: u64,
    pub bitmap_blocks: u64,
    pub inode_table_start: u64,
    pub inode_table_blocks: u64,
    pub inode_count: u32,
    pub free_inodes: u32,
    pub data_start: u64,
    pub root_inode: u32,
    pub flags: u32,
    pub next_tx_seq: u64,
    pub label: [u8; 32],
    pub uuid: [u8; 16],
    pub checksum: u32,
}

impl Superblock {
    const CHECKSUM_OFFSET: usize = 160;

    /// Returns the volume label trimmed of trailing NUL bytes.
    pub fn label_str(&self) -> String {
        let len = self
            .label
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(self.label.len());
        String::from_utf8_lossy(&self.label[..len]).into_owned()
    }

    fn encode_block(&mut self) -> [u8; ASTRALIS_BLOCK_SIZE] {
        let mut buf = [0u8; ASTRALIS_BLOCK_SIZE];
        buf[0..8].copy_from_slice(&self.magic);
        buf[8..12].copy_from_slice(&self.version.to_le_bytes());
        buf[12..16].copy_from_slice(&self.block_size.to_le_bytes());
        buf[16..24].copy_from_slice(&self.total_blocks.to_le_bytes());
        buf[24..32].copy_from_slice(&self.free_blocks.to_le_bytes());
        buf[32..40].copy_from_slice(&self.journal_start.to_le_bytes());
        buf[40..48].copy_from_slice(&self.journal_blocks.to_le_bytes());
        buf[48..56].copy_from_slice(&self.bitmap_start.to_le_bytes());
        buf[56..64].copy_from_slice(&self.bitmap_blocks.to_le_bytes());
        buf[64..72].copy_from_slice(&self.inode_table_start.to_le_bytes());
        buf[72..80].copy_from_slice(&self.inode_table_blocks.to_le_bytes());
        buf[80..84].copy_from_slice(&self.inode_count.to_le_bytes());
        buf[84..88].copy_from_slice(&self.free_inodes.to_le_bytes());
        buf[88..96].copy_from_slice(&self.data_start.to_le_bytes());
        buf[96..100].copy_from_slice(&self.root_inode.to_le_bytes());
        buf[100..104].copy_from_slice(&self.flags.to_le_bytes());
        buf[104..112].copy_from_slice(&self.next_tx_seq.to_le_bytes());
        buf[112..144].copy_from_slice(&self.label);
        buf[144..160].copy_from_slice(&self.uuid);
        let csum = crc32(&buf[..Self::CHECKSUM_OFFSET]);
        self.checksum = csum;
        buf[Self::CHECKSUM_OFFSET..Self::CHECKSUM_OFFSET + 4].copy_from_slice(&csum.to_le_bytes());
        buf
    }

    fn decode_block(buf: &[u8; ASTRALIS_BLOCK_SIZE]) -> Result<Self, FsError> {
        let mut magic = [0u8; 8];
        magic.copy_from_slice(&buf[0..8]);
        if magic != SUPERBLOCK_MAGIC {
            return Err(FsError::Corrupted("invalid AstralisFS superblock magic"));
        }
        let version = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        if version != SUPERBLOCK_VERSION {
            return Err(FsError::Corrupted("unsupported AstralisFS version"));
        }
        let block_size = u32::from_le_bytes(buf[12..16].try_into().unwrap());
        if block_size as usize != ASTRALIS_BLOCK_SIZE {
            return Err(FsError::Corrupted("unsupported AstralisFS block size"));
        }
        let stored_csum = u32::from_le_bytes(
            buf[Self::CHECKSUM_OFFSET..Self::CHECKSUM_OFFSET + 4]
                .try_into()
                .unwrap(),
        );
        let actual_csum = crc32(&buf[..Self::CHECKSUM_OFFSET]);
        if stored_csum != actual_csum {
            return Err(FsError::Corrupted("AstralisFS superblock CRC32 mismatch"));
        }

        let mut label = [0u8; 32];
        label.copy_from_slice(&buf[112..144]);
        let mut uuid = [0u8; 16];
        uuid.copy_from_slice(&buf[144..160]);

        let sb = Self {
            magic,
            version,
            block_size,
            total_blocks: u64::from_le_bytes(buf[16..24].try_into().unwrap()),
            free_blocks: u64::from_le_bytes(buf[24..32].try_into().unwrap()),
            journal_start: u64::from_le_bytes(buf[32..40].try_into().unwrap()),
            journal_blocks: u64::from_le_bytes(buf[40..48].try_into().unwrap()),
            bitmap_start: u64::from_le_bytes(buf[48..56].try_into().unwrap()),
            bitmap_blocks: u64::from_le_bytes(buf[56..64].try_into().unwrap()),
            inode_table_start: u64::from_le_bytes(buf[64..72].try_into().unwrap()),
            inode_table_blocks: u64::from_le_bytes(buf[72..80].try_into().unwrap()),
            inode_count: u32::from_le_bytes(buf[80..84].try_into().unwrap()),
            free_inodes: u32::from_le_bytes(buf[84..88].try_into().unwrap()),
            data_start: u64::from_le_bytes(buf[88..96].try_into().unwrap()),
            root_inode: u32::from_le_bytes(buf[96..100].try_into().unwrap()),
            flags: u32::from_le_bytes(buf[100..104].try_into().unwrap()),
            next_tx_seq: u64::from_le_bytes(buf[104..112].try_into().unwrap()),
            label,
            uuid,
            checksum: stored_csum,
        };

        sb.validate_layout()?;
        Ok(sb)
    }

    fn validate_layout(&self) -> Result<(), FsError> {
        if self.total_blocks < MIN_VOLUME_BLOCKS {
            return Err(FsError::Corrupted("AstralisFS volume too small"));
        }
        if self.journal_start < 2 || self.journal_blocks < 4 {
            return Err(FsError::Corrupted("invalid AstralisFS journal layout"));
        }
        let j_end = self
            .journal_start
            .checked_add(self.journal_blocks)
            .ok_or(FsError::Corrupted("journal overflow"))?;
        let b_end = self
            .bitmap_start
            .checked_add(self.bitmap_blocks)
            .ok_or(FsError::Corrupted("bitmap overflow"))?;
        let i_end = self
            .inode_table_start
            .checked_add(self.inode_table_blocks)
            .ok_or(FsError::Corrupted("inode table overflow"))?;
        if self.bitmap_start < j_end
            || self.inode_table_start < b_end
            || self.data_start < i_end
            || self.data_start >= self.total_blocks
        {
            return Err(FsError::Corrupted("overlapping AstralisFS regions"));
        }
        if self.root_inode != ROOT_INODE || self.inode_count <= ROOT_INODE {
            return Err(FsError::Corrupted("invalid AstralisFS root inode"));
        }
        Ok(())
    }
}

/// A contiguous physical block run mapping logical file blocks `[logical_block .. +block_count)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Extent {
    pub logical_block: u32,
    pub block_count: u32,
    pub phys_block: u64,
}

impl Extent {
    fn encode(&self, out: &mut [u8]) {
        out[0..4].copy_from_slice(&self.logical_block.to_le_bytes());
        out[4..8].copy_from_slice(&self.block_count.to_le_bytes());
        out[8..16].copy_from_slice(&self.phys_block.to_le_bytes());
    }

    fn decode(src: &[u8]) -> Self {
        Self {
            logical_block: u32::from_le_bytes(src[0..4].try_into().unwrap()),
            block_count: u32::from_le_bytes(src[4..8].try_into().unwrap()),
            phys_block: u64::from_le_bytes(src[8..16].try_into().unwrap()),
        }
    }
}

/// On-disk 256-byte extent-based inode.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Inode {
    mode: u16,
    flags: u16,
    links: u32,
    size: u64,
    created_ts: u64,
    modified_ts: u64,
    extent_count: u32,
    indirect_extent_block: u64,
    direct_extents: [Extent; DIRECT_EXTENTS],
}

impl Default for Inode {
    fn default() -> Self {
        Self {
            mode: INODE_FREE,
            flags: 0,
            links: 0,
            size: 0,
            created_ts: 0,
            modified_ts: 0,
            extent_count: 0,
            indirect_extent_block: 0,
            direct_extents: [Extent::default(); DIRECT_EXTENTS],
        }
    }
}

impl Inode {
    fn encode(&self, out: &mut [u8]) {
        debug_assert!(out.len() >= INODE_SIZE);
        out[..INODE_SIZE].fill(0);
        out[0..2].copy_from_slice(&self.mode.to_le_bytes());
        out[2..4].copy_from_slice(&self.flags.to_le_bytes());
        out[4..8].copy_from_slice(&self.links.to_le_bytes());
        out[8..16].copy_from_slice(&self.size.to_le_bytes());
        out[16..24].copy_from_slice(&self.created_ts.to_le_bytes());
        out[24..32].copy_from_slice(&self.modified_ts.to_le_bytes());
        out[32..36].copy_from_slice(&self.extent_count.to_le_bytes());
        out[40..48].copy_from_slice(&self.indirect_extent_block.to_le_bytes());
        for (i, ext) in self.direct_extents.iter().enumerate() {
            let off = 48 + i * 16;
            ext.encode(&mut out[off..off + 16]);
        }
    }

    fn decode(src: &[u8]) -> Self {
        let mut direct_extents = [Extent::default(); DIRECT_EXTENTS];
        for (i, ext) in direct_extents.iter_mut().enumerate() {
            let off = 48 + i * 16;
            *ext = Extent::decode(&src[off..off + 16]);
        }
        Self {
            mode: u16::from_le_bytes(src[0..2].try_into().unwrap()),
            flags: u16::from_le_bytes(src[2..4].try_into().unwrap()),
            links: u32::from_le_bytes(src[4..8].try_into().unwrap()),
            size: u64::from_le_bytes(src[8..16].try_into().unwrap()),
            created_ts: u64::from_le_bytes(src[16..24].try_into().unwrap()),
            modified_ts: u64::from_le_bytes(src[24..32].try_into().unwrap()),
            extent_count: u32::from_le_bytes(src[32..36].try_into().unwrap()),
            indirect_extent_block: u64::from_le_bytes(src[40..48].try_into().unwrap()),
            direct_extents,
        }
    }

    fn is_dir(&self) -> bool {
        self.mode == INODE_DIR
    }

    fn is_file(&self) -> bool {
        self.mode == INODE_FILE
    }
}

/// On-disk Write-Ahead Journal header (stored at `sb.journal_start`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct JournalHeader {
    version: u32,
    journal_blocks: u64,
    last_checkpoint_seq: u64,
}

impl JournalHeader {
    fn encode_block(&self) -> [u8; ASTRALIS_BLOCK_SIZE] {
        let mut buf = [0u8; ASTRALIS_BLOCK_SIZE];
        buf[0..8].copy_from_slice(&JOURNAL_HDR_MAGIC);
        buf[8..12].copy_from_slice(&self.version.to_le_bytes());
        buf[16..24].copy_from_slice(&self.journal_blocks.to_le_bytes());
        buf[24..32].copy_from_slice(&self.last_checkpoint_seq.to_le_bytes());
        let csum = crc32(&buf[0..32]);
        buf[32..36].copy_from_slice(&csum.to_le_bytes());
        buf
    }

    fn decode_block(buf: &[u8; ASTRALIS_BLOCK_SIZE]) -> Result<Self, FsError> {
        if buf[0..8] != JOURNAL_HDR_MAGIC {
            return Err(FsError::Corrupted("invalid AstralisFS journal header magic"));
        }
        let version = u32::from_le_bytes(buf[8..12].try_into().unwrap());
        if version != 1 {
            return Err(FsError::Corrupted("unsupported journal version"));
        }
        let stored_csum = u32::from_le_bytes(buf[32..36].try_into().unwrap());
        if stored_csum != crc32(&buf[0..32]) {
            return Err(FsError::Corrupted("journal header CRC32 mismatch"));
        }
        Ok(Self {
            version,
            journal_blocks: u64::from_le_bytes(buf[16..24].try_into().unwrap()),
            last_checkpoint_seq: u64::from_le_bytes(buf[24..32].try_into().unwrap()),
        })
    }
}

/// In-memory staging buffer for an atomic metadata WAL transaction.
struct JournalTx {
    blocks: BTreeMap<u64, [u8; ASTRALIS_BLOCK_SIZE]>,
}

impl JournalTx {
    fn new() -> Self {
        Self {
            blocks: BTreeMap::new(),
        }
    }

    fn write_block(&mut self, block_idx: u64, data: [u8; ASTRALIS_BLOCK_SIZE]) {
        self.blocks.insert(block_idx, data);
    }

    fn read_block<D: BlockDevice>(
        &self,
        dev: &mut D,
        sectors_per_block: u64,
        block_idx: u64,
    ) -> Result<[u8; ASTRALIS_BLOCK_SIZE], FsError> {
        if let Some(cached) = self.blocks.get(&block_idx) {
            return Ok(*cached);
        }
        read_raw_block(dev, sectors_per_block, block_idx)
    }
}

#[derive(Debug, Clone)]
struct DirRecord {
    inode: u32,
    file_type: u8,
    name: String,
}

fn encode_dir_records(records: &[DirRecord]) -> Vec<u8> {
    let mut out = Vec::new();
    for rec in records {
        let name_bytes = rec.name.as_bytes();
        debug_assert!(name_bytes.len() <= 255);
        out.extend_from_slice(&rec.inode.to_le_bytes());
        out.push(rec.file_type);
        out.push(name_bytes.len() as u8);
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(name_bytes);
    }
    out
}

fn decode_dir_records(data: &[u8]) -> Result<Vec<DirRecord>, FsError> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < data.len() {
        if pos + 8 > data.len() {
            return Err(FsError::Corrupted("truncated AstralisFS directory header"));
        }
        let inode = u32::from_le_bytes(data[pos..pos + 4].try_into().unwrap());
        let file_type = data[pos + 4];
        let name_len = data[pos + 5] as usize;
        pos += 8;
        if pos + name_len > data.len() {
            return Err(FsError::Corrupted("truncated AstralisFS directory name"));
        }
        if inode != 0 && name_len > 0 {
            let name = core::str::from_utf8(&data[pos..pos + name_len])
                .map_err(|_| FsError::Corrupted("non-UTF8 directory entry name"))?
                .to_string();
            out.push(DirRecord {
                inode,
                file_type,
                name,
            });
        }
        pos += name_len;
    }
    Ok(out)
}

fn validate_sector_size(sector_size: usize) -> Result<u64, FsError> {
    if sector_size == 0
        || sector_size > ASTRALIS_BLOCK_SIZE
        || ASTRALIS_BLOCK_SIZE % sector_size != 0
    {
        return Err(FsError::NotSupported);
    }
    Ok((ASTRALIS_BLOCK_SIZE / sector_size) as u64)
}

fn read_raw_block<D: BlockDevice>(
    dev: &mut D,
    sectors_per_block: u64,
    block_idx: u64,
) -> Result<[u8; ASTRALIS_BLOCK_SIZE], FsError> {
    let mut buf = [0u8; ASTRALIS_BLOCK_SIZE];
    let lba = block_idx
        .checked_mul(sectors_per_block)
        .ok_or(FsError::Corrupted("block LBA overflow"))?;
    dev.read_sectors(lba, &mut buf)?;
    Ok(buf)
}

fn write_raw_block<D: BlockDevice>(
    dev: &mut D,
    sectors_per_block: u64,
    block_idx: u64,
    buf: &[u8; ASTRALIS_BLOCK_SIZE],
) -> Result<(), FsError> {
    let lba = block_idx
        .checked_mul(sectors_per_block)
        .ok_or(FsError::Corrupted("block LBA overflow"))?;
    dev.write_sectors(lba, buf)?;
    Ok(())
}

fn div_ceil_u64(a: u64, b: u64) -> u64 {
    if a == 0 {
        0
    } else {
        (a - 1) / b + 1
    }
}

fn div_ceil_usize(a: usize, b: usize) -> usize {
    if a == 0 {
        0
    } else {
        (a - 1) / b + 1
    }
}

fn bitmap_get(block: &[u8; ASTRALIS_BLOCK_SIZE], bit_in_block: usize) -> bool {
    (block[bit_in_block / 8] & (1u8 << (bit_in_block % 8))) != 0
}

fn bitmap_set(block: &mut [u8; ASTRALIS_BLOCK_SIZE], bit_in_block: usize, used: bool) {
    let byte = &mut block[bit_in_block / 8];
    let mask = 1u8 << (bit_in_block % 8);
    if used {
        *byte |= mask;
    } else {
        *byte &= !mask;
    }
}

/// Formats `dev` with a fresh, journaled AstralisFS volume labeled `label`.
pub fn format_astralisfs<D: BlockDevice>(dev: &mut D, label: &str) -> Result<Superblock, FsError> {
    if dev.is_read_only() {
        return Err(FsError::ReadOnly);
    }
    let sectors_per_block = validate_sector_size(dev.sector_size())?;
    let total_blocks = dev.sector_count() / sectors_per_block;
    if total_blocks < MIN_VOLUME_BLOCKS {
        return Err(FsError::NoSpace);
    }

    let journal_start: u64 = 2;
    let journal_blocks: u64 = if total_blocks >= 256 {
        (total_blocks / 16).clamp(32, 256)
    } else {
        16
    };

    let bits_per_block = (ASTRALIS_BLOCK_SIZE * 8) as u64;
    let bitmap_start = journal_start + journal_blocks;
    let bitmap_blocks = div_ceil_u64(total_blocks, bits_per_block).max(1);

    let inode_table_start = bitmap_start + bitmap_blocks;
    let remaining_after_bitmap = total_blocks
        .checked_sub(inode_table_start)
        .ok_or(FsError::NoSpace)?;
    if remaining_after_bitmap < 16 {
        return Err(FsError::NoSpace);
    }

    // Reserve roughly 1 inode per 4 remaining blocks, clamped to [64, 65536].
    let target_inodes = (remaining_after_bitmap / 4).clamp(64, 65_536);
    let max_inode_blocks = (remaining_after_bitmap / 4).max(4);
    let inode_table_blocks =
        div_ceil_u64(target_inodes, INODES_PER_BLOCK as u64).min(max_inode_blocks);
    let inode_count = (inode_table_blocks * (INODES_PER_BLOCK as u64)) as u32;

    let data_start = inode_table_start + inode_table_blocks;
    if data_start >= total_blocks {
        return Err(FsError::NoSpace);
    }

    let mut label_bytes = [0u8; 32];
    let src_label = label.as_bytes();
    let copy_len = src_label.len().min(32);
    label_bytes[..copy_len].copy_from_slice(&src_label[..copy_len]);

    // Deterministic non-zero UUID derived from label and geometry.
    let mut uuid = [0u8; 16];
    let h1 = crc32(&label_bytes);
    let h2 = crc32(&total_blocks.to_le_bytes());
    let h3 = crc32(b"ASTRALIS-FS-UUID");
    let h4 = h1 ^ h2.rotate_left(7) ^ h3;
    uuid[0..4].copy_from_slice(&h1.to_le_bytes());
    uuid[4..8].copy_from_slice(&h2.to_le_bytes());
    uuid[8..12].copy_from_slice(&h3.to_le_bytes());
    uuid[12..16].copy_from_slice(&h4.to_le_bytes());

    let free_blocks = total_blocks - data_start;
    // Inode 0 (sentinel) and Inode 1 (root dir) are allocated.
    let free_inodes = inode_count.saturating_sub(2);

    let mut sb = Superblock {
        magic: SUPERBLOCK_MAGIC,
        version: SUPERBLOCK_VERSION,
        block_size: ASTRALIS_BLOCK_SIZE as u32,
        total_blocks,
        free_blocks,
        journal_start,
        journal_blocks,
        bitmap_start,
        bitmap_blocks,
        inode_table_start,
        inode_table_blocks,
        inode_count,
        free_inodes,
        data_start,
        root_inode: ROOT_INODE,
        flags: 0,
        next_tx_seq: 1,
        label: label_bytes,
        uuid,
        checksum: 0,
    };

    let zero_block = [0u8; ASTRALIS_BLOCK_SIZE];

    // 1. Initialize Journal Header + clear journal region.
    let jhdr = JournalHeader {
        version: 1,
        journal_blocks,
        last_checkpoint_seq: 0,
    };
    write_raw_block(dev, sectors_per_block, journal_start, &jhdr.encode_block())?;
    for b in (journal_start + 1)..(journal_start + journal_blocks) {
        write_raw_block(dev, sectors_per_block, b, &zero_block)?;
    }

    // 2. Initialize Block Allocation Bitmap: mark [0 .. data_start) as allocated.
    for bm_idx in 0..bitmap_blocks {
        let mut bm_blk = [0u8; ASTRALIS_BLOCK_SIZE];
        let base_bit = bm_idx * bits_per_block;
        for bit in 0..bits_per_block {
            let global_blk = base_bit + bit;
            if global_blk < data_start || global_blk >= total_blocks {
                bitmap_set(&mut bm_blk, bit as usize, true);
            }
        }
        write_raw_block(dev, sectors_per_block, bitmap_start + bm_idx, &bm_blk)?;
    }

    // 3. Zero inode table and initialize Root Inode (inode 1).
    let mut first_inode_blk = [0u8; ASTRALIS_BLOCK_SIZE];
    let root_inode = Inode {
        mode: INODE_DIR,
        flags: 0,
        links: 2,
        size: 0,
        created_ts: 1,
        modified_ts: 1,
        extent_count: 0,
        indirect_extent_block: 0,
        direct_extents: [Extent::default(); DIRECT_EXTENTS],
    };
    root_inode.encode(&mut first_inode_blk[INODE_SIZE..INODE_SIZE * 2]);
    write_raw_block(dev, sectors_per_block, inode_table_start, &first_inode_blk)?;
    for i in 1..inode_table_blocks {
        write_raw_block(dev, sectors_per_block, inode_table_start + i, &zero_block)?;
    }

    // 4. Write Primary (Block 0) and Backup (Block 1) Superblocks.
    let sb_block = sb.encode_block();
    write_raw_block(dev, sectors_per_block, 0, &sb_block)?;
    write_raw_block(dev, sectors_per_block, 1, &sb_block)?;
    dev.flush()?;

    Ok(sb)
}

/// Mounted journaled AstralisFS instance backed by any [`BlockDevice`].
pub struct AstralisFs<D: BlockDevice> {
    dev: D,
    sectors_per_block: u64,
    sb: Superblock,
    last_checkpoint_seq: u64,
    replayed_tx_count: u64,
    clock_tick: u64,
}

impl<D: BlockDevice> AstralisFs<D> {
    /// Formats `dev` as AstralisFS and immediately mounts it.
    pub fn format(mut dev: D, label: &str) -> Result<Self, FsError> {
        let _ = format_astralisfs(&mut dev, label)?;
        Self::mount(dev)
    }

    /// Mounts an existing AstralisFS volume on `dev`, automatically replaying any
    /// committed-but-uncheckpointed journal transactions for crash recovery.
    pub fn mount(mut dev: D) -> Result<Self, FsError> {
        let sectors_per_block = validate_sector_size(dev.sector_size())?;
        let total_dev_blocks = dev.sector_count() / sectors_per_block;

        let sb_blk0 = read_raw_block(&mut dev, sectors_per_block, 0)?;
        let mut sb = match Superblock::decode_block(&sb_blk0) {
            Ok(sb) => sb,
            Err(_) => {
                let sb_blk1 = read_raw_block(&mut dev, sectors_per_block, 1)?;
                Superblock::decode_block(&sb_blk1)?
            }
        };

        if sb.total_blocks > total_dev_blocks {
            return Err(FsError::Corrupted(
                "AstralisFS superblock exceeds block device size",
            ));
        }

        // Read journal header & replay committed transactions.
        let jhdr_raw = read_raw_block(&mut dev, sectors_per_block, sb.journal_start)?;
        let mut jhdr = JournalHeader::decode_block(&jhdr_raw)?;
        if jhdr.journal_blocks != sb.journal_blocks {
            return Err(FsError::Corrupted("journal header length mismatch"));
        }

        let replayed_tx_count = Self::replay_journal_internal(
            &mut dev,
            sectors_per_block,
            &sb,
            &mut jhdr,
        )?;

        if replayed_tx_count > 0 {
            // Re-read Primary Superblock after journal replay updated Block 0.
            let refreshed = read_raw_block(&mut dev, sectors_per_block, 0)?;
            sb = Superblock::decode_block(&refreshed)?;
        }

        if sb.next_tx_seq <= jhdr.last_checkpoint_seq {
            sb.next_tx_seq = jhdr.last_checkpoint_seq.saturating_add(1);
        }

        let clock_tick = sb.next_tx_seq.max(1);

        Ok(Self {
            dev,
            sectors_per_block,
            sb,
            last_checkpoint_seq: jhdr.last_checkpoint_seq,
            replayed_tx_count,
            clock_tick,
        })
    }

    /// Returns a reference to the active superblock.
    pub fn superblock(&self) -> &Superblock {
        &self.sb
    }

    /// Returns the number of committed journal transactions replayed during `mount()`.
    pub fn replayed_transactions(&self) -> u64 {
        self.replayed_tx_count
    }

    /// Returns the last journal sequence number safely checkpointed to disk.
    pub fn last_checkpoint_seq(&self) -> u64 {
        self.last_checkpoint_seq
    }

    /// Consumes the mounted filesystem and returns the underlying block device.
    pub fn into_device(mut self) -> D {
        let _ = self.dev.flush();
        self.dev
    }

    /// Borrows the underlying block device immutably.
    pub fn device(&self) -> &D {
        &self.dev
    }

    fn next_ts(&mut self) -> u64 {
        let ts = self.clock_tick;
        self.clock_tick = self.clock_tick.saturating_add(1);
        ts
    }

    fn replay_journal_internal(
        dev: &mut D,
        sectors_per_block: u64,
        sb: &Superblock,
        jhdr: &mut JournalHeader,
    ) -> Result<u64, FsError> {
        let journal_start = sb.journal_start;
        let journal_end = sb.journal_start + sb.journal_blocks;
        let mut cursor = journal_start + 1;
        let mut expected_seq = jhdr.last_checkpoint_seq.saturating_add(1);
        let mut replayed = 0u64;

        while cursor + 2 <= journal_end {
            let desc_buf = read_raw_block(dev, sectors_per_block, cursor)?;
            if desc_buf[0..8] != JOURNAL_DESC_MAGIC {
                break;
            }
            let desc_csum = u32::from_le_bytes(desc_buf[4092..4096].try_into().unwrap());
            if desc_csum != crc32(&desc_buf[0..4092]) {
                break;
            }
            let desc_seq = u64::from_le_bytes(desc_buf[8..16].try_into().unwrap());
            let block_count = u32::from_le_bytes(desc_buf[16..20].try_into().unwrap()) as usize;
            if desc_seq != expected_seq
                || block_count == 0
                || block_count > MAX_DESCRIPTOR_BLOCKS
                || cursor + 2 + (block_count as u64) > journal_end
            {
                break;
            }

            let mut target_blocks = Vec::with_capacity(block_count);
            let mut targets_valid = true;
            for i in 0..block_count {
                let off = 24 + i * 8;
                let target = u64::from_le_bytes(desc_buf[off..off + 8].try_into().unwrap());
                if target >= sb.total_blocks
                    || (target >= journal_start && target < journal_end)
                {
                    targets_valid = false;
                    break;
                }
                target_blocks.push(target);
            }
            if !targets_valid {
                break;
            }

            let mut payload_blocks = Vec::with_capacity(block_count);
            let mut data_hasher = Crc32::new();
            for (i, &target) in target_blocks.iter().enumerate() {
                let blk = read_raw_block(dev, sectors_per_block, cursor + 1 + (i as u64))?;
                data_hasher.update(&target.to_le_bytes());
                data_hasher.update(&blk);
                payload_blocks.push(blk);
            }
            let computed_data_crc = data_hasher.finalize();

            let commit_buf =
                read_raw_block(dev, sectors_per_block, cursor + 1 + (block_count as u64))?;
            if commit_buf[0..8] != JOURNAL_COMMIT_MAGIC {
                break;
            }
            let commit_csum = u32::from_le_bytes(commit_buf[24..28].try_into().unwrap());
            if commit_csum != crc32(&commit_buf[0..24]) {
                break;
            }
            let commit_seq = u64::from_le_bytes(commit_buf[8..16].try_into().unwrap());
            let commit_count = u32::from_le_bytes(commit_buf[16..20].try_into().unwrap()) as usize;
            let commit_data_crc = u32::from_le_bytes(commit_buf[20..24].try_into().unwrap());
            if commit_seq != desc_seq
                || commit_count != block_count
                || commit_data_crc != computed_data_crc
            {
                break;
            }

            // Transaction is verified and committed! Replay to home blocks if writable.
            if dev.is_read_only() {
                return Err(FsError::ReadOnly);
            }
            for (&target, blk) in target_blocks.iter().zip(payload_blocks.iter()) {
                write_raw_block(dev, sectors_per_block, target, blk)?;
                if target == 0 {
                    write_raw_block(dev, sectors_per_block, 1, blk)?;
                }
            }
            dev.flush()?;

            jhdr.last_checkpoint_seq = desc_seq;
            write_raw_block(dev, sectors_per_block, journal_start, &jhdr.encode_block())?;
            dev.flush()?;

            replayed += 1;
            expected_seq = expected_seq.saturating_add(1);
            cursor += 2 + (block_count as u64);
        }

        Ok(replayed)
    }

    /// Commits a metadata transaction via WAL (Journal Write -> Flush -> Checkpoint -> Flush -> Header Update -> Flush).
    fn commit_tx(&mut self, mut tx: JournalTx, mut next_sb: Superblock) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }

        let seq = next_sb.next_tx_seq;
        next_sb.next_tx_seq = seq.saturating_add(1);
        let sb_bytes = next_sb.encode_block();
        tx.write_block(0, sb_bytes);

        let block_count = tx.blocks.len();
        let max_log_blocks = (self.sb.journal_blocks as usize).saturating_sub(3);
        if block_count == 0 || block_count > MAX_DESCRIPTOR_BLOCKS || block_count > max_log_blocks {
            return Err(FsError::NoSpace);
        }

        // Build Descriptor block.
        let mut desc_buf = [0u8; ASTRALIS_BLOCK_SIZE];
        desc_buf[0..8].copy_from_slice(&JOURNAL_DESC_MAGIC);
        desc_buf[8..16].copy_from_slice(&seq.to_le_bytes());
        desc_buf[16..20].copy_from_slice(&(block_count as u32).to_le_bytes());

        let mut data_hasher = Crc32::new();
        for (i, (&target, blk)) in tx.blocks.iter().enumerate() {
            let off = 24 + i * 8;
            desc_buf[off..off + 8].copy_from_slice(&target.to_le_bytes());
            data_hasher.update(&target.to_le_bytes());
            data_hasher.update(blk);
        }
        let desc_csum = crc32(&desc_buf[0..4092]);
        desc_buf[4092..4096].copy_from_slice(&desc_csum.to_le_bytes());

        // Build Commit block.
        let mut commit_buf = [0u8; ASTRALIS_BLOCK_SIZE];
        commit_buf[0..8].copy_from_slice(&JOURNAL_COMMIT_MAGIC);
        commit_buf[8..16].copy_from_slice(&seq.to_le_bytes());
        commit_buf[16..20].copy_from_slice(&(block_count as u32).to_le_bytes());
        commit_buf[20..24].copy_from_slice(&data_hasher.finalize().to_le_bytes());
        let commit_csum = crc32(&commit_buf[0..24]);
        commit_buf[24..28].copy_from_slice(&commit_csum.to_le_bytes());

        // Phase 1: Write transaction to journal log area and flush (Commit point!).
        let log_base = self.sb.journal_start + 1;
        write_raw_block(&mut self.dev, self.sectors_per_block, log_base, &desc_buf)?;
        for (i, (_, blk)) in tx.blocks.iter().enumerate() {
            write_raw_block(
                &mut self.dev,
                self.sectors_per_block,
                log_base + 1 + (i as u64),
                blk,
            )?;
        }
        write_raw_block(
            &mut self.dev,
            self.sectors_per_block,
            log_base + 1 + (block_count as u64),
            &commit_buf,
        )?;
        self.dev.flush()?;

        // Phase 2: Checkpoint all logged blocks to their home locations + backup superblock.
        for (&target, blk) in &tx.blocks {
            write_raw_block(&mut self.dev, self.sectors_per_block, target, blk)?;
            if target == 0 {
                write_raw_block(&mut self.dev, self.sectors_per_block, 1, blk)?;
            }
        }
        self.dev.flush()?;

        // Phase 3: Advance journal header last_checkpoint_seq and flush.
        let jhdr = JournalHeader {
            version: 1,
            journal_blocks: self.sb.journal_blocks,
            last_checkpoint_seq: seq,
        };
        write_raw_block(
            &mut self.dev,
            self.sectors_per_block,
            self.sb.journal_start,
            &jhdr.encode_block(),
        )?;
        self.dev.flush()?;

        self.sb = next_sb;
        self.last_checkpoint_seq = seq;
        Ok(())
    }

    fn read_inode(&mut self, tx: Option<&JournalTx>, ino: u32) -> Result<Inode, FsError> {
        if ino == 0 || ino >= self.sb.inode_count {
            return Err(FsError::Corrupted("inode number out of bounds"));
        }
        let blk_idx = self.sb.inode_table_start + (ino as u64) / (INODES_PER_BLOCK as u64);
        let slot = (ino as usize) % INODES_PER_BLOCK;
        let blk = match tx {
            Some(t) => t.read_block(&mut self.dev, self.sectors_per_block, blk_idx)?,
            None => read_raw_block(&mut self.dev, self.sectors_per_block, blk_idx)?,
        };
        let off = slot * INODE_SIZE;
        Ok(Inode::decode(&blk[off..off + INODE_SIZE]))
    }

    fn write_inode(&mut self, tx: &mut JournalTx, ino: u32, inode: &Inode) -> Result<(), FsError> {
        if ino == 0 || ino >= self.sb.inode_count {
            return Err(FsError::Corrupted("inode number out of bounds"));
        }
        let blk_idx = self.sb.inode_table_start + (ino as u64) / (INODES_PER_BLOCK as u64);
        let slot = (ino as usize) % INODES_PER_BLOCK;
        let mut blk = tx.read_block(&mut self.dev, self.sectors_per_block, blk_idx)?;
        let off = slot * INODE_SIZE;
        inode.encode(&mut blk[off..off + INODE_SIZE]);
        tx.write_block(blk_idx, blk);
        Ok(())
    }

    fn alloc_inode(&mut self, tx: &mut JournalTx, sb: &mut Superblock) -> Result<u32, FsError> {
        if sb.free_inodes == 0 {
            return Err(FsError::NoSpace);
        }
        for blk_off in 0..sb.inode_table_blocks {
            let blk_idx = sb.inode_table_start + blk_off;
            let blk = tx.read_block(&mut self.dev, self.sectors_per_block, blk_idx)?;
            for slot in 0..INODES_PER_BLOCK {
                let ino = (blk_off as usize * INODES_PER_BLOCK + slot) as u32;
                if ino <= ROOT_INODE || ino >= sb.inode_count {
                    continue;
                }
                let off = slot * INODE_SIZE;
                let mode = u16::from_le_bytes(blk[off..off + 2].try_into().unwrap());
                if mode == INODE_FREE {
                    sb.free_inodes -= 1;
                    return Ok(ino);
                }
            }
        }
        Err(FsError::NoSpace)
    }

    /// Reads all extents (direct + indirect chain) owned by `inode`.
    fn collect_extents(&mut self, tx: Option<&JournalTx>, inode: &Inode) -> Result<Vec<Extent>, FsError> {
        let total = inode.extent_count as usize;
        let mut out = Vec::with_capacity(total);
        let direct_n = total.min(DIRECT_EXTENTS);
        for i in 0..direct_n {
            out.push(inode.direct_extents[i]);
        }
        let mut ind_blk = inode.indirect_extent_block;
        let mut hops = 0usize;
        while out.len() < total && ind_blk != 0 {
            if hops > 1024 || ind_blk < self.sb.data_start || ind_blk >= self.sb.total_blocks {
                return Err(FsError::Corrupted("invalid indirect extent block pointer"));
            }
            hops += 1;
            let blk = match tx {
                Some(t) => t.read_block(&mut self.dev, self.sectors_per_block, ind_blk)?,
                None => read_raw_block(&mut self.dev, self.sectors_per_block, ind_blk)?,
            };
            if blk[0..4] != EXTENT_BLOCK_MAGIC {
                return Err(FsError::Corrupted("invalid indirect extent block magic"));
            }
            let count = u32::from_le_bytes(blk[4..8].try_into().unwrap()) as usize;
            if count > INDIRECT_EXTENTS_PER_BLOCK {
                return Err(FsError::Corrupted("indirect extent count overflow"));
            }
            let next = u64::from_le_bytes(blk[8..16].try_into().unwrap());
            for i in 0..count {
                if out.len() >= total {
                    break;
                }
                let off = 16 + i * 16;
                out.push(Extent::decode(&blk[off..off + 16]));
            }
            ind_blk = next;
        }
        if out.len() != total {
            return Err(FsError::Corrupted("inode extent_count mismatch"));
        }
        Ok(out)
    }

    /// Collects the block numbers of all indirect extent blocks owned by `inode`.
    fn collect_indirect_blocks(&mut self, tx: Option<&JournalTx>, inode: &Inode) -> Result<Vec<u64>, FsError> {
        let mut blocks = Vec::new();
        let mut ind_blk = inode.indirect_extent_block;
        while ind_blk != 0 {
            if blocks.len() > 1024 || ind_blk < self.sb.data_start || ind_blk >= self.sb.total_blocks {
                return Err(FsError::Corrupted("invalid indirect extent chain"));
            }
            blocks.push(ind_blk);
            let blk = match tx {
                Some(t) => t.read_block(&mut self.dev, self.sectors_per_block, ind_blk)?,
                None => read_raw_block(&mut self.dev, self.sectors_per_block, ind_blk)?,
            };
            if blk[0..4] != EXTENT_BLOCK_MAGIC {
                return Err(FsError::Corrupted("invalid indirect extent block magic"));
            }
            ind_blk = u64::from_le_bytes(blk[8..16].try_into().unwrap());
        }
        Ok(blocks)
    }

    /// Finds `count` currently free data blocks without mutating disk state (for data=ordered writes).
    fn find_free_blocks(&mut self, count: u32, exclude: &[u64]) -> Result<Vec<u64>, FsError> {
        if count == 0 {
            return Ok(Vec::new());
        }
        let bits_per_block = (ASTRALIS_BLOCK_SIZE * 8) as u64;
        let mut found = Vec::with_capacity(count as usize);
        for bm_idx in 0..self.sb.bitmap_blocks {
            let blk = read_raw_block(
                &mut self.dev,
                self.sectors_per_block,
                self.sb.bitmap_start + bm_idx,
            )?;
            let base_blk = bm_idx * bits_per_block;
            for byte_idx in 0..ASTRALIS_BLOCK_SIZE {
                let byte = blk[byte_idx];
                if byte == 0xFF {
                    continue;
                }
                for bit in 0..8usize {
                    if (byte & (1u8 << bit)) != 0 {
                        continue;
                    }
                    let phys = base_blk + (byte_idx * 8 + bit) as u64;
                    if phys < self.sb.data_start || phys >= self.sb.total_blocks {
                        continue;
                    }
                    if exclude.contains(&phys) {
                        continue;
                    }
                    found.push(phys);
                    if found.len() == count as usize {
                        return Ok(found);
                    }
                }
            }
        }
        Err(FsError::NoSpace)
    }

    /// Allocates `count` free blocks directly inside `tx` (for metadata blocks like indirect extents or dirs).
    fn alloc_blocks_in_tx(
        &mut self,
        tx: &mut JournalTx,
        sb: &mut Superblock,
        count: u32,
    ) -> Result<Vec<u64>, FsError> {
        if count == 0 {
            return Ok(Vec::new());
        }
        if sb.free_blocks < count as u64 {
            return Err(FsError::NoSpace);
        }
        let bits_per_block = (ASTRALIS_BLOCK_SIZE * 8) as u64;
        let mut allocated = Vec::with_capacity(count as usize);
        for bm_idx in 0..sb.bitmap_blocks {
            let bm_phys = sb.bitmap_start + bm_idx;
            let mut blk = tx.read_block(&mut self.dev, self.sectors_per_block, bm_phys)?;
            let base_blk = bm_idx * bits_per_block;
            let mut modified = false;
            for byte_idx in 0..ASTRALIS_BLOCK_SIZE {
                if blk[byte_idx] == 0xFF {
                    continue;
                }
                for bit in 0..8usize {
                    let bit_in_block = byte_idx * 8 + bit;
                    if bitmap_get(&blk, bit_in_block) {
                        continue;
                    }
                    let phys = base_blk + bit_in_block as u64;
                    if phys < sb.data_start || phys >= sb.total_blocks {
                        continue;
                    }
                    bitmap_set(&mut blk, bit_in_block, true);
                    modified = true;
                    allocated.push(phys);
                    sb.free_blocks -= 1;
                    if allocated.len() == count as usize {
                        tx.write_block(bm_phys, blk);
                        return Ok(allocated);
                    }
                }
            }
            if modified {
                tx.write_block(bm_phys, blk);
            }
        }
        Err(FsError::NoSpace)
    }

    fn mark_blocks_in_tx(
        &mut self,
        tx: &mut JournalTx,
        sb: &mut Superblock,
        blocks: &[u64],
        used: bool,
    ) -> Result<(), FsError> {
        let bits_per_block = (ASTRALIS_BLOCK_SIZE * 8) as u64;
        for &phys in blocks {
            if phys < sb.data_start || phys >= sb.total_blocks {
                return Err(FsError::Corrupted("block out of data region bounds"));
            }
            let bm_idx = phys / bits_per_block;
            let bit_in_block = (phys % bits_per_block) as usize;
            let bm_phys = sb.bitmap_start + bm_idx;
            let mut blk = tx.read_block(&mut self.dev, self.sectors_per_block, bm_phys)?;
            let was_used = bitmap_get(&blk, bit_in_block);
            if was_used != used {
                bitmap_set(&mut blk, bit_in_block, used);
                tx.write_block(bm_phys, blk);
                if used {
                    sb.free_blocks = sb.free_blocks.saturating_sub(1);
                } else {
                    sb.free_blocks = sb.free_blocks.saturating_add(1);
                }
            }
        }
        Ok(())
    }

    fn free_extents_and_indirects_in_tx(
        &mut self,
        tx: &mut JournalTx,
        sb: &mut Superblock,
        inode: &Inode,
    ) -> Result<(), FsError> {
        let extents = self.collect_extents(Some(tx), inode)?;
        let indirects = self.collect_indirect_blocks(Some(tx), inode)?;
        let mut to_free = Vec::new();
        for ext in &extents {
            for i in 0..ext.block_count {
                to_free.push(ext.phys_block + i as u64);
            }
        }
        to_free.extend_from_slice(&indirects);
        self.mark_blocks_in_tx(tx, sb, &to_free, false)
    }

    /// Converts a list of physical block numbers into coalesced [`Extent`]s starting at `start_logical`.
    fn blocks_to_extents(blocks: &[u64], start_logical: u32) -> Vec<Extent> {
        let mut extents: Vec<Extent> = Vec::new();
        let mut logical = start_logical;
        for &phys in blocks {
            if let Some(last) = extents.last_mut() {
                if last.phys_block + (last.block_count as u64) == phys {
                    last.block_count += 1;
                    logical += 1;
                    continue;
                }
            }
            extents.push(Extent {
                logical_block: logical,
                block_count: 1,
                phys_block: phys,
            });
            logical += 1;
        }
        extents
    }

    /// Merges adjacent extents and stores them into `inode` (allocating indirect extent blocks in `tx` if > 12).
    fn store_extents_in_inode(
        &mut self,
        tx: &mut JournalTx,
        sb: &mut Superblock,
        inode: &mut Inode,
        raw_extents: &[Extent],
    ) -> Result<(), FsError> {
        // Coalesce contiguous extents.
        let mut extents: Vec<Extent> = Vec::with_capacity(raw_extents.len());
        let mut next_logical = 0u32;
        for &ext in raw_extents {
            if ext.block_count == 0 {
                continue;
            }
            if let Some(last) = extents.last_mut() {
                if last.phys_block + (last.block_count as u64) == ext.phys_block {
                    last.block_count += ext.block_count;
                    next_logical += ext.block_count;
                    continue;
                }
            }
            extents.push(Extent {
                logical_block: next_logical,
                block_count: ext.block_count,
                phys_block: ext.phys_block,
            });
            next_logical += ext.block_count;
        }

        inode.direct_extents = [Extent::default(); DIRECT_EXTENTS];
        inode.extent_count = extents.len() as u32;
        inode.indirect_extent_block = 0;

        let direct_n = extents.len().min(DIRECT_EXTENTS);
        for (i, ext) in extents.iter().take(direct_n).enumerate() {
            inode.direct_extents[i] = *ext;
        }

        if extents.len() > DIRECT_EXTENTS {
            let overflow = &extents[DIRECT_EXTENTS..];
            let num_ind_blocks = div_ceil_usize(overflow.len(), INDIRECT_EXTENTS_PER_BLOCK);
            let ind_phys = self.alloc_blocks_in_tx(tx, sb, num_ind_blocks as u32)?;
            inode.indirect_extent_block = ind_phys[0];

            for (idx, chunk) in overflow.chunks(INDIRECT_EXTENTS_PER_BLOCK).enumerate() {
                let mut blk = [0u8; ASTRALIS_BLOCK_SIZE];
                blk[0..4].copy_from_slice(&EXTENT_BLOCK_MAGIC);
                blk[4..8].copy_from_slice(&(chunk.len() as u32).to_le_bytes());
                let next_blk = if idx + 1 < ind_phys.len() {
                    ind_phys[idx + 1]
                } else {
                    0
                };
                blk[8..16].copy_from_slice(&next_blk.to_le_bytes());
                for (j, ext) in chunk.iter().enumerate() {
                    let off = 16 + j * 16;
                    ext.encode(&mut blk[off..off + 16]);
                }
                tx.write_block(ind_phys[idx], blk);
            }
        }
        Ok(())
    }

    fn read_inode_data(&mut self, tx: Option<&JournalTx>, inode: &Inode) -> Result<Vec<u8>, FsError> {
        if inode.size == 0 {
            return Ok(Vec::new());
        }
        let extents = self.collect_extents(tx, inode)?;
        let total_bytes = inode.size as usize;
        let mut out = Vec::with_capacity(total_bytes);
        let mut remaining = total_bytes;
        for ext in extents {
            for i in 0..ext.block_count {
                if remaining == 0 {
                    break;
                }
                let blk = match tx {
                    Some(t) => t.read_block(
                        &mut self.dev,
                        self.sectors_per_block,
                        ext.phys_block + i as u64,
                    )?,
                    None => read_raw_block(
                        &mut self.dev,
                        self.sectors_per_block,
                        ext.phys_block + i as u64,
                    )?,
                };
                let take = remaining.min(ASTRALIS_BLOCK_SIZE);
                out.extend_from_slice(&blk[..take]);
                remaining -= take;
            }
        }
        if remaining != 0 {
            return Err(FsError::Corrupted("inode extents shorter than file size"));
        }
        Ok(out)
    }

    /// Writes directory stream bytes into `dir_inode` inside `tx` (journals dir blocks if small,
    /// or writes ordered data blocks first if directory is huge).
    fn write_dir_records_in_tx(
        &mut self,
        tx: &mut JournalTx,
        sb: &mut Superblock,
        dir_ino: u32,
        dir_inode: &mut Inode,
        records: &[DirRecord],
        ts: u64,
    ) -> Result<(), FsError> {
        let encoded = encode_dir_records(records);
        let needed_blocks = div_ceil_usize(encoded.len(), ASTRALIS_BLOCK_SIZE);

        // Free old directory blocks first in tx (safe because tx hasn't committed yet and
        // we allocate fresh blocks or journal them atomically).
        // Actually, allocate new blocks BEFORE freeing old ones so old dir blocks remain
        // untouched on disk if a crash happens before journal commit!
        let old_extents = self.collect_extents(Some(tx), dir_inode)?;
        let old_indirects = self.collect_indirect_blocks(Some(tx), dir_inode)?;

        let new_blocks = self.alloc_blocks_in_tx(tx, sb, needed_blocks as u32)?;
        let max_journal_budget = (sb.journal_blocks as usize).saturating_sub(8);
        let journal_dir_blocks = new_blocks.len() + tx.blocks.len() < max_journal_budget;

        for (i, &phys) in new_blocks.iter().enumerate() {
            let mut blk = [0u8; ASTRALIS_BLOCK_SIZE];
            let start = i * ASTRALIS_BLOCK_SIZE;
            let end = (start + ASTRALIS_BLOCK_SIZE).min(encoded.len());
            if start < end {
                blk[..end - start].copy_from_slice(&encoded[start..end]);
            }
            if journal_dir_blocks {
                tx.write_block(phys, blk);
            } else {
                write_raw_block(&mut self.dev, self.sectors_per_block, phys, &blk)?;
            }
        }
        if !journal_dir_blocks && !new_blocks.is_empty() {
            self.dev.flush()?;
        }

        // Now free old directory blocks & indirects in tx.
        let mut to_free = Vec::new();
        for ext in &old_extents {
            for i in 0..ext.block_count {
                to_free.push(ext.phys_block + i as u64);
            }
        }
        to_free.extend_from_slice(&old_indirects);
        self.mark_blocks_in_tx(tx, sb, &to_free, false)?;

        let new_extents = Self::blocks_to_extents(&new_blocks, 0);
        self.store_extents_in_inode(tx, sb, dir_inode, &new_extents)?;
        dir_inode.size = encoded.len() as u64;
        dir_inode.modified_ts = ts;
        self.write_inode(tx, dir_ino, dir_inode)
    }

    fn resolve_path(&mut self, path: &str) -> Result<(u32, Inode), FsError> {
        let comps = path_components(path)?;
        let mut cur_ino = self.sb.root_inode;
        let mut cur_inode = self.read_inode(None, cur_ino)?;
        for comp in comps {
            if !cur_inode.is_dir() {
                return Err(FsError::NotADirectory);
            }
            let dir_data = self.read_inode_data(None, &cur_inode)?;
            let records = decode_dir_records(&dir_data)?;
            let rec = records
                .iter()
                .find(|r| r.name == comp)
                .ok_or(FsError::NotFound)?;
            cur_ino = rec.inode;
            cur_inode = self.read_inode(None, cur_ino)?;
        }
        Ok((cur_ino, cur_inode))
    }

    fn write_data_blocks_ordered(&mut self, blocks: &[u64], data: &[u8]) -> Result<(), FsError> {
        for (i, &phys) in blocks.iter().enumerate() {
            let mut blk = [0u8; ASTRALIS_BLOCK_SIZE];
            let start = i * ASTRALIS_BLOCK_SIZE;
            let end = (start + ASTRALIS_BLOCK_SIZE).min(data.len());
            if start < end {
                blk[..end - start].copy_from_slice(&data[start..end]);
            }
            write_raw_block(&mut self.dev, self.sectors_per_block, phys, &blk)?;
        }
        if !blocks.is_empty() {
            self.dev.flush()?;
        }
        Ok(())
    }
}

impl<D: BlockDevice> FileSystem for AstralisFs<D> {
    fn read_dir(&mut self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let (_, inode) = self.resolve_path(path)?;
        if !inode.is_dir() {
            return Err(FsError::NotADirectory);
        }
        let raw = self.read_inode_data(None, &inode)?;
        let records = decode_dir_records(&raw)?;
        let mut out = Vec::with_capacity(records.len());
        for rec in records {
            let child = self.read_inode(None, rec.inode)?;
            out.push(DirEntry {
                name: rec.name,
                is_dir: child.is_dir(),
                size: if child.is_dir() { 0 } else { child.size },
                modified_ts: child.modified_ts,
            });
        }
        Ok(out)
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FsError> {
        let (_, inode) = self.resolve_path(path)?;
        if inode.is_dir() {
            return Err(FsError::IsADirectory);
        }
        self.read_inode_data(None, &inode)
    }

    fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;
        let (parent_ino, mut parent_inode) = self.resolve_path(&parent_path)?;
        if !parent_inode.is_dir() {
            return Err(FsError::NotADirectory);
        }

        let parent_raw = self.read_inode_data(None, &parent_inode)?;
        let mut records = decode_dir_records(&parent_raw)?;
        let existing_ino = records.iter().find(|r| r.name == name).map(|r| r.inode);

        if let Some(ino) = existing_ino {
            let existing_inode = self.read_inode(None, ino)?;
            if existing_inode.is_dir() {
                return Err(FsError::IsADirectory);
            }
        }

        let needed_blocks = div_ceil_usize(data.len(), ASTRALIS_BLOCK_SIZE) as u32;
        let ts = self.next_ts();

        // Phase 0 (data=ordered): Try to allocate brand-new blocks before touching old blocks.
        let mut reuse_old_blocks = false;
        let data_blocks = match self.find_free_blocks(needed_blocks, &[]) {
            Ok(blks) => blks,
            Err(FsError::NoSpace) => {
                // If overwriting and freeing old file's blocks yields enough space, allow reuse.
                if let Some(ino) = existing_ino {
                    let old_inode = self.read_inode(None, ino)?;
                    let old_extents = self.collect_extents(None, &old_inode)?;
                    let old_count: u64 = old_extents.iter().map(|e| e.block_count as u64).sum();
                    if self.sb.free_blocks + old_count >= needed_blocks as u64 {
                        reuse_old_blocks = true;
                        Vec::new()
                    } else {
                        return Err(FsError::NoSpace);
                    }
                } else {
                    return Err(FsError::NoSpace);
                }
            }
            Err(err) => return Err(err),
        };

        if !reuse_old_blocks {
            // Write new data to unreferenced free blocks and flush BEFORE metadata WAL commit.
            self.write_data_blocks_ordered(&data_blocks, data)?;
        }

        let mut tx = JournalTx::new();
        let mut sb_next = self.sb.clone();

        if let Some(ino) = existing_ino {
            let mut file_inode = self.read_inode(Some(&tx), ino)?;
            let final_blocks = if reuse_old_blocks {
                self.free_extents_and_indirects_in_tx(&mut tx, &mut sb_next, &file_inode)?;
                let blks = self.alloc_blocks_in_tx(&mut tx, &mut sb_next, needed_blocks)?;
                self.write_data_blocks_ordered(&blks, data)?;
                blks
            } else {
                self.mark_blocks_in_tx(&mut tx, &mut sb_next, &data_blocks, true)?;
                self.free_extents_and_indirects_in_tx(&mut tx, &mut sb_next, &file_inode)?;
                data_blocks
            };

            let extents = Self::blocks_to_extents(&final_blocks, 0);
            self.store_extents_in_inode(&mut tx, &mut sb_next, &mut file_inode, &extents)?;
            file_inode.size = data.len() as u64;
            file_inode.modified_ts = ts;
            self.write_inode(&mut tx, ino, &file_inode)?;
        } else {
            self.mark_blocks_in_tx(&mut tx, &mut sb_next, &data_blocks, true)?;
            let new_ino = self.alloc_inode(&mut tx, &mut sb_next)?;
            let mut new_inode = Inode {
                mode: INODE_FILE,
                flags: 0,
                links: 1,
                size: data.len() as u64,
                created_ts: ts,
                modified_ts: ts,
                extent_count: 0,
                indirect_extent_block: 0,
                direct_extents: [Extent::default(); DIRECT_EXTENTS],
            };
            let extents = Self::blocks_to_extents(&data_blocks, 0);
            self.store_extents_in_inode(&mut tx, &mut sb_next, &mut new_inode, &extents)?;
            self.write_inode(&mut tx, new_ino, &new_inode)?;

            records.push(DirRecord {
                inode: new_ino,
                file_type: DIR_TYPE_FILE,
                name,
            });
            self.write_dir_records_in_tx(
                &mut tx,
                &mut sb_next,
                parent_ino,
                &mut parent_inode,
                &records,
                ts,
            )?;
        }

        self.commit_tx(tx, sb_next)
    }

    fn append_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (ino, mut inode) = match self.resolve_path(path) {
            Ok(pair) => pair,
            Err(FsError::NotFound) => return self.write_file(path, data),
            Err(err) => return Err(err),
        };
        if inode.is_dir() {
            return Err(FsError::IsADirectory);
        }
        if data.is_empty() {
            return Ok(());
        }

        let old_size = inode.size as usize;
        let tail_offset = old_size % ASTRALIS_BLOCK_SIZE;
        let old_extents = self.collect_extents(None, &inode)?;
        let old_indirects = self.collect_indirect_blocks(None, &inode)?;

        // Prepare replacement tail block (Copy-on-Write) + any additional new blocks.
        let mut payload = Vec::new();
        let mut old_tail_phys: Option<u64> = None;
        if tail_offset != 0 {
            let last_ext = old_extents
                .last()
                .ok_or(FsError::Corrupted("non-zero file missing tail extent"))?;
            let tail_phys = last_ext.phys_block + (last_ext.block_count as u64) - 1;
            let old_tail_blk = read_raw_block(&mut self.dev, self.sectors_per_block, tail_phys)?;
            payload.extend_from_slice(&old_tail_blk[..tail_offset]);
            old_tail_phys = Some(tail_phys);
        }
        payload.extend_from_slice(data);

        let new_blocks_needed = div_ceil_usize(payload.len(), ASTRALIS_BLOCK_SIZE) as u32;
        let new_blocks = self.find_free_blocks(new_blocks_needed, &[])?;
        self.write_data_blocks_ordered(&new_blocks, &payload)?;

        let ts = self.next_ts();
        let mut tx = JournalTx::new();
        let mut sb_next = self.sb.clone();

        // Mark new blocks allocated and free replaced tail block (plus old indirects which will be rebuilt).
        self.mark_blocks_in_tx(&mut tx, &mut sb_next, &new_blocks, true)?;
        let mut updated_extents = old_extents;
        if let Some(tail_phys) = old_tail_phys {
            self.mark_blocks_in_tx(&mut tx, &mut sb_next, &[tail_phys], false)?;
            if let Some(last) = updated_extents.last_mut() {
                if last.block_count <= 1 {
                    updated_extents.pop();
                } else {
                    last.block_count -= 1;
                }
            }
        }
        self.mark_blocks_in_tx(&mut tx, &mut sb_next, &old_indirects, false)?;

        let start_logical: u32 = updated_extents.iter().map(|e| e.block_count).sum();
        let appended_extents = Self::blocks_to_extents(&new_blocks, start_logical);
        updated_extents.extend_from_slice(&appended_extents);

        self.store_extents_in_inode(&mut tx, &mut sb_next, &mut inode, &updated_extents)?;
        inode.size = (old_size + data.len()) as u64;
        inode.modified_ts = ts;
        self.write_inode(&mut tx, ino, &inode)?;

        self.commit_tx(tx, sb_next)
    }

    fn create_dir(&mut self, path: &str) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;
        let (parent_ino, mut parent_inode) = self.resolve_path(&parent_path)?;
        if !parent_inode.is_dir() {
            return Err(FsError::NotADirectory);
        }
        let parent_raw = self.read_inode_data(None, &parent_inode)?;
        let mut records = decode_dir_records(&parent_raw)?;
        if records.iter().any(|r| r.name == name) {
            return Err(FsError::AlreadyExists);
        }

        let ts = self.next_ts();
        let mut tx = JournalTx::new();
        let mut sb_next = self.sb.clone();

        let new_ino = self.alloc_inode(&mut tx, &mut sb_next)?;
        let new_dir = Inode {
            mode: INODE_DIR,
            flags: 0,
            links: 2,
            size: 0,
            created_ts: ts,
            modified_ts: ts,
            extent_count: 0,
            indirect_extent_block: 0,
            direct_extents: [Extent::default(); DIRECT_EXTENTS],
        };
        self.write_inode(&mut tx, new_ino, &new_dir)?;

        records.push(DirRecord {
            inode: new_ino,
            file_type: DIR_TYPE_DIR,
            name,
        });
        parent_inode.links = parent_inode.links.saturating_add(1);
        self.write_dir_records_in_tx(
            &mut tx,
            &mut sb_next,
            parent_ino,
            &mut parent_inode,
            &records,
            ts,
        )?;

        self.commit_tx(tx, sb_next)
    }

    fn remove(&mut self, path: &str) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        let (parent_ino, mut parent_inode) = self.resolve_path(&parent_path)?;
        if !parent_inode.is_dir() {
            return Err(FsError::NotADirectory);
        }
        let parent_raw = self.read_inode_data(None, &parent_inode)?;
        let mut records = decode_dir_records(&parent_raw)?;
        let pos = records
            .iter()
            .position(|r| r.name == name)
            .ok_or(FsError::NotFound)?;
        let target_ino = records[pos].inode;
        let target_inode = self.read_inode(None, target_ino)?;

        if target_inode.is_dir() {
            let child_raw = self.read_inode_data(None, &target_inode)?;
            let child_records = decode_dir_records(&child_raw)?;
            if !child_records.is_empty() {
                return Err(FsError::DirectoryNotEmpty);
            }
        }

        let ts = self.next_ts();
        let mut tx = JournalTx::new();
        let mut sb_next = self.sb.clone();

        self.free_extents_and_indirects_in_tx(&mut tx, &mut sb_next, &target_inode)?;
        self.write_inode(&mut tx, target_ino, &Inode::default())?;
        sb_next.free_inodes = sb_next.free_inodes.saturating_add(1);

        records.remove(pos);
        if target_inode.is_dir() {
            parent_inode.links = parent_inode.links.saturating_sub(1).max(2);
        }
        self.write_dir_records_in_tx(
            &mut tx,
            &mut sb_next,
            parent_ino,
            &mut parent_inode,
            &records,
            ts,
        )?;

        self.commit_tx(tx, sb_next)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        if self.dev.is_read_only() {
            return Err(FsError::ReadOnly);
        }
        let norm_from = normalize_path(from)?;
        let norm_to = normalize_path(to)?;
        if norm_from == "/" || norm_to == "/" {
            return Err(FsError::InvalidPath);
        }
        if norm_from == norm_to {
            let _ = self.resolve_path(&norm_from)?;
            return Ok(());
        }
        if let Some(rest) = norm_to.strip_prefix(&norm_from) {
            if rest.starts_with('/') {
                return Err(FsError::InvalidPath);
            }
        }

        let (src_parent_path, src_name) = split_parent_name(&norm_from)?;
        let (dst_parent_path, dst_name) = split_parent_name(&norm_to)?;
        validate_entry_name(&dst_name)?;

        let (src_parent_ino, mut src_parent_inode) = self.resolve_path(&src_parent_path)?;
        if !src_parent_inode.is_dir() {
            return Err(FsError::NotADirectory);
        }
        let (dst_parent_ino, mut dst_parent_inode) = self.resolve_path(&dst_parent_path)?;
        if !dst_parent_inode.is_dir() {
            return Err(FsError::NotADirectory);
        }

        let src_raw = self.read_inode_data(None, &src_parent_inode)?;
        let mut src_records = decode_dir_records(&src_raw)?;
        let src_pos = src_records
            .iter()
            .position(|r| r.name == src_name)
            .ok_or(FsError::NotFound)?;
        let moved_rec = src_records[src_pos].clone();
        let moved_inode = self.read_inode(None, moved_rec.inode)?;

        let mut dst_records = if src_parent_ino == dst_parent_ino {
            src_records.clone()
        } else {
            let dst_raw = self.read_inode_data(None, &dst_parent_inode)?;
            decode_dir_records(&dst_raw)?
        };

        let existing_dst_pos = dst_records.iter().position(|r| r.name == dst_name);
        let mut replaced_inode_info: Option<(u32, Inode)> = None;
        if let Some(dpos) = existing_dst_pos {
            let dst_ino = dst_records[dpos].inode;
            let dst_inode = self.read_inode(None, dst_ino)?;
            if moved_inode.is_dir() && !dst_inode.is_dir() {
                return Err(FsError::NotADirectory);
            }
            if !moved_inode.is_dir() && dst_inode.is_dir() {
                return Err(FsError::IsADirectory);
            }
            if dst_inode.is_dir() {
                let sub_raw = self.read_inode_data(None, &dst_inode)?;
                if !decode_dir_records(&sub_raw)?.is_empty() {
                    return Err(FsError::DirectoryNotEmpty);
                }
            }
            replaced_inode_info = Some((dst_ino, dst_inode));
        }

        let ts = self.next_ts();
        let mut tx = JournalTx::new();
        let mut sb_next = self.sb.clone();

        let replaced_was_dir = replaced_inode_info
            .as_ref()
            .map(|(_, ino)| ino.is_dir())
            .unwrap_or(false);

        // Free any overwritten destination inode & its blocks.
        if let Some((old_ino, old_inode)) = replaced_inode_info {
            self.free_extents_and_indirects_in_tx(&mut tx, &mut sb_next, &old_inode)?;
            self.write_inode(&mut tx, old_ino, &Inode::default())?;
            sb_next.free_inodes = sb_next.free_inodes.saturating_add(1);
        }

        if src_parent_ino == dst_parent_ino {
            if let Some(dpos) = dst_records.iter().position(|r| r.name == dst_name) {
                dst_records.remove(dpos);
            }
            let cur_src_pos = dst_records
                .iter()
                .position(|r| r.name == src_name)
                .ok_or(FsError::NotFound)?;
            dst_records[cur_src_pos].name = dst_name;
            if replaced_was_dir {
                src_parent_inode.links = src_parent_inode.links.saturating_sub(1).max(2);
            }
            self.write_dir_records_in_tx(
                &mut tx,
                &mut sb_next,
                src_parent_ino,
                &mut src_parent_inode,
                &dst_records,
                ts,
            )?;
        } else {
            src_records.remove(src_pos);
            if let Some(dpos) = dst_records.iter().position(|r| r.name == dst_name) {
                dst_records.remove(dpos);
            }
            dst_records.push(DirRecord {
                inode: moved_rec.inode,
                file_type: moved_rec.file_type,
                name: dst_name,
            });

            if moved_inode.is_dir() {
                src_parent_inode.links = src_parent_inode.links.saturating_sub(1).max(2);
                if !replaced_was_dir {
                    dst_parent_inode.links = dst_parent_inode.links.saturating_add(1);
                }
            }

            self.write_dir_records_in_tx(
                &mut tx,
                &mut sb_next,
                src_parent_ino,
                &mut src_parent_inode,
                &src_records,
                ts,
            )?;
            self.write_dir_records_in_tx(
                &mut tx,
                &mut sb_next,
                dst_parent_ino,
                &mut dst_parent_inode,
                &dst_records,
                ts,
            )?;
        }

        self.commit_tx(tx, sb_next)
    }

    fn stat(&mut self, path: &str) -> Result<DirEntry, FsError> {
        let norm = normalize_path(path)?;
        let (_, inode) = self.resolve_path(&norm)?;
        if inode.mode == INODE_FREE {
            return Err(FsError::NotFound);
        }
        let name = if norm == "/" {
            String::from("/")
        } else {
            split_parent_name(&norm)?.1
        };
        Ok(DirEntry {
            name,
            is_dir: inode.is_dir(),
            size: if inode.is_file() { inode.size } else { 0 },
            modified_ts: inode.modified_ts,
        })
    }

    fn fs_stats(&mut self) -> Result<FsStats, FsError> {
        let data_blocks = self.sb.total_blocks.saturating_sub(self.sb.data_start);
        let total_bytes = data_blocks.saturating_mul(ASTRALIS_BLOCK_SIZE as u64);
        let free_bytes = self.sb.free_blocks.saturating_mul(ASTRALIS_BLOCK_SIZE as u64);
        let used_bytes = total_bytes.saturating_sub(free_bytes);
        Ok(FsStats {
            fs_type: String::from("astralisfs"),
            label: self.sb.label_str(),
            total_bytes,
            used_bytes,
            free_bytes,
        })
    }

    fn sync(&mut self) -> Result<(), FsError> {
        self.dev.flush()?;
        Ok(())
    }
}
