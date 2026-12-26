//! Pure Rust `no_std` ELF64 parser and `PT_LOAD` segment iterator for bootloaders and kernel loaders.

use core::fmt;

/// ELF identification magic bytes (`\x7fELF`).
pub const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];

/// 64-bit ELF class (`EI_CLASS`).
pub const ELFCLASS64: u8 = 2;

/// Little-endian 2's complement data encoding (`EI_DATA`).
pub const ELFDATA2LSB: u8 = 1;

/// Current ELF header version (`EV_CURRENT`).
pub const EV_CURRENT: u8 = 1;

/// Executable ELF file type (`e_type`).
pub const ET_EXEC: u16 = 2;

/// Position-independent / shared object ELF file type (`e_type`).
pub const ET_DYN: u16 = 3;

/// AMD x86-64 architecture (`e_machine`).
pub const EM_X86_64: u16 = 62;

/// Program header type: unused entry.
pub const PT_NULL: u32 = 0;

/// Program header type: loadable segment.
pub const PT_LOAD: u32 = 1;

/// Program header type: dynamic linking info.
pub const PT_DYNAMIC: u32 = 2;

/// Program header type: program interpreter path.
pub const PT_INTERP: u32 = 3;

/// Program header type: auxiliary note.
pub const PT_NOTE: u32 = 4;

/// Program header type: program header table location.
pub const PT_PHDR: u32 = 6;

/// Program header type: thread-local storage template.
pub const PT_TLS: u32 = 7;

/// Segment permission flag: executable.
pub const PF_X: u32 = 0x1;

/// Segment permission flag: writable.
pub const PF_W: u32 = 0x2;

/// Segment permission flag: readable.
pub const PF_R: u32 = 0x4;

/// Size in bytes of an ELF64 file header (`Elf64_Ehdr`).
pub const ELF64_HEADER_SIZE: usize = 64;

/// Minimum size in bytes of an ELF64 program header entry (`Elf64_Phdr`).
pub const ELF64_PHDR_SIZE: usize = 56;

/// Errors returned while parsing or validating an ELF64 image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ElfError {
    TooShort,
    InvalidMagic,
    Not64Bit,
    NotLittleEndian,
    InvalidVersion,
    UnsupportedType(u16),
    UnsupportedMachine(u16),
    InvalidProgramHeaderTable,
    SegmentOutOfBounds,
    FileSizeExceedsMemSize,
}

impl fmt::Display for ElfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "ELF buffer shorter than 64-byte header"),
            Self::InvalidMagic => write!(f, "invalid ELF magic bytes"),
            Self::Not64Bit => write!(f, "ELF image is not 64-bit (ELFCLASS64)"),
            Self::NotLittleEndian => write!(f, "ELF image is not little-endian"),
            Self::InvalidVersion => write!(f, "unsupported ELF version"),
            Self::UnsupportedType(t) => write!(f, "unsupported ELF e_type: {t}"),
            Self::UnsupportedMachine(m) => write!(f, "unsupported ELF e_machine: {m}"),
            Self::InvalidProgramHeaderTable => write!(f, "ELF program header table out of bounds"),
            Self::SegmentOutOfBounds => write!(f, "ELF segment data extends beyond file end"),
            Self::FileSizeExceedsMemSize => write!(f, "ELF segment p_filesz exceeds p_memsz"),
        }
    }
}

/// Decoded ELF64 file header (`Elf64_Ehdr`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elf64Header {
    pub ident: [u8; 16],
    pub e_type: u16,
    pub e_machine: u16,
    pub e_version: u32,
    pub e_entry: u64,
    pub e_phoff: u64,
    pub e_shoff: u64,
    pub e_flags: u32,
    pub e_ehsize: u16,
    pub e_phentsize: u16,
    pub e_phnum: u16,
    pub e_shentsize: u16,
    pub e_shnum: u16,
    pub e_shstrndx: u16,
}

/// Decoded ELF64 program header (`Elf64_Phdr`).
#[repr(C)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elf64ProgramHeader {
    pub p_type: u32,
    pub p_flags: u32,
    pub p_offset: u64,
    pub p_vaddr: u64,
    pub p_paddr: u64,
    pub p_filesz: u64,
    pub p_memsz: u64,
    pub p_align: u64,
}

impl Elf64ProgramHeader {
    pub const fn is_load(&self) -> bool {
        self.p_type == PT_LOAD
    }

    pub const fn is_readable(&self) -> bool {
        (self.p_flags & PF_R) != 0
    }

    pub const fn is_writable(&self) -> bool {
        (self.p_flags & PF_W) != 0
    }

    pub const fn is_executable(&self) -> bool {
        (self.p_flags & PF_X) != 0
    }
}

/// A validated `PT_LOAD` segment paired with its slice of backing file bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Elf64LoadSegment<'a> {
    pub vaddr: u64,
    pub paddr: u64,
    pub file_offset: u64,
    pub file_size: u64,
    pub mem_size: u64,
    pub align: u64,
    pub flags: u32,
    pub data: &'a [u8],
}

impl<'a> Elf64LoadSegment<'a> {
    pub const fn is_readable(&self) -> bool {
        (self.flags & PF_R) != 0
    }

    pub const fn is_writable(&self) -> bool {
        (self.flags & PF_W) != 0
    }

    pub const fn is_executable(&self) -> bool {
        (self.flags & PF_X) != 0
    }

    /// Number of trailing zero-initialized (`.bss`) bytes after `data`.
    pub const fn bss_size(&self) -> u64 {
        self.mem_size.saturating_sub(self.file_size)
    }
}

/// Zero-copy, alignment-safe ELF64 image parser for x86-64 kernels.
#[derive(Debug, Clone, Copy)]
pub struct Elf64File<'a> {
    bytes: &'a [u8],
    header: Elf64Header,
}

impl<'a> Elf64File<'a> {
    /// Parses and validates an x86-64 ELF64 binary from `bytes`.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, ElfError> {
        if bytes.len() < ELF64_HEADER_SIZE {
            return Err(ElfError::TooShort);
        }

        if bytes[0..4] != ELF_MAGIC {
            return Err(ElfError::InvalidMagic);
        }
        if bytes[4] != ELFCLASS64 {
            return Err(ElfError::Not64Bit);
        }
        if bytes[5] != ELFDATA2LSB {
            return Err(ElfError::NotLittleEndian);
        }
        if bytes[6] != EV_CURRENT {
            return Err(ElfError::InvalidVersion);
        }

        let mut ident = [0u8; 16];
        ident.copy_from_slice(&bytes[0..16]);

        let e_type = read_u16_le(bytes, 16);
        let e_machine = read_u16_le(bytes, 18);
        let e_version = read_u32_le(bytes, 20);
        let e_entry = read_u64_le(bytes, 24);
        let e_phoff = read_u64_le(bytes, 32);
        let e_shoff = read_u64_le(bytes, 40);
        let e_flags = read_u32_le(bytes, 48);
        let e_ehsize = read_u16_le(bytes, 52);
        let e_phentsize = read_u16_le(bytes, 54);
        let e_phnum = read_u16_le(bytes, 56);
        let e_shentsize = read_u16_le(bytes, 58);
        let e_shnum = read_u16_le(bytes, 60);
        let e_shstrndx = read_u16_le(bytes, 62);

        if e_version != EV_CURRENT as u32 {
            return Err(ElfError::InvalidVersion);
        }
        if e_type != ET_EXEC && e_type != ET_DYN {
            return Err(ElfError::UnsupportedType(e_type));
        }
        if e_machine != EM_X86_64 {
            return Err(ElfError::UnsupportedMachine(e_machine));
        }

        if e_phnum > 0 {
            if (e_phentsize as usize) < ELF64_PHDR_SIZE {
                return Err(ElfError::InvalidProgramHeaderTable);
            }
            let ph_table_bytes = (e_phentsize as usize)
                .checked_mul(e_phnum as usize)
                .ok_or(ElfError::InvalidProgramHeaderTable)?;
            let ph_start = usize::try_from(e_phoff).map_err(|_| ElfError::InvalidProgramHeaderTable)?;
            let ph_end = ph_start
                .checked_add(ph_table_bytes)
                .ok_or(ElfError::InvalidProgramHeaderTable)?;
            if ph_end > bytes.len() {
                return Err(ElfError::InvalidProgramHeaderTable);
            }
        }

        let header = Elf64Header {
            ident,
            e_type,
            e_machine,
            e_version,
            e_entry,
            e_phoff,
            e_shoff,
            e_flags,
            e_ehsize,
            e_phentsize,
            e_phnum,
            e_shentsize,
            e_shnum,
            e_shstrndx,
        };

        let file = Self { bytes, header };

        // Validate every PT_LOAD segment up front so callers can safely load without bounds panics.
        for ph in file.program_headers() {
            if ph.p_type == PT_LOAD {
                if ph.p_filesz > ph.p_memsz {
                    return Err(ElfError::FileSizeExceedsMemSize);
                }
                let start = usize::try_from(ph.p_offset).map_err(|_| ElfError::SegmentOutOfBounds)?;
                let len = usize::try_from(ph.p_filesz).map_err(|_| ElfError::SegmentOutOfBounds)?;
                let end = start.checked_add(len).ok_or(ElfError::SegmentOutOfBounds)?;
                if end > bytes.len() {
                    return Err(ElfError::SegmentOutOfBounds);
                }
            }
        }

        Ok(file)
    }

    /// Returns the parsed ELF64 file header.
    pub const fn header(&self) -> &Elf64Header {
        &self.header
    }

    /// Returns the virtual entry point address (`e_entry`).
    pub const fn entry_point(&self) -> u64 {
        self.header.e_entry
    }

    /// Returns the backing raw ELF image bytes.
    pub const fn raw_bytes(&self) -> &'a [u8] {
        self.bytes
    }

    /// Iterates over all program headers in the ELF image.
    pub fn program_headers(&self) -> ProgramHeaderIter<'a> {
        ProgramHeaderIter {
            bytes: self.bytes,
            phoff: self.header.e_phoff as usize,
            phentsize: self.header.e_phentsize as usize,
            phnum: self.header.e_phnum as usize,
            index: 0,
        }
    }

    /// Iterates over all validated `PT_LOAD` segments along with their backing byte slices.
    pub fn load_segments(&self) -> LoadSegmentIter<'a> {
        LoadSegmentIter {
            bytes: self.bytes,
            inner: self.program_headers(),
        }
    }

    /// Computes `(min_vaddr, max_vaddr_exclusive)` spanning all `PT_LOAD` segments.
    pub fn virtual_bounds(&self) -> Option<(u64, u64)> {
        let mut min_vaddr = u64::MAX;
        let mut max_end = 0u64;
        let mut found = false;

        for seg in self.load_segments() {
            if seg.mem_size == 0 {
                continue;
            }
            found = true;
            if seg.vaddr < min_vaddr {
                min_vaddr = seg.vaddr;
            }
            let end = seg.vaddr.saturating_add(seg.mem_size);
            if end > max_end {
                max_end = end;
            }
        }

        if found {
            Some((min_vaddr, max_end))
        } else {
            None
        }
    }
}

/// Iterator over all ELF64 program headers.
pub struct ProgramHeaderIter<'a> {
    bytes: &'a [u8],
    phoff: usize,
    phentsize: usize,
    phnum: usize,
    index: usize,
}

impl Iterator for ProgramHeaderIter<'_> {
    type Item = Elf64ProgramHeader;

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.phnum {
            return None;
        }
        let off = self.phoff + self.index * self.phentsize;
        self.index += 1;

        Some(Elf64ProgramHeader {
            p_type: read_u32_le(self.bytes, off),
            p_flags: read_u32_le(self.bytes, off + 4),
            p_offset: read_u64_le(self.bytes, off + 8),
            p_vaddr: read_u64_le(self.bytes, off + 16),
            p_paddr: read_u64_le(self.bytes, off + 24),
            p_filesz: read_u64_le(self.bytes, off + 32),
            p_memsz: read_u64_le(self.bytes, off + 40),
            p_align: read_u64_le(self.bytes, off + 48),
        })
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.phnum.saturating_sub(self.index);
        (rem, Some(rem))
    }
}

/// Iterator over validated `PT_LOAD` segments in an [`Elf64File`].
pub struct LoadSegmentIter<'a> {
    bytes: &'a [u8],
    inner: ProgramHeaderIter<'a>,
}

impl<'a> Iterator for LoadSegmentIter<'a> {
    type Item = Elf64LoadSegment<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        for ph in self.inner.by_ref() {
            if ph.p_type == PT_LOAD {
                let start = ph.p_offset as usize;
                let end = start + (ph.p_filesz as usize);
                return Some(Elf64LoadSegment {
                    vaddr: ph.p_vaddr,
                    paddr: ph.p_paddr,
                    file_offset: ph.p_offset,
                    file_size: ph.p_filesz,
                    mem_size: ph.p_memsz,
                    align: ph.p_align,
                    flags: ph.p_flags,
                    data: &self.bytes[start..end],
                });
            }
        }
        None
    }
}

#[inline]
fn read_u16_le(buf: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([buf[off], buf[off + 1]])
}

#[inline]
fn read_u32_le(buf: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]])
}

#[inline]
fn read_u64_le(buf: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        buf[off],
        buf[off + 1],
        buf[off + 2],
        buf[off + 3],
        buf[off + 4],
        buf[off + 5],
        buf[off + 6],
        buf[off + 7],
    ])
}
