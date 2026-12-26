//! ISO-9660 (ECMA-119) + Rock Ridge (SUSP / RRIP `NM`, `CE`, `SP`, `ST`) Read-Only Driver
//! for Astralis OS Live/Install optical & hybrid media (`/cdrom`).
//!
//! Transparently supports both:
//! - 2048-byte sector devices (SATAPI / ATAPI optical CD-ROM drives)
//! - 512-byte sector devices (USB / HDD hybrid ISO images)

use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use astralis_abi::BlockDevice;

use crate::vfs::{normalize_path, path_components, DirEntry, FileSystem, FsError, FsStats};

/// Standard ISO-9660 logical sector size (2048 bytes).
pub const ISO_SECTOR_SIZE: usize = 2048;

const PVD_START_SECTOR: u64 = 16;
const MAX_VOLUME_DESCRIPTORS: u64 = 64;
const ISO_STANDARD_ID: &[u8; 5] = b"CD001";

const VD_TYPE_PRIMARY: u8 = 1;
const VD_TYPE_TERMINATOR: u8 = 255;

const FLAG_DIRECTORY: u8 = 0x02;
const FLAG_MULTI_EXTENT: u8 = 0x80;

const MAX_CE_HOPS: usize = 16;

#[derive(Debug, Clone)]
struct IsoExtent {
    lba: u32,
    len: u32,
}

#[derive(Debug, Clone)]
struct IsoEntry {
    name: String,
    is_dir: bool,
    size: u64,
    modified_ts: u64,
    extents: Vec<IsoExtent>,
    has_rock_ridge_name: bool,
}

fn decode_iso_datetime(bytes: &[u8]) -> u64 {
    if bytes.len() < 7 {
        return 0;
    }
    let year = 1900u64 + (bytes[0] as u64);
    let month = (bytes[1] as u64).clamp(1, 12);
    let day = (bytes[2] as u64).clamp(1, 31);
    let hour = (bytes[3] as u64).min(23);
    let min = (bytes[4] as u64).min(59);
    let sec = (bytes[5] as u64).min(59);
    if year < 1970 {
        return 0;
    }
    let days = (year - 1970) * 365 + (year - 1969) / 4 + (month - 1) * 30 + (day - 1);
    days * 86_400 + hour * 3_600 + min * 60 + sec
}

/// Normalizes an ISO-9660 file identifier by stripping `;version` and trailing `.`.
fn normalize_iso_name(raw: &[u8]) -> String {
    let s = String::from_utf8_lossy(raw);
    let without_ver = match s.rfind(';') {
        Some(pos) => &s[..pos],
        None => &s,
    };
    let trimmed = without_ver.strip_suffix('.').unwrap_or(without_ver);
    trimmed.to_string()
}

/// Mounted read-only ISO-9660 + Rock Ridge filesystem driver.
pub struct Iso9660Fs<D: BlockDevice> {
    dev: D,
    dev_sector_size: usize,
    logical_block_size: usize,
    volume_label: String,
    volume_blocks: u32,
    root_extent_lba: u32,
    root_data_len: u32,
    susp_skip: usize,
}

impl<D: BlockDevice> Iso9660Fs<D> {
    /// Mounts an ISO-9660 filesystem from any 512-byte or 2048-byte sector [`BlockDevice`].
    pub fn mount(mut dev: D) -> Result<Self, FsError> {
        let dev_sector_size = dev.sector_size();
        if dev_sector_size == 0
            || dev_sector_size > ISO_SECTOR_SIZE
            || ISO_SECTOR_SIZE % dev_sector_size != 0
        {
            return Err(FsError::NotSupported);
        }

        let mut pvd: Option<[u8; ISO_SECTOR_SIZE]> = None;
        for idx in 0..MAX_VOLUME_DESCRIPTORS {
            let mut sec = [0u8; ISO_SECTOR_SIZE];
            Self::read_iso_sector_raw(&mut dev, dev_sector_size, PVD_START_SECTOR + idx, &mut sec)?;
            if &sec[1..6] != ISO_STANDARD_ID || sec[6] != 1 {
                return Err(FsError::Corrupted("invalid ISO-9660 CD001 signature"));
            }
            match sec[0] {
                VD_TYPE_PRIMARY => {
                    pvd = Some(sec);
                    break;
                }
                VD_TYPE_TERMINATOR => break,
                _ => {}
            }
        }

        let pvd = pvd.ok_or(FsError::Corrupted("ISO-9660 Primary Volume Descriptor not found"))?;

        let volume_label = String::from_utf8_lossy(&pvd[40..72])
            .trim_end_matches(' ')
            .to_string();
        let volume_blocks = u32::from_le_bytes(pvd[80..84].try_into().unwrap());
        let logical_block_size = u16::from_le_bytes(pvd[128..130].try_into().unwrap()) as usize;
        if logical_block_size == 0
            || !logical_block_size.is_power_of_two()
            || logical_block_size < dev_sector_size
            || logical_block_size % dev_sector_size != 0
            || logical_block_size > 8192
        {
            return Err(FsError::Corrupted("unsupported ISO-9660 logical block size"));
        }

        // Parse 34-byte Root Directory Record at PVD offset 156..190.
        let root_rec = &pvd[156..190];
        let root_rec_len = root_rec[0] as usize;
        if root_rec_len < 34 {
            return Err(FsError::Corrupted("invalid ISO-9660 root directory record"));
        }
        let root_ext_attr = root_rec[1] as u32;
        let root_extent_lba =
            u32::from_le_bytes(root_rec[2..6].try_into().unwrap()).saturating_add(root_ext_attr);
        let root_data_len = u32::from_le_bytes(root_rec[10..14].try_into().unwrap());
        if root_data_len == 0 {
            return Err(FsError::Corrupted("empty ISO-9660 root directory"));
        }

        let mut fs = Self {
            dev,
            dev_sector_size,
            logical_block_size,
            volume_label,
            volume_blocks,
            root_extent_lba,
            root_data_len,
            susp_skip: 0,
        };

        // Detect optional SUSP `SP` bytes-skipped offset from root directory's "." entry.
        fs.susp_skip = fs.detect_susp_skip()?;
        Ok(fs)
    }

    /// Returns the trimmed ISO-9660 volume identifier.
    pub fn volume_label(&self) -> &str {
        &self.volume_label
    }

    /// Returns the ISO logical block size (normally 2048 bytes).
    pub fn logical_block_size(&self) -> usize {
        self.logical_block_size
    }

    /// Consumes the driver and returns the underlying block device.
    pub fn into_device(self) -> D {
        self.dev
    }

    /// Borrows the underlying block device immutably.
    pub fn device(&self) -> &D {
        &self.dev
    }

    fn read_iso_sector_raw(
        dev: &mut D,
        dev_sector_size: usize,
        iso_lba: u64,
        buf: &mut [u8; ISO_SECTOR_SIZE],
    ) -> Result<(), FsError> {
        let ratio = (ISO_SECTOR_SIZE / dev_sector_size) as u64;
        let dev_lba = iso_lba
            .checked_mul(ratio)
            .ok_or(FsError::Corrupted("ISO sector LBA overflow"))?;
        dev.read_sectors(dev_lba, buf)?;
        Ok(())
    }

    fn read_logical_block(&mut self, block_lba: u64, buf: &mut [u8]) -> Result<(), FsError> {
        debug_assert_eq!(buf.len(), self.logical_block_size);
        let ratio = (self.logical_block_size / self.dev_sector_size) as u64;
        let dev_lba = block_lba
            .checked_mul(ratio)
            .ok_or(FsError::Corrupted("ISO logical block LBA overflow"))?;
        self.dev.read_sectors(dev_lba, buf)?;
        Ok(())
    }

    /// Reads `len` bytes starting at `block_lba` (with optional byte `offset` within the block).
    fn read_extent_bytes(
        &mut self,
        block_lba: u64,
        offset: usize,
        len: usize,
    ) -> Result<Vec<u8>, FsError> {
        if len == 0 {
            return Ok(Vec::new());
        }
        let lbs = self.logical_block_size;
        let start_block = block_lba + (offset / lbs) as u64;
        let first_off = offset % lbs;
        let mut out = Vec::with_capacity(len);
        let mut blk = vec![0u8; lbs];
        let mut cur_block = start_block;
        let mut cur_off = first_off;
        let mut remaining = len;

        while remaining > 0 {
            self.read_logical_block(cur_block, &mut blk)?;
            let avail = lbs - cur_off;
            let take = remaining.min(avail);
            out.extend_from_slice(&blk[cur_off..cur_off + take]);
            remaining -= take;
            cur_off = 0;
            cur_block += 1;
        }
        Ok(out)
    }

    fn detect_susp_skip(&mut self) -> Result<usize, FsError> {
        let mut blk = vec![0u8; self.logical_block_size];
        self.read_logical_block(self.root_extent_lba as u64, &mut blk)?;
        let rec_len = blk[0] as usize;
        if rec_len < 34 || rec_len > self.logical_block_size {
            return Ok(0);
        }
        let id_len = blk[32] as usize;
        let su_start = 33 + id_len + usize::from(id_len % 2 == 0);
        if su_start + 7 <= rec_len {
            let su = &blk[su_start..rec_len];
            if &su[0..2] == b"SP" && su[2] >= 7 && su[4] == 0xBE && su[5] == 0xEF {
                return Ok(su[6] as usize);
            }
        }
        Ok(0)
    }

    /// Parses SUSP/RRIP System Use entries (including `CE` continuation blocks) to extract
    /// the Rock Ridge alternate filename (`NM`), if present.
    fn parse_rock_ridge_name(&mut self, initial_su: &[u8]) -> Result<Option<String>, FsError> {
        let mut nm_bytes: Vec<u8> = Vec::new();
        let mut found_nm = false;

        let mut current_buf: Vec<u8> = initial_su.to_vec();
        let mut ce_hops = 0usize;

        loop {
            let mut next_ce: Option<(u32, u32, u32)> = None;
            let mut pos = 0usize;
            while pos + 4 <= current_buf.len() {
                let sig = [current_buf[pos], current_buf[pos + 1]];
                let entry_len = current_buf[pos + 2] as usize;
                if entry_len < 4 || pos + entry_len > current_buf.len() {
                    break;
                }
                let body = &current_buf[pos..pos + entry_len];
                match &sig {
                    b"NM" => {
                        if entry_len >= 5 {
                            let flags = body[4];
                            // Skip CURRENT (0x02) and PARENT (0x04) special names.
                            if (flags & 0x06) == 0 {
                                found_nm = true;
                                nm_bytes.extend_from_slice(&body[5..entry_len]);
                            }
                        }
                    }
                    b"CE" => {
                        if entry_len >= 28 {
                            let ce_block = u32::from_le_bytes(body[4..8].try_into().unwrap());
                            let ce_off = u32::from_le_bytes(body[12..16].try_into().unwrap());
                            let ce_len = u32::from_le_bytes(body[20..24].try_into().unwrap());
                            if ce_len > 0 && ce_len <= 65_536 {
                                next_ce = Some((ce_block, ce_off, ce_len));
                            }
                        }
                    }
                    b"ST" => {
                        next_ce = None;
                        break;
                    }
                    _ => {}
                }
                pos += entry_len;
            }

            if let Some((ce_block, ce_off, ce_len)) = next_ce {
                if ce_hops >= MAX_CE_HOPS {
                    break;
                }
                ce_hops += 1;
                current_buf = self.read_extent_bytes(
                    ce_block as u64,
                    ce_off as usize,
                    ce_len as usize,
                )?;
            } else {
                break;
            }
        }

        if found_nm && !nm_bytes.is_empty() {
            Ok(Some(String::from_utf8_lossy(&nm_bytes).into_owned()))
        } else {
            Ok(None)
        }
    }

    fn list_directory(&mut self, dir_lba: u32, dir_len: u32) -> Result<Vec<IsoEntry>, FsError> {
        let raw = self.read_extent_bytes(dir_lba as u64, 0, dir_len as usize)?;
        let lbs = self.logical_block_size;
        let mut entries: Vec<IsoEntry> = Vec::new();
        let mut pending_multi: Option<IsoEntry> = None;

        let mut block_base = 0usize;
        while block_base < raw.len() {
            let block_end = (block_base + lbs).min(raw.len());
            let mut pos = block_base;
            while pos < block_end {
                let rec_len = raw[pos] as usize;
                if rec_len == 0 {
                    // ISO-9660 pads remaining bytes of a logical block with zeros.
                    break;
                }
                if rec_len < 33 || pos + rec_len > block_end {
                    return Err(FsError::Corrupted("invalid ISO-9660 directory record length"));
                }
                let rec = &raw[pos..pos + rec_len];
                pos += rec_len;

                let ext_attr_len = rec[1] as u32;
                let extent_lba = u32::from_le_bytes(rec[2..6].try_into().unwrap())
                    .saturating_add(ext_attr_len);
                let data_len = u32::from_le_bytes(rec[10..14].try_into().unwrap());
                let modified_ts = decode_iso_datetime(&rec[18..25]);
                let flags = rec[25];
                let file_id_len = rec[32] as usize;
                if 33 + file_id_len > rec_len {
                    return Err(FsError::Corrupted("ISO-9660 file_id_len exceeds record"));
                }
                let file_id = &rec[33..33 + file_id_len];

                // Skip "." ([0x00]) and ".." ([0x01]).
                if file_id == [0x00] || file_id == [0x01] {
                    continue;
                }

                let su_start = 33 + file_id_len + usize::from(file_id_len % 2 == 0);
                let su_effective_start = su_start.saturating_add(self.susp_skip);
                let rr_name = if su_effective_start < rec_len {
                    self.parse_rock_ridge_name(&rec[su_effective_start..rec_len])?
                } else {
                    None
                };

                let (name, has_rr) = match rr_name {
                    Some(nm) => (nm, true),
                    None => (normalize_iso_name(file_id), false),
                };

                let is_dir = (flags & FLAG_DIRECTORY) != 0;
                let is_multi = (flags & FLAG_MULTI_EXTENT) != 0;
                let ext = IsoExtent {
                    lba: extent_lba,
                    len: data_len,
                };

                if let Some(mut acc) = pending_multi.take() {
                    acc.extents.push(ext);
                    acc.size = acc.size.saturating_add(data_len as u64);
                    if is_multi {
                        pending_multi = Some(acc);
                    } else {
                        entries.push(acc);
                    }
                } else {
                    let entry = IsoEntry {
                        name,
                        is_dir,
                        size: data_len as u64,
                        modified_ts,
                        extents: vec![ext],
                        has_rock_ridge_name: has_rr,
                    };
                    if is_multi {
                        pending_multi = Some(entry);
                    } else {
                        entries.push(entry);
                    }
                }
            }
            block_base += lbs;
        }

        if let Some(acc) = pending_multi {
            entries.push(acc);
        }

        Ok(entries)
    }

    fn resolve_path(&mut self, path: &str) -> Result<IsoEntry, FsError> {
        let norm = normalize_path(path)?;
        if norm == "/" {
            return Ok(IsoEntry {
                name: String::from("/"),
                is_dir: true,
                size: 0,
                modified_ts: 0,
                extents: vec![IsoExtent {
                    lba: self.root_extent_lba,
                    len: self.root_data_len,
                }],
                has_rock_ridge_name: false,
            });
        }

        let comps = path_components(&norm)?;
        let mut cur_lba = self.root_extent_lba;
        let mut cur_len = self.root_data_len;

        for (idx, comp) in comps.iter().enumerate() {
            let entries = self.list_directory(cur_lba, cur_len)?;
            // Prefer exact match; fall back to case-insensitive match for plain ISO names or convenience.
            let found = entries
                .iter()
                .find(|e| e.name == *comp)
                .or_else(|| {
                    entries
                        .iter()
                        .find(|e| e.name.eq_ignore_ascii_case(comp))
                })
                .cloned()
                .ok_or(FsError::NotFound)?;

            if idx + 1 == comps.len() {
                return Ok(found);
            }
            if !found.is_dir {
                return Err(FsError::NotADirectory);
            }
            let first = found
                .extents
                .first()
                .ok_or(FsError::Corrupted("ISO directory missing extent"))?;
            cur_lba = first.lba;
            cur_len = first.len;
        }

        Err(FsError::NotFound)
    }
}

impl<D: BlockDevice> FileSystem for Iso9660Fs<D> {
    fn read_dir(&mut self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let entry = self.resolve_path(path)?;
        if !entry.is_dir {
            return Err(FsError::NotADirectory);
        }
        let first = entry
            .extents
            .first()
            .ok_or(FsError::Corrupted("ISO directory missing extent"))?;
        let children = self.list_directory(first.lba, first.len)?;
        Ok(children
            .into_iter()
            .map(|e| DirEntry {
                name: e.name,
                is_dir: e.is_dir,
                size: if e.is_dir { 0 } else { e.size },
                modified_ts: e.modified_ts,
            })
            .collect())
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FsError> {
        let entry = self.resolve_path(path)?;
        if entry.is_dir {
            return Err(FsError::IsADirectory);
        }
        let mut out = Vec::with_capacity(entry.size as usize);
        for ext in &entry.extents {
            let part = self.read_extent_bytes(ext.lba as u64, 0, ext.len as usize)?;
            out.extend_from_slice(&part);
        }
        Ok(out)
    }

    fn write_file(&mut self, _path: &str, _data: &[u8]) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }

    fn append_file(&mut self, _path: &str, _data: &[u8]) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }

    fn create_dir(&mut self, _path: &str) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }

    fn remove(&mut self, _path: &str) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }

    fn rename(&mut self, _from: &str, _to: &str) -> Result<(), FsError> {
        Err(FsError::ReadOnly)
    }

    fn stat(&mut self, path: &str) -> Result<DirEntry, FsError> {
        let entry = self.resolve_path(path)?;
        let _ = entry.has_rock_ridge_name;
        Ok(DirEntry {
            name: entry.name,
            is_dir: entry.is_dir,
            size: if entry.is_dir { 0 } else { entry.size },
            modified_ts: entry.modified_ts,
        })
    }

    fn fs_stats(&mut self) -> Result<FsStats, FsError> {
        let total = (self.volume_blocks as u64).saturating_mul(self.logical_block_size as u64);
        Ok(FsStats {
            fs_type: String::from("iso9660"),
            label: self.volume_label.clone(),
            total_bytes: total,
            used_bytes: total,
            free_bytes: 0,
        })
    }

    fn sync(&mut self) -> Result<(), FsError> {
        Ok(())
    }
}
