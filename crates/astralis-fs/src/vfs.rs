//! Astralis Virtual Filesystem (VFS) trait, path normalization, metadata types,
//! and longest-prefix mount table (`/`, `/boot`, `/cdrom`, `/dev`, `/proc`, `/tmp`).

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::fmt;

use astralis_abi::HalError;

/// Conventional Astralis OS VFS mount points.
pub const MOUNT_ROOT: &str = "/";
pub const MOUNT_BOOT: &str = "/boot";
pub const MOUNT_CDROM: &str = "/cdrom";
pub const MOUNT_DEV: &str = "/dev";
pub const MOUNT_PROC: &str = "/proc";
pub const MOUNT_TMP: &str = "/tmp";

/// Unified filesystem error type across VFS and all concrete drivers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FsError {
    NotFound,
    AlreadyExists,
    NotADirectory,
    IsADirectory,
    DirectoryNotEmpty,
    InvalidPath,
    InvalidName,
    NoSpace,
    ReadOnly,
    NotSupported,
    Corrupted(&'static str),
    Io(HalError),
    MountError,
    CrossDevice,
    BufferTooSmall,
    PermissionDenied,
}

impl From<HalError> for FsError {
    fn from(err: HalError) -> Self {
        match err {
            HalError::ReadOnly => Self::ReadOnly,
            other => Self::Io(other),
        }
    }
}

impl fmt::Display for FsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => write!(f, "file or directory not found"),
            Self::AlreadyExists => write!(f, "file or directory already exists"),
            Self::NotADirectory => write!(f, "path component is not a directory"),
            Self::IsADirectory => write!(f, "target is a directory"),
            Self::DirectoryNotEmpty => write!(f, "directory is not empty"),
            Self::InvalidPath => write!(f, "invalid filesystem path"),
            Self::InvalidName => write!(f, "invalid file or directory name"),
            Self::NoSpace => write!(f, "no space left on filesystem"),
            Self::ReadOnly => write!(f, "filesystem is read-only"),
            Self::NotSupported => write!(f, "operation not supported by filesystem"),
            Self::Corrupted(reason) => write!(f, "filesystem corruption detected: {}", reason),
            Self::Io(err) => write!(f, "block I/O error: {}", err),
            Self::MountError => write!(f, "mount or unmount error"),
            Self::CrossDevice => write!(f, "cross-filesystem operation not permitted"),
            Self::BufferTooSmall => write!(f, "buffer too small"),
            Self::PermissionDenied => write!(f, "permission denied"),
        }
    }
}

/// Directory entry and file/directory metadata returned by `read_dir` and `stat`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DirEntry {
    pub name: String,
    pub is_dir: bool,
    pub size: u64,
    pub modified_ts: u64,
}

impl DirEntry {
    pub fn file(name: impl Into<String>, size: u64, modified_ts: u64) -> Self {
        Self {
            name: name.into(),
            is_dir: false,
            size,
            modified_ts,
        }
    }

    pub fn dir(name: impl Into<String>, modified_ts: u64) -> Self {
        Self {
            name: name.into(),
            is_dir: true,
            size: 0,
            modified_ts,
        }
    }
}

/// Filesystem capacity and identity summary.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FsStats {
    pub fs_type: String,
    pub label: String,
    pub total_bytes: u64,
    pub used_bytes: u64,
    pub free_bytes: u64,
}

/// Unified Virtual File System driver contract implemented by AstralisFS, FAT32,
/// ISO-9660, MemFS, and the VFS mount multiplexer itself.
pub trait FileSystem: Send {
    fn read_dir(&mut self, path: &str) -> Result<Vec<DirEntry>, FsError>;
    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FsError>;
    fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError>;
    fn create_dir(&mut self, path: &str) -> Result<(), FsError>;
    fn remove(&mut self, path: &str) -> Result<(), FsError>;
    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError>;
    fn stat(&mut self, path: &str) -> Result<DirEntry, FsError>;
    fn fs_stats(&mut self) -> Result<FsStats, FsError>;
    fn sync(&mut self) -> Result<(), FsError>;

    /// Appends `data` to an existing file (or creates the file if it does not exist).
    fn append_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        let mut buf = match self.read_file(path) {
            Ok(existing) => existing,
            Err(FsError::NotFound) => Vec::new(),
            Err(err) => return Err(err),
        };
        buf.extend_from_slice(data);
        self.write_file(path, &buf)
    }

    /// Recursively creates `path` and any missing parent directories.
    fn create_dir_all(&mut self, path: &str) -> Result<(), FsError> {
        let components = path_components(path)?;
        let mut cur = String::new();
        for comp in components {
            cur.push('/');
            cur.push_str(&comp);
            match self.stat(&cur) {
                Ok(entry) if entry.is_dir => {}
                Ok(_) => return Err(FsError::NotADirectory),
                Err(FsError::NotFound) => self.create_dir(&cur)?,
                Err(err) => return Err(err),
            }
        }
        Ok(())
    }

    /// Returns `true` if `path` exists on this filesystem.
    fn exists(&mut self, path: &str) -> bool {
        self.stat(path).is_ok()
    }

    /// Writes `data` to strictly contiguous storage sectors and returns the
    /// partition-relative starting 512-byte LBA (supported by FAT32 ESP for dual BIOS+UEFI boot).
    fn write_file_contiguous(&mut self, _path: &str, _data: &[u8]) -> Result<u64, FsError> {
        Err(FsError::NotSupported)
    }

    /// Returns the partition-relative starting 512-byte LBA of `path` if supported and allocated.
    fn file_first_lba(&mut self, _path: &str) -> Option<u64> {
        None
    }
}

/// Normalizes a VFS path into a canonical absolute form starting with `/`,
/// resolving `.` and `..`, collapsing repeated `/`, and stripping trailing `/`.
///
/// Rejects embedded NUL bytes (`\0`).
pub fn normalize_path(path: &str) -> Result<String, FsError> {
    if path.as_bytes().contains(&0) {
        return Err(FsError::InvalidPath);
    }

    let mut stack: Vec<&str> = Vec::new();
    for part in path.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                stack.pop();
            }
            comp => stack.push(comp),
        }
    }

    if stack.is_empty() {
        return Ok(String::from("/"));
    }

    let total_len: usize = stack.iter().map(|c| c.len() + 1).sum();
    let mut out = String::with_capacity(total_len);
    for comp in stack {
        out.push('/');
        out.push_str(comp);
    }
    Ok(out)
}

/// Returns the canonical path components of `path` (empty vector for `"/"`).
pub fn path_components(path: &str) -> Result<Vec<String>, FsError> {
    let norm = normalize_path(path)?;
    if norm == "/" {
        return Ok(Vec::new());
    }
    Ok(norm[1..].split('/').map(String::from).collect())
}

/// Splits a non-root path into `(parent_path, final_component)`.
///
/// Returns `Err(FsError::InvalidPath)` for `"/"`.
pub fn split_parent_name(path: &str) -> Result<(String, String), FsError> {
    let norm = normalize_path(path)?;
    if norm == "/" {
        return Err(FsError::InvalidPath);
    }
    match norm.rfind('/') {
        Some(0) => Ok((String::from("/"), norm[1..].to_string())),
        Some(idx) => Ok((norm[..idx].to_string(), norm[idx + 1..].to_string())),
        None => Err(FsError::InvalidPath),
    }
}

/// Validates a single directory entry name (non-empty, no `/`, no `\0`, not `.` or `..`).
pub fn validate_entry_name(name: &str) -> Result<(), FsError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.len() > 255
        || name.as_bytes().iter().any(|&b| b == 0 || b == b'/')
    {
        return Err(FsError::InvalidName);
    }
    Ok(())
}

struct MountEntry {
    mount_point: String,
    fs: Box<dyn FileSystem>,
}

/// Multi-filesystem VFS router using longest-prefix mount resolution.
pub struct Vfs {
    mounts: Vec<MountEntry>,
}

impl Default for Vfs {
    fn default() -> Self {
        Self::new()
    }
}

impl Vfs {
    /// Creates an empty VFS with no mounted filesystems.
    pub fn new() -> Self {
        Self { mounts: Vec::new() }
    }

    /// Mounts `fs` at `mount_point` (normalized). Returns `Err(FsError::AlreadyExists)`
    /// if the exact mount point is already mounted.
    pub fn mount(&mut self, mount_point: &str, fs: Box<dyn FileSystem>) -> Result<(), FsError> {
        let mp = normalize_path(mount_point)?;
        if self.mounts.iter().any(|m| m.mount_point == mp) {
            return Err(FsError::AlreadyExists);
        }
        self.mounts.push(MountEntry { mount_point: mp, fs });
        // Keep longest mount points first for deterministic longest-prefix resolution.
        self.mounts.sort_by(|a, b| {
            b.mount_point
                .len()
                .cmp(&a.mount_point.len())
                .then_with(|| a.mount_point.cmp(&b.mount_point))
        });
        Ok(())
    }

    /// Mounts `fs` at `mount_point`, replacing and returning any previously mounted filesystem.
    pub fn mount_or_replace(
        &mut self,
        mount_point: &str,
        fs: Box<dyn FileSystem>,
    ) -> Result<Option<Box<dyn FileSystem>>, FsError> {
        let mp = normalize_path(mount_point)?;
        let prev = if let Some(idx) = self.mounts.iter().position(|m| m.mount_point == mp) {
            Some(self.mounts.remove(idx).fs)
        } else {
            None
        };
        self.mount(&mp, fs)?;
        Ok(prev)
    }

    /// Unmounts and returns the filesystem mounted at `mount_point`.
    pub fn unmount(&mut self, mount_point: &str) -> Result<Box<dyn FileSystem>, FsError> {
        let mp = normalize_path(mount_point)?;
        if let Some(idx) = self.mounts.iter().position(|m| m.mount_point == mp) {
            let mut entry = self.mounts.remove(idx);
            let _ = entry.fs.sync();
            Ok(entry.fs)
        } else {
            Err(FsError::NotFound)
        }
    }

    /// Lists all active mount points sorted lexicographically.
    pub fn mount_points(&self) -> Vec<String> {
        let mut list: Vec<String> = self.mounts.iter().map(|m| m.mount_point.clone()).collect();
        list.sort();
        list
    }

    /// Collects [`FsStats`] for every active mount point.
    pub fn all_fs_stats(&mut self) -> Vec<(String, Result<FsStats, FsError>)> {
        let mut out = Vec::with_capacity(self.mounts.len());
        for entry in &mut self.mounts {
            out.push((entry.mount_point.clone(), entry.fs.fs_stats()));
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Returns [`FsStats`] for the filesystem servicing `path`.
    pub fn fs_stats_for(&mut self, path: &str) -> Result<FsStats, FsError> {
        let (idx, _) = self.resolve_mount(path)?;
        self.mounts[idx].fs.fs_stats()
    }

    /// Copies a file from `src_path` to `dst_path`, even across different mounted filesystems.
    pub fn copy_file(&mut self, src_path: &str, dst_path: &str) -> Result<u64, FsError> {
        let data = self.read_file(src_path)?;
        let len = data.len() as u64;
        self.write_file(dst_path, &data)?;
        Ok(len)
    }

    /// Resolves `path` to `(mount_index, relative_path_within_mount)`.
    fn resolve_mount(&self, path: &str) -> Result<(usize, String), FsError> {
        let norm = normalize_path(path)?;
        for (idx, entry) in self.mounts.iter().enumerate() {
            let mp = entry.mount_point.as_str();
            if mp == "/" {
                return Ok((idx, norm));
            }
            if norm == mp {
                return Ok((idx, String::from("/")));
            }
            if let Some(rest) = norm.strip_prefix(mp) {
                if rest.starts_with('/') {
                    return Ok((idx, rest.to_string()));
                }
            }
        }
        Err(FsError::NotFound)
    }

    /// Finds direct child mount-point names under normalized directory `dir_norm`.
    fn direct_child_mounts(&self, dir_norm: &str) -> Vec<String> {
        let mut names = Vec::new();
        for entry in &self.mounts {
            let mp = entry.mount_point.as_str();
            if mp == "/" || mp == dir_norm {
                continue;
            }
            let remainder = if dir_norm == "/" {
                mp.strip_prefix('/')
            } else {
                mp.strip_prefix(dir_norm).and_then(|s| s.strip_prefix('/'))
            };
            if let Some(rem) = remainder {
                if !rem.is_empty() && !rem.contains('/') {
                    names.push(rem.to_string());
                }
            }
        }
        names
    }
}

impl FileSystem for Vfs {
    fn read_dir(&mut self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let norm = normalize_path(path)?;
        let (idx, rel) = self.resolve_mount(&norm)?;
        let mut entries = self.mounts[idx].fs.read_dir(&rel)?;

        // Merge any child mount points so `read_dir("/")` shows `/boot`, `/cdrom`, `/tmp`, etc.
        let child_mounts = self.direct_child_mounts(&norm);
        if !child_mounts.is_empty() {
            let mut by_name: BTreeMap<String, DirEntry> = BTreeMap::new();
            for e in entries.drain(..) {
                by_name.insert(e.name.clone(), e);
            }
            for mp_name in child_mounts {
                by_name
                    .entry(mp_name.clone())
                    .or_insert_with(|| DirEntry::dir(mp_name, 0));
            }
            entries = by_name.into_values().collect();
        }
        Ok(entries)
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FsError> {
        let (idx, rel) = self.resolve_mount(path)?;
        self.mounts[idx].fs.read_file(&rel)
    }

    fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        let (idx, rel) = self.resolve_mount(path)?;
        self.mounts[idx].fs.write_file(&rel, data)
    }

    fn append_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        let (idx, rel) = self.resolve_mount(path)?;
        self.mounts[idx].fs.append_file(&rel, data)
    }

    fn create_dir(&mut self, path: &str) -> Result<(), FsError> {
        let (idx, rel) = self.resolve_mount(path)?;
        self.mounts[idx].fs.create_dir(&rel)
    }

    fn remove(&mut self, path: &str) -> Result<(), FsError> {
        let norm = normalize_path(path)?;
        if self.mounts.iter().any(|m| m.mount_point == norm) {
            return Err(FsError::PermissionDenied);
        }
        let (idx, rel) = self.resolve_mount(&norm)?;
        self.mounts[idx].fs.remove(&rel)
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        let (idx_from, rel_from) = self.resolve_mount(from)?;
        let (idx_to, rel_to) = self.resolve_mount(to)?;
        if idx_from != idx_to {
            return Err(FsError::CrossDevice);
        }
        self.mounts[idx_from].fs.rename(&rel_from, &rel_to)
    }

    fn stat(&mut self, path: &str) -> Result<DirEntry, FsError> {
        let norm = normalize_path(path)?;
        let (idx, rel) = self.resolve_mount(&norm)?;
        let mut entry = self.mounts[idx].fs.stat(&rel)?;
        if rel == "/" && norm != "/" {
            if let Ok((_, name)) = split_parent_name(&norm) {
                entry.name = name;
            }
        }
        Ok(entry)
    }

    fn fs_stats(&mut self) -> Result<FsStats, FsError> {
        let (idx, _) = self.resolve_mount("/")?;
        self.mounts[idx].fs.fs_stats()
    }

    fn sync(&mut self) -> Result<(), FsError> {
        let mut first_err = None;
        for entry in &mut self.mounts {
            if let Err(err) = entry.fs.sync() {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
        }
        match first_err {
            Some(err) => Err(err),
            None => Ok(()),
        }
    }

    fn write_file_contiguous(&mut self, path: &str, data: &[u8]) -> Result<u64, FsError> {
        let (idx, rel) = self.resolve_mount(path)?;
        self.mounts[idx].fs.write_file_contiguous(&rel, data)
    }

    fn file_first_lba(&mut self, path: &str) -> Option<u64> {
        let (idx, rel) = self.resolve_mount(path).ok()?;
        self.mounts[idx].fs.file_first_lba(&rel)
    }
}
