//! Alignment-safe `ASTRINIT` v1 binary archive format for Astralis OS `INITRD.IMG`.
//!
//! Designed so `astralis-kernel` and `aero-installer` can parse files directly from the
//! bootloader-supplied physical memory slice `BootInfo.initrd_phys .. initrd_phys + initrd_len`
//! with zero heap copies and guaranteed 8-byte payload alignment.
//!
//! # On-Disk Binary Layout (Little-Endian)
//!
//! ## 1. Archive Header (`16 bytes`, offset `0x00..0x10`)
//!
//! | Offset | Size | Type     | Field        | Value / Notes                              |
//! |--------|------|----------|--------------|--------------------------------------------|
//! | `0x00` | 8    | `[u8;8]` | `magic`      | `*b"ASTRINIT"` (`41 53 54 52 49 4E 49 54`) |
//! | `0x08` | 4    | `u32`    | `version`    | `1` (little-endian)                        |
//! | `0x0C` | 4    | `u32`    | `file_count` | Number of entries in the entry table       |
//!
//! ## 2. Entry Table (`file_count * 80 bytes`, starting at offset `0x10`)
//!
//! Each entry is exactly **80 bytes (`0x50`)**:
//!
//! | Rel Offset | Size | Type      | Field    | Value / Notes                                            |
//! |------------|------|-----------|----------|----------------------------------------------------------|
//! | `+0x00`    | 64   | `[u8;64]` | `name`   | UTF-8 relative path without leading `/`, zero-padded     |
//! | `+0x40`    | 8    | `u64`     | `offset` | Byte offset from start of archive (`offset % 8 == 0`)    |
//! | `+0x48`    | 8    | `u64`     | `size`   | Exact byte length of payload (`offset + size <= len`)    |
//!
//! Canonical live/installer entry paths:
//! - `"astralis_font.afnt"`
//! - `"payload/BOOTX64.EFI"`
//! - `"payload/mbr.bin"`
//! - `"payload/bios_stage.bin"`
//! - `"payload/update_v1.0.1.aupd"`
//! - `"etc/os-release"`
//! - `"etc/version.txt"`
//!
//! ## 3. File Payload Area (starting at `16 + file_count * 80`)
//!
//! Because `16 % 8 == 0` and `80 % 8 == 0`, the payload region begins on an 8-byte boundary.
//! Every file payload starts at an 8-byte aligned `offset` and is followed by `0..7` zero
//! padding bytes so the next file and total archive size are multiples of 8 bytes.

use std::fmt;
use std::fs;
use std::path::Path;

/// 8-byte ASCII magic signature at byte offset `0x00` of every `INITRD.IMG`.
pub const INITRD_MAGIC: [u8; 8] = *b"ASTRINIT";

/// Current `ASTRINIT` binary archive format version.
pub const INITRD_VERSION: u32 = 1;

/// Exact byte length of the `ASTRINIT` header (`magic` + `version` + `file_count`).
pub const INITRD_HEADER_SIZE: usize = 16;

/// Exact byte length of a single entry table record (`name[64]` + `offset: u64` + `size: u64`).
pub const INITRD_ENTRY_SIZE: usize = 80;

/// Maximum UTF-8 byte length of an entry path stored in `name: [u8; 64]`.
pub const INITRD_MAX_NAME_LEN: usize = 64;

/// Mandatory byte alignment for every file payload offset and the total archive length.
pub const INITRD_DATA_ALIGN: usize = 8;

/// Errors produced while constructing or parsing an `ASTRINIT` archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InitrdError {
    EmptyName,
    NameTooLong { name: String, len: usize },
    InvalidName(String),
    DuplicateName(String),
    TooManyFiles,
    Truncated,
    InvalidMagic,
    UnsupportedVersion(u32),
    InvalidUtf8Name(usize),
    UnalignedOffset { name: String, offset: u64 },
    OutOfBounds { name: String, offset: u64, size: u64 },
    Io(String),
}

impl fmt::Display for InitrdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyName => write!(f, "initrd entry name cannot be empty"),
            Self::NameTooLong { name, len } => write!(
                f,
                "initrd entry name '{name}' is {len} bytes (max {INITRD_MAX_NAME_LEN})"
            ),
            Self::InvalidName(name) => write!(f, "invalid initrd entry path '{name}'"),
            Self::DuplicateName(name) => write!(f, "duplicate initrd entry name '{name}'"),
            Self::TooManyFiles => write!(f, "initrd file count exceeds u32::MAX"),
            Self::Truncated => write!(f, "truncated ASTRINIT archive"),
            Self::InvalidMagic => write!(f, "invalid ASTRINIT magic bytes"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported ASTRINIT version {v}"),
            Self::InvalidUtf8Name(idx) => {
                write!(f, "initrd entry {idx} contains invalid UTF-8 name bytes")
            }
            Self::UnalignedOffset { name, offset } => write!(
                f,
                "initrd entry '{name}' offset {offset:#x} is not {INITRD_DATA_ALIGN}-byte aligned"
            ),
            Self::OutOfBounds { name, offset, size } => write!(
                f,
                "initrd entry '{name}' range {offset:#x}..+{size} exceeds archive bounds or overlaps header"
            ),
            Self::Io(msg) => write!(f, "initrd I/O error: {msg}"),
        }
    }
}

impl std::error::Error for InitrdError {}

/// Metadata record parsed from an `ASTRINIT` entry table slot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InitrdEntryMeta {
    pub name: String,
    pub offset: u64,
    pub size: u64,
}

#[derive(Debug, Clone)]
struct PendingEntry {
    name: String,
    data: Vec<u8>,
}

/// Validates and canonicalizes an `ASTRINIT` relative path (strips optional leading `/`).
fn normalize_entry_name(raw: &str) -> Result<String, InitrdError> {
    let trimmed = raw.strip_prefix('/').unwrap_or(raw);
    if trimmed.is_empty() {
        return Err(InitrdError::EmptyName);
    }
    if trimmed.len() > INITRD_MAX_NAME_LEN {
        return Err(InitrdError::NameTooLong {
            name: trimmed.to_string(),
            len: trimmed.len(),
        });
    }
    if trimmed.as_bytes().contains(&0)
        || trimmed.contains('\\')
        || trimmed.starts_with('/')
        || trimmed.ends_with('/')
    {
        return Err(InitrdError::InvalidName(raw.to_string()));
    }
    for comp in trimmed.split('/') {
        if comp.is_empty() || comp == "." || comp == ".." {
            return Err(InitrdError::InvalidName(raw.to_string()));
        }
    }
    Ok(trimmed.to_string())
}

#[inline]
const fn align_up(val: usize, align: usize) -> usize {
    (val + (align - 1)) & !(align - 1)
}

/// Builder for constructing alignment-safe `ASTRINIT` v1 `INITRD.IMG` archives.
#[derive(Debug, Default, Clone)]
pub struct InitrdBuilder {
    entries: Vec<PendingEntry>,
}

impl InitrdBuilder {
    /// Creates an empty `InitrdBuilder`.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }

    /// Returns the number of queued entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries have been added yet.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Adds an in-memory file payload under relative path `name`.
    pub fn add_file(
        &mut self,
        name: impl AsRef<str>,
        data: impl Into<Vec<u8>>,
    ) -> Result<&mut Self, InitrdError> {
        let canonical = normalize_entry_name(name.as_ref())?;
        if self.entries.iter().any(|e| e.name == canonical) {
            return Err(InitrdError::DuplicateName(canonical));
        }
        self.entries.push(PendingEntry {
            name: canonical,
            data: data.into(),
        });
        Ok(self)
    }

    /// Reads a file from disk at `path` and adds it to the archive under `name`.
    pub fn add_file_from_path(
        &mut self,
        name: impl AsRef<str>,
        path: impl AsRef<Path>,
    ) -> Result<&mut Self, InitrdError> {
        let p = path.as_ref();
        let data = fs::read(p)
            .map_err(|e| InitrdError::Io(format!("failed to read '{}': {e}", p.display())))?;
        self.add_file(name, data)
    }

    /// Serializes all added entries into an 8-byte aligned `ASTRINIT` v1 byte vector.
    pub fn build(&self) -> Result<Vec<u8>, InitrdError> {
        let file_count = u32::try_from(self.entries.len()).map_err(|_| InitrdError::TooManyFiles)?;
        let table_size = self
            .entries
            .len()
            .checked_mul(INITRD_ENTRY_SIZE)
            .ok_or(InitrdError::TooManyFiles)?;
        let data_start = INITRD_HEADER_SIZE
            .checked_add(table_size)
            .ok_or(InitrdError::TooManyFiles)?;
        debug_assert_eq!(data_start % INITRD_DATA_ALIGN, 0);

        // Pre-compute 8-byte aligned offsets and total archive length.
        let mut offsets = Vec::with_capacity(self.entries.len());
        let mut cursor = data_start;
        for entry in &self.entries {
            cursor = align_up(cursor, INITRD_DATA_ALIGN);
            offsets.push(cursor);
            cursor = cursor
                .checked_add(entry.data.len())
                .ok_or(InitrdError::TooManyFiles)?;
            cursor = align_up(cursor, INITRD_DATA_ALIGN);
        }
        let total_len = cursor;

        let mut out = Vec::with_capacity(total_len);

        // 16-byte header: magic[8] + version(u32 LE) + file_count(u32 LE)
        out.extend_from_slice(&INITRD_MAGIC);
        out.extend_from_slice(&INITRD_VERSION.to_le_bytes());
        out.extend_from_slice(&file_count.to_le_bytes());
        debug_assert_eq!(out.len(), INITRD_HEADER_SIZE);

        // Entry table: file_count * 80 bytes
        for (entry, &offset) in self.entries.iter().zip(offsets.iter()) {
            let mut name_buf = [0u8; INITRD_MAX_NAME_LEN];
            let name_bytes = entry.name.as_bytes();
            name_buf[..name_bytes.len()].copy_from_slice(name_bytes);

            out.extend_from_slice(&name_buf);
            out.extend_from_slice(&(offset as u64).to_le_bytes());
            out.extend_from_slice(&(entry.data.len() as u64).to_le_bytes());
        }
        debug_assert_eq!(out.len(), data_start);

        // 8-byte aligned payloads
        for (entry, &offset) in self.entries.iter().zip(offsets.iter()) {
            debug_assert_eq!(out.len(), offset);
            out.extend_from_slice(&entry.data);
            let padded_end = align_up(out.len(), INITRD_DATA_ALIGN);
            out.resize(padded_end, 0);
        }
        debug_assert_eq!(out.len(), total_len);
        debug_assert_eq!(out.len() % INITRD_DATA_ALIGN, 0);

        Ok(out)
    }
}

/// Zero-copy reader for parsing and validating `ASTRINIT` v1 archives.
#[derive(Debug, Clone)]
pub struct InitrdReader<'a> {
    data: &'a [u8],
    version: u32,
    entries: Vec<InitrdEntryMeta>,
}

impl<'a> InitrdReader<'a> {
    /// Parses and strictly validates an `ASTRINIT` v1 archive buffer.
    pub fn parse(data: &'a [u8]) -> Result<Self, InitrdError> {
        if data.len() < INITRD_HEADER_SIZE {
            return Err(InitrdError::Truncated);
        }
        if data[0..8] != INITRD_MAGIC {
            return Err(InitrdError::InvalidMagic);
        }
        let version = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
        if version != INITRD_VERSION {
            return Err(InitrdError::UnsupportedVersion(version));
        }
        let file_count = u32::from_le_bytes([data[12], data[13], data[14], data[15]]) as usize;

        let table_bytes = file_count
            .checked_mul(INITRD_ENTRY_SIZE)
            .ok_or(InitrdError::Truncated)?;
        let table_end = INITRD_HEADER_SIZE
            .checked_add(table_bytes)
            .ok_or(InitrdError::Truncated)?;
        if table_end > data.len() {
            return Err(InitrdError::Truncated);
        }

        let mut entries = Vec::with_capacity(file_count);
        for idx in 0..file_count {
            let base = INITRD_HEADER_SIZE + idx * INITRD_ENTRY_SIZE;
            let raw_name = &data[base..base + INITRD_MAX_NAME_LEN];
            let nul_pos = raw_name
                .iter()
                .position(|&b| b == 0)
                .unwrap_or(INITRD_MAX_NAME_LEN);
            // Trailing bytes after the first NUL must be zero-padded.
            if raw_name[nul_pos..].iter().any(|&b| b != 0) {
                return Err(InitrdError::InvalidUtf8Name(idx));
            }
            let name_str =
                std::str::from_utf8(&raw_name[..nul_pos]).map_err(|_| InitrdError::InvalidUtf8Name(idx))?;
            if name_str.is_empty() {
                return Err(InitrdError::EmptyName);
            }

            let offset = u64::from_le_bytes(
                data[base + 64..base + 72]
                    .try_into()
                    .expect("8-byte offset slice"),
            );
            let size = u64::from_le_bytes(
                data[base + 72..base + 80]
                    .try_into()
                    .expect("8-byte size slice"),
            );

            if (offset as usize) % INITRD_DATA_ALIGN != 0 {
                return Err(InitrdError::UnalignedOffset {
                    name: name_str.to_string(),
                    offset,
                });
            }
            let off_usize = usize::try_from(offset).map_err(|_| InitrdError::OutOfBounds {
                name: name_str.to_string(),
                offset,
                size,
            })?;
            let size_usize = usize::try_from(size).map_err(|_| InitrdError::OutOfBounds {
                name: name_str.to_string(),
                offset,
                size,
            })?;
            let end_usize = off_usize.checked_add(size_usize).ok_or_else(|| {
                InitrdError::OutOfBounds {
                    name: name_str.to_string(),
                    offset,
                    size,
                }
            })?;
            if off_usize < table_end || end_usize > data.len() {
                return Err(InitrdError::OutOfBounds {
                    name: name_str.to_string(),
                    offset,
                    size,
                });
            }

            entries.push(InitrdEntryMeta {
                name: name_str.to_string(),
                offset,
                size,
            });
        }

        Ok(Self {
            data,
            version,
            entries,
        })
    }

    /// Returns the archive format version (`1`).
    pub const fn version(&self) -> u32 {
        self.version
    }

    /// Returns the number of files in the archive.
    pub fn file_count(&self) -> usize {
        self.entries.len()
    }

    /// Returns the parsed metadata table for all entries.
    pub fn entries(&self) -> &[InitrdEntryMeta] {
        &self.entries
    }

    /// Looks up metadata for an entry by relative path (an optional leading `/` is ignored).
    pub fn entry(&self, name: &str) -> Option<&InitrdEntryMeta> {
        let key = name.strip_prefix('/').unwrap_or(name);
        self.entries.iter().find(|e| e.name == key)
    }

    /// Returns the zero-copy byte slice for entry `name`, or `None` if absent.
    pub fn get(&self, name: &str) -> Option<&'a [u8]> {
        let meta = self.entry(name)?;
        let start = meta.offset as usize;
        let end = start + (meta.size as usize);
        Some(&self.data[start..end])
    }

    /// Iterates over `(name, payload_bytes)` pairs in archive order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &'a [u8])> {
        self.entries.iter().map(|e| {
            let start = e.offset as usize;
            let end = start + (e.size as usize);
            (e.name.as_str(), &self.data[start..end])
        })
    }

    /// Returns the underlying raw archive bytes.
    pub const fn raw_bytes(&self) -> &'a [u8] {
        self.data
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn astrinit_header_entry_layout_and_roundtrip_alignment() {
        let mut builder = InitrdBuilder::new();
        builder
            .add_file("astralis_font.afnt", vec![0xA5u8; 1025])
            .unwrap()
            .add_file("payload/BOOTX64.EFI", b"MZ-test-uefi-binary".to_vec())
            .unwrap()
            .add_file("payload/mbr.bin", vec![0x55u8; 512])
            .unwrap()
            .add_file("payload/bios_stage.bin", b"12345678ASTB".to_vec())
            .unwrap()
            .add_file("payload/update_v1.0.1.aupd", b"AUPD-1".to_vec())
            .unwrap()
            .add_file("etc/version.txt", b"1.0.0\n".to_vec())
            .unwrap()
            .add_file("etc/empty", Vec::new())
            .unwrap()
            .add_file("one_byte.bin", vec![0x7F])
            .unwrap();

        let archive = builder.build().expect("archive should build");

        // Verify exact 16-byte header bytes.
        assert_eq!(&archive[0..8], b"ASTRINIT");
        assert_eq!(u32::from_le_bytes(archive[8..12].try_into().unwrap()), 1);
        assert_eq!(u32::from_le_bytes(archive[12..16].try_into().unwrap()), 8);
        assert_eq!(archive.len() % INITRD_DATA_ALIGN, 0);

        // Verify entry 0 exact binary layout at 0x10..0x60 (80 bytes).
        assert_eq!(&archive[16..16 + 18], b"astralis_font.afnt");
        assert!(archive[16 + 18..16 + 64].iter().all(|&b| b == 0));
        let first_offset = u64::from_le_bytes(archive[16 + 64..16 + 72].try_into().unwrap());
        let first_size = u64::from_le_bytes(archive[16 + 72..16 + 80].try_into().unwrap());
        assert_eq!(first_offset, (INITRD_HEADER_SIZE + 8 * INITRD_ENTRY_SIZE) as u64);
        assert_eq!(first_size, 1025);

        // Parse via InitrdReader and verify every payload + 8-byte alignment.
        let reader = InitrdReader::parse(&archive).expect("archive should parse");
        assert_eq!(reader.version(), 1);
        assert_eq!(reader.file_count(), 8);

        for entry in reader.entries() {
            assert_eq!(
                entry.offset % INITRD_DATA_ALIGN as u64,
                0,
                "entry '{}' offset not 8-byte aligned",
                entry.name
            );
            // Verify zero-padding bytes between end of payload and next 8-byte boundary.
            let end = (entry.offset + entry.size) as usize;
            let padded = align_up(end, INITRD_DATA_ALIGN);
            assert!(
                archive[end..padded].iter().all(|&b| b == 0),
                "non-zero padding after '{}'",
                entry.name
            );
        }

        assert_eq!(reader.get("astralis_font.afnt").unwrap(), &vec![0xA5u8; 1025][..]);
        assert_eq!(reader.get("/payload/BOOTX64.EFI").unwrap(), b"MZ-test-uefi-binary");
        assert_eq!(reader.get("payload/mbr.bin").unwrap(), &vec![0x55u8; 512][..]);
        assert_eq!(reader.get("payload/bios_stage.bin").unwrap(), b"12345678ASTB");
        assert_eq!(reader.get("payload/update_v1.0.1.aupd").unwrap(), b"AUPD-1");
        assert_eq!(reader.get("etc/version.txt").unwrap(), b"1.0.0\n");
        assert_eq!(reader.get("etc/empty").unwrap(), b"");
        assert_eq!(reader.get("one_byte.bin").unwrap(), &[0x7F]);
        assert!(reader.get("does/not/exist").is_none());
    }

    #[test]
    fn astrinit_rejects_malformed_and_invalid_inputs() {
        let mut b = InitrdBuilder::new();
        assert_eq!(b.add_file("", vec![]).unwrap_err(), InitrdError::EmptyName);
        assert!(matches!(
            b.add_file("a".repeat(65), vec![]).unwrap_err(),
            InitrdError::NameTooLong { len: 65, .. }
        ));
        assert!(matches!(
            b.add_file("../escape", vec![]).unwrap_err(),
            InitrdError::InvalidName(_)
        ));
        assert!(matches!(
            b.add_file("bad\\slash", vec![]).unwrap_err(),
            InitrdError::InvalidName(_)
        ));
        b.add_file("etc/version.txt", b"1.0.0".to_vec()).unwrap();
        assert_eq!(
            b.add_file("etc/version.txt", b"dup".to_vec()).unwrap_err(),
            InitrdError::DuplicateName("etc/version.txt".to_string())
        );

        let valid = b.build().unwrap();

        // Bad magic
        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        assert_eq!(InitrdReader::parse(&bad_magic).unwrap_err(), InitrdError::InvalidMagic);

        // Unsupported version
        let mut bad_ver = valid.clone();
        bad_ver[8..12].copy_from_slice(&2u32.to_le_bytes());
        assert_eq!(
            InitrdReader::parse(&bad_ver).unwrap_err(),
            InitrdError::UnsupportedVersion(2)
        );

        // Truncated header
        assert_eq!(InitrdReader::parse(&valid[..8]).unwrap_err(), InitrdError::Truncated);

        // Unaligned offset
        let mut unaligned = valid.clone();
        let orig_off = u64::from_le_bytes(unaligned[16 + 64..16 + 72].try_into().unwrap());
        unaligned[16 + 64..16 + 72].copy_from_slice(&(orig_off + 3).to_le_bytes());
        assert!(matches!(
            InitrdReader::parse(&unaligned).unwrap_err(),
            InitrdError::UnalignedOffset { .. }
        ));

        // Out of bounds size
        let mut oob = valid.clone();
        oob[16 + 72..16 + 80].copy_from_slice(&999_999u64.to_le_bytes());
        assert!(matches!(
            InitrdReader::parse(&oob).unwrap_err(),
            InitrdError::OutOfBounds { .. }
        ));
    }
}
