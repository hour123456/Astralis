//! In-memory filesystem (`MemFs`) for `/tmp`, Live mode overlay, `/dev`, and `/proc`
//! dynamic providers, plus a RAM-backed [`MemoryBlockDevice`].

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec;
use alloc::vec::Vec;

use astralis_abi::{BlockDevice, HalError, StorageBus, StorageDeviceInfo};

use crate::vfs::{
    normalize_path, path_components, split_parent_name, validate_entry_name, DirEntry, FileSystem,
    FsError, FsStats,
};

/// Dynamic read callback for virtual files in `/proc` and `/dev`.
pub type DynamicReader = Box<dyn Fn() -> Result<Vec<u8>, FsError> + Send>;

/// Dynamic write callback for virtual device/control files in `/dev` and `/proc`.
pub type DynamicWriter = Box<dyn Fn(&[u8]) -> Result<(), FsError> + Send>;

enum MemNode {
    File {
        data: Vec<u8>,
        modified_ts: u64,
    },
    DynamicFile {
        reader: DynamicReader,
        writer: Option<DynamicWriter>,
        modified_ts: u64,
    },
    Dir {
        children: BTreeMap<String, MemNode>,
        modified_ts: u64,
    },
}

impl MemNode {
    fn new_dir(ts: u64) -> Self {
        Self::Dir {
            children: BTreeMap::new(),
            modified_ts: ts,
        }
    }

    fn is_dir(&self) -> bool {
        matches!(self, Self::Dir { .. })
    }

    fn byte_usage(&self) -> u64 {
        match self {
            Self::File { data, .. } => data.len() as u64,
            Self::DynamicFile { .. } => 0,
            Self::Dir { children, .. } => children.values().map(Self::byte_usage).sum(),
        }
    }

    fn to_dir_entry(&self, name: String) -> DirEntry {
        match self {
            Self::File { data, modified_ts } => DirEntry {
                name,
                is_dir: false,
                size: data.len() as u64,
                modified_ts: *modified_ts,
            },
            Self::DynamicFile {
                reader,
                modified_ts,
                ..
            } => {
                let size = reader().map(|v| v.len() as u64).unwrap_or(0);
                DirEntry {
                    name,
                    is_dir: false,
                    size,
                    modified_ts: *modified_ts,
                }
            }
            Self::Dir { modified_ts, .. } => DirEntry {
                name,
                is_dir: true,
                size: 0,
                modified_ts: *modified_ts,
            },
        }
    }
}

/// Hierarchical in-memory filesystem supporting regular files, nested directories,
/// optional capacity quotas, and dynamic `/proc` / `/dev` provider nodes.
pub struct MemFs {
    fs_type: String,
    label: String,
    root: MemNode,
    capacity_bytes: u64,
    read_only: bool,
    clock_tick: u64,
}

impl Default for MemFs {
    fn default() -> Self {
        Self::new("tmp")
    }
}

impl MemFs {
    /// Creates a writable `memfs` with a 64 MiB default quota.
    pub fn new(label: impl Into<String>) -> Self {
        Self::with_options("memfs", label, 64 * 1024 * 1024, false)
    }

    /// Creates a `MemFs` with custom filesystem type (e.g. `"procfs"`, `"devfs"`),
    /// label, capacity quota in bytes, and read-only flag.
    pub fn with_options(
        fs_type: impl Into<String>,
        label: impl Into<String>,
        capacity_bytes: u64,
        read_only: bool,
    ) -> Self {
        Self {
            fs_type: fs_type.into(),
            label: label.into(),
            root: MemNode::new_dir(0),
            capacity_bytes,
            read_only,
            clock_tick: 1,
        }
    }

    /// Creates a `/proc`-style virtual filesystem preconfigured as `"procfs"`.
    pub fn new_procfs() -> Self {
        Self::with_options("procfs", "proc", 0, false)
    }

    /// Creates a `/dev`-style virtual filesystem preconfigured with `/null` and `/zero`.
    pub fn new_devfs() -> Self {
        let mut fs = Self::with_options("devfs", "dev", 0, false);
        let _ = fs.register_dynamic_rw_file(
            "/null",
            Box::new(|| Ok(Vec::new())),
            Box::new(|_| Ok(())),
        );
        let _ = fs.register_dynamic_file("/zero", Box::new(|| Ok(vec![0u8; 4096])));
        fs
    }

    fn next_ts(&mut self) -> u64 {
        let ts = self.clock_tick;
        self.clock_tick = self.clock_tick.saturating_add(1);
        ts
    }

    /// Registers a read-only dynamic virtual file at `path` (automatically creating parent dirs).
    pub fn register_dynamic_file(
        &mut self,
        path: &str,
        reader: DynamicReader,
    ) -> Result<(), FsError> {
        self.register_dynamic_node(path, reader, None)
    }

    /// Registers a read/write dynamic virtual file at `path` (automatically creating parent dirs).
    pub fn register_dynamic_rw_file(
        &mut self,
        path: &str,
        reader: DynamicReader,
        writer: DynamicWriter,
    ) -> Result<(), FsError> {
        self.register_dynamic_node(path, reader, Some(writer))
    }

    fn register_dynamic_node(
        &mut self,
        path: &str,
        reader: DynamicReader,
        writer: Option<DynamicWriter>,
    ) -> Result<(), FsError> {
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;
        self.ensure_dir_internal(&parent_path)?;
        let ts = self.next_ts();
        let parent = self.lookup_mut(&parent_path)?;
        match parent {
            MemNode::Dir {
                children,
                modified_ts,
            } => {
                children.insert(
                    name,
                    MemNode::DynamicFile {
                        reader,
                        writer,
                        modified_ts: ts,
                    },
                );
                *modified_ts = ts;
                Ok(())
            }
            _ => Err(FsError::NotADirectory),
        }
    }

    fn ensure_dir_internal(&mut self, path: &str) -> Result<(), FsError> {
        let comps = path_components(path)?;
        let ts = self.next_ts();
        let mut cur = &mut self.root;
        for comp in comps {
            validate_entry_name(&comp)?;
            match cur {
                MemNode::Dir { children, .. } => {
                    cur = children
                        .entry(comp)
                        .or_insert_with(|| MemNode::new_dir(ts));
                    if !cur.is_dir() {
                        return Err(FsError::NotADirectory);
                    }
                }
                _ => return Err(FsError::NotADirectory),
            }
        }
        Ok(())
    }

    fn lookup(&self, path: &str) -> Result<&MemNode, FsError> {
        let comps = path_components(path)?;
        let mut cur = &self.root;
        for comp in comps {
            match cur {
                MemNode::Dir { children, .. } => {
                    cur = children.get(&comp).ok_or(FsError::NotFound)?;
                }
                _ => return Err(FsError::NotADirectory),
            }
        }
        Ok(cur)
    }

    fn lookup_mut(&mut self, path: &str) -> Result<&mut MemNode, FsError> {
        let comps = path_components(path)?;
        let mut cur = &mut self.root;
        for comp in comps {
            match cur {
                MemNode::Dir { children, .. } => {
                    cur = children.get_mut(&comp).ok_or(FsError::NotFound)?;
                }
                _ => return Err(FsError::NotADirectory),
            }
        }
        Ok(cur)
    }
}

impl FileSystem for MemFs {
    fn read_dir(&mut self, path: &str) -> Result<Vec<DirEntry>, FsError> {
        let node = self.lookup(path)?;
        match node {
            MemNode::Dir { children, .. } => {
                let mut out = Vec::with_capacity(children.len());
                for (name, child) in children {
                    out.push(child.to_dir_entry(name.clone()));
                }
                Ok(out)
            }
            _ => Err(FsError::NotADirectory),
        }
    }

    fn read_file(&mut self, path: &str) -> Result<Vec<u8>, FsError> {
        let node = self.lookup(path)?;
        match node {
            MemNode::File { data, .. } => Ok(data.clone()),
            MemNode::DynamicFile { reader, .. } => reader(),
            MemNode::Dir { .. } => Err(FsError::IsADirectory),
        }
    }

    fn write_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        if self.read_only {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;

        // Check quota before mutating regular files.
        let used_total = self.root.byte_usage();
        let existing_len = match self.lookup(path) {
            Ok(MemNode::Dir { .. }) => return Err(FsError::IsADirectory),
            Ok(MemNode::DynamicFile { writer, .. }) => {
                return match writer {
                    Some(w) => w(data),
                    None => Err(FsError::ReadOnly),
                };
            }
            Ok(MemNode::File { data: old, .. }) => old.len() as u64,
            Err(FsError::NotFound) => 0,
            Err(err) => return Err(err),
        };

        let new_total = used_total
            .saturating_sub(existing_len)
            .saturating_add(data.len() as u64);
        if self.capacity_bytes > 0 && new_total > self.capacity_bytes {
            return Err(FsError::NoSpace);
        }

        let ts = self.next_ts();
        let parent = self.lookup_mut(&parent_path)?;
        match parent {
            MemNode::Dir {
                children,
                modified_ts,
            } => {
                children.insert(
                    name,
                    MemNode::File {
                        data: data.to_vec(),
                        modified_ts: ts,
                    },
                );
                *modified_ts = ts;
                Ok(())
            }
            _ => Err(FsError::NotADirectory),
        }
    }

    fn append_file(&mut self, path: &str, data: &[u8]) -> Result<(), FsError> {
        if self.read_only {
            return Err(FsError::ReadOnly);
        }
        match self.lookup(path) {
            Ok(MemNode::File { .. }) => {
                let used_total = self.root.byte_usage();
                if self.capacity_bytes > 0
                    && used_total.saturating_add(data.len() as u64) > self.capacity_bytes
                {
                    return Err(FsError::NoSpace);
                }
                let ts = self.next_ts();
                if let MemNode::File {
                    data: buf,
                    modified_ts,
                } = self.lookup_mut(path)?
                {
                    buf.extend_from_slice(data);
                    *modified_ts = ts;
                }
                Ok(())
            }
            Ok(MemNode::DynamicFile { .. }) => self.write_file(path, data),
            Ok(MemNode::Dir { .. }) => Err(FsError::IsADirectory),
            Err(FsError::NotFound) => self.write_file(path, data),
            Err(err) => Err(err),
        }
    }

    fn create_dir(&mut self, path: &str) -> Result<(), FsError> {
        if self.read_only {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        validate_entry_name(&name)?;
        let ts = self.next_ts();
        let parent = self.lookup_mut(&parent_path)?;
        match parent {
            MemNode::Dir {
                children,
                modified_ts,
            } => {
                if children.contains_key(&name) {
                    return Err(FsError::AlreadyExists);
                }
                children.insert(name, MemNode::new_dir(ts));
                *modified_ts = ts;
                Ok(())
            }
            _ => Err(FsError::NotADirectory),
        }
    }

    fn remove(&mut self, path: &str) -> Result<(), FsError> {
        if self.read_only {
            return Err(FsError::ReadOnly);
        }
        let (parent_path, name) = split_parent_name(path)?;
        let ts = self.next_ts();
        let parent = self.lookup_mut(&parent_path)?;
        match parent {
            MemNode::Dir {
                children,
                modified_ts,
            } => {
                match children.get(&name) {
                    None => return Err(FsError::NotFound),
                    Some(MemNode::Dir { children: sub, .. }) if !sub.is_empty() => {
                        return Err(FsError::DirectoryNotEmpty);
                    }
                    _ => {}
                }
                children.remove(&name);
                *modified_ts = ts;
                Ok(())
            }
            _ => Err(FsError::NotADirectory),
        }
    }

    fn rename(&mut self, from: &str, to: &str) -> Result<(), FsError> {
        if self.read_only {
            return Err(FsError::ReadOnly);
        }
        let norm_from = normalize_path(from)?;
        let norm_to = normalize_path(to)?;
        if norm_from == "/" || norm_to == "/" {
            return Err(FsError::InvalidPath);
        }
        if norm_from == norm_to {
            let _ = self.lookup(&norm_from)?;
            return Ok(());
        }
        // Prevent moving a directory inside itself.
        if let Some(rest) = norm_to.strip_prefix(&norm_from) {
            if rest.starts_with('/') {
                return Err(FsError::InvalidPath);
            }
        }

        let (src_parent_path, src_name) = split_parent_name(&norm_from)?;
        let (dst_parent_path, dst_name) = split_parent_name(&norm_to)?;
        validate_entry_name(&dst_name)?;

        // Validate source and destination before mutating.
        let src_is_dir = self.lookup(&norm_from)?.is_dir();
        if !self.lookup(&dst_parent_path)?.is_dir() {
            return Err(FsError::NotADirectory);
        }
        match self.lookup(&norm_to) {
            Ok(MemNode::Dir { children, .. }) => {
                if !src_is_dir {
                    return Err(FsError::IsADirectory);
                }
                if !children.is_empty() {
                    return Err(FsError::DirectoryNotEmpty);
                }
            }
            Ok(_) => {
                if src_is_dir {
                    return Err(FsError::NotADirectory);
                }
            }
            Err(FsError::NotFound) => {}
            Err(err) => return Err(err),
        }

        let ts = self.next_ts();
        let node = match self.lookup_mut(&src_parent_path)? {
            MemNode::Dir {
                children,
                modified_ts,
            } => {
                *modified_ts = ts;
                children.remove(&src_name).ok_or(FsError::NotFound)?
            }
            _ => return Err(FsError::NotADirectory),
        };

        match self.lookup_mut(&dst_parent_path)? {
            MemNode::Dir {
                children,
                modified_ts,
            } => {
                children.insert(dst_name, node);
                *modified_ts = ts;
                Ok(())
            }
            _ => Err(FsError::NotADirectory),
        }
    }

    fn stat(&mut self, path: &str) -> Result<DirEntry, FsError> {
        let norm = normalize_path(path)?;
        let node = self.lookup(&norm)?;
        let name = if norm == "/" {
            String::from("/")
        } else {
            split_parent_name(&norm)?.1
        };
        Ok(node.to_dir_entry(name))
    }

    fn fs_stats(&mut self) -> Result<FsStats, FsError> {
        let used_bytes = self.root.byte_usage();
        let total_bytes = if self.capacity_bytes == 0 {
            used_bytes
        } else {
            self.capacity_bytes
        };
        let free_bytes = total_bytes.saturating_sub(used_bytes);
        Ok(FsStats {
            fs_type: self.fs_type.clone(),
            label: self.label.clone(),
            total_bytes,
            used_bytes,
            free_bytes,
        })
    }

    fn sync(&mut self) -> Result<(), FsError> {
        Ok(())
    }
}

/// Pure `no_std` RAM-backed [`BlockDevice`] useful for RAM disks, initrd images,
/// installer staging, and filesystem unit testing.
#[derive(Debug, Clone)]
pub struct MemoryBlockDevice {
    data: Vec<u8>,
    sector_size: usize,
    read_only: bool,
    name: String,
}

impl MemoryBlockDevice {
    /// Creates a zero-filled RAM block device with `sector_count` sectors of `sector_size` bytes.
    pub fn new(sector_count: u64, sector_size: usize) -> Self {
        assert!(sector_size > 0, "sector_size must be non-zero");
        let total_bytes = (sector_count as usize)
            .checked_mul(sector_size)
            .expect("MemoryBlockDevice size overflow");
        Self {
            data: vec![0u8; total_bytes],
            sector_size,
            read_only: false,
            name: "ramdisk0".to_string(),
        }
    }

    /// Wraps an existing byte buffer as a RAM block device, zero-padding up to a sector boundary.
    pub fn from_bytes(mut data: Vec<u8>, sector_size: usize) -> Self {
        assert!(sector_size > 0, "sector_size must be non-zero");
        let rem = data.len() % sector_size;
        if rem != 0 {
            data.resize(data.len() + (sector_size - rem), 0);
        }
        Self {
            data,
            sector_size,
            read_only: false,
            name: "ramdisk0".to_string(),
        }
    }

    pub fn with_read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    pub fn set_read_only(&mut self, read_only: bool) {
        self.read_only = read_only;
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.data
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        &mut self.data
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.data
    }
}

impl BlockDevice for MemoryBlockDevice {
    fn info(&self) -> StorageDeviceInfo {
        StorageDeviceInfo {
            id: 0,
            name: self.name.clone(),
            model: "Astralis RAM Block Device".to_string(),
            serial: "RAM-0000".to_string(),
            bus: StorageBus::RamDisk,
            sector_size: self.sector_size as u32,
            total_sectors: self.sector_count(),
            read_only: self.read_only,
            removable: false,
            is_ssd: true,
            link_speed: "RAM".to_string(),
        }
    }

    fn sector_size(&self) -> usize {
        self.sector_size
    }

    fn sector_count(&self) -> u64 {
        (self.data.len() / self.sector_size) as u64
    }

    fn read_sectors(&mut self, lba: u64, buf: &mut [u8]) -> Result<(), HalError> {
        if buf.len() % self.sector_size != 0 {
            return Err(HalError::InvalidParam);
        }
        let count = (buf.len() / self.sector_size) as u64;
        let end_lba = lba.checked_add(count).ok_or(HalError::OutOfBounds)?;
        if end_lba > self.sector_count() {
            return Err(HalError::OutOfBounds);
        }
        let start = (lba as usize)
            .checked_mul(self.sector_size)
            .ok_or(HalError::OutOfBounds)?;
        let end = start + buf.len();
        buf.copy_from_slice(&self.data[start..end]);
        Ok(())
    }

    fn write_sectors(&mut self, lba: u64, buf: &[u8]) -> Result<(), HalError> {
        if self.read_only {
            return Err(HalError::ReadOnly);
        }
        if buf.len() % self.sector_size != 0 {
            return Err(HalError::InvalidParam);
        }
        let count = (buf.len() / self.sector_size) as u64;
        let end_lba = lba.checked_add(count).ok_or(HalError::OutOfBounds)?;
        if end_lba > self.sector_count() {
            return Err(HalError::OutOfBounds);
        }
        let start = (lba as usize)
            .checked_mul(self.sector_size)
            .ok_or(HalError::OutOfBounds)?;
        let end = start + buf.len();
        self.data[start..end].copy_from_slice(buf);
        Ok(())
    }

    fn is_read_only(&self) -> bool {
        self.read_only
    }
}
