//! Binary `.afnt` (Astralis Font Atlas) format definitions, validation, and encoder.
//!
//! All multi-byte fields are stored in little-endian byte order and read using
//! alignment-safe byte decoding so the format works identically across bare-metal
//! x86-64 kernels, bootloaders, and host tooling without unaligned pointer casts.
//!
//! ## Layout (Version 1)
//!
//! ```text
//! +-----------------------------------------------+ offset 0
//! | AfntHeader (32 bytes)                         |
//! +-----------------------------------------------+ size_table_offset
//! | FaceDescriptor[size_count] (24 bytes each)    | sorted ascending by size_px
//! +-----------------------------------------------+ glyph_table_offset
//! | GlyphRecord[total_glyphs] (16 bytes each)     | per-face slices sorted ascending by codepoint
//! +-----------------------------------------------+ bitmap_pool_offset
//! | Packed grayscale alpha bitmap pool            | A8 (1 B/px) or A4 (4-bit packed nibbles)
//! +-----------------------------------------------+
//! ```

use alloc::vec::Vec;
use core::fmt;

/// Magic header bytes for Astralis baked font atlas files (`.afnt`).
pub const AFNT_MAGIC: [u8; 4] = *b"AFNT";

/// Current binary format version of `.afnt`.
pub const AFNT_VERSION: u16 = 1;

/// Fixed byte length of the `.afnt` file header.
pub const AFNT_HEADER_SIZE: usize = 32;

/// Fixed byte length of each face (pixel-size) descriptor record.
pub const AFNT_FACE_ENTRY_SIZE: usize = 24;

/// Fixed byte length of each glyph index record.
pub const AFNT_GLYPH_ENTRY_SIZE: usize = 16;

/// Mask for extracting the [`AlphaFormat`] bits from header `flags`.
pub const AFNT_FLAG_ALPHA_MASK: u16 = 0x0003;

/// Grayscale alpha pixel storage encoding inside an `.afnt` bitmap pool.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlphaFormat {
    /// 8-bit grayscale alpha (`1` byte per pixel, `0..=255`).
    A8 = 0,
    /// 4-bit packed grayscale alpha (`2` pixels per byte: even pixel in high nibble,
    /// odd pixel in low nibble; nibble `n` expands to 8-bit `(n << 4) | n`).
    A4 = 1,
}

impl AlphaFormat {
    /// Decodes an `AlphaFormat` from header flag bits.
    pub const fn from_flags(flags: u16) -> Result<Self, FontError> {
        match flags & AFNT_FLAG_ALPHA_MASK {
            0 => Ok(Self::A8),
            1 => Ok(Self::A4),
            other => Err(FontError::UnsupportedAlphaFormat(other)),
        }
    }

    /// Converts this format into its header flag bits.
    pub const fn to_flags(self) -> u16 {
        self as u16
    }

    /// Exact encoded byte length of a `width x height` bitmap in this format.
    pub const fn bitmap_byte_len(self, width: u8, height: u8) -> usize {
        let pixels = (width as usize) * (height as usize);
        match self {
            Self::A8 => pixels,
            Self::A4 => pixels.div_ceil(2),
        }
    }

    /// Reads the 8-bit anti-aliased alpha value (`0..=255`) at linear pixel index `pixel_idx`.
    #[inline]
    pub fn read_pixel(self, bitmap: &[u8], pixel_idx: usize) -> u8 {
        match self {
            Self::A8 => bitmap.get(pixel_idx).copied().unwrap_or(0),
            Self::A4 => {
                let byte = bitmap.get(pixel_idx >> 1).copied().unwrap_or(0);
                let nibble = if (pixel_idx & 1) == 0 {
                    byte >> 4
                } else {
                    byte & 0x0F
                };
                (nibble << 4) | nibble
            }
        }
    }

    /// Encodes an 8-bit grayscale slice into `out` according to this pixel format.
    pub fn encode_a8_into(self, alpha_u8: &[u8], out: &mut Vec<u8>) {
        match self {
            Self::A8 => out.extend_from_slice(alpha_u8),
            Self::A4 => {
                out.reserve(alpha_u8.len().div_ceil(2));
                let mut i = 0;
                while i < alpha_u8.len() {
                    let n0 = quantize_u8_to_u4(alpha_u8[i]);
                    let n1 = if i + 1 < alpha_u8.len() {
                        quantize_u8_to_u4(alpha_u8[i + 1])
                    } else {
                        0
                    };
                    out.push((n0 << 4) | n1);
                    i += 2;
                }
            }
        }
    }
}

/// Rounds an 8-bit alpha (`0..=255`) to the nearest 4-bit nibble (`0..=15`).
#[inline]
pub const fn quantize_u8_to_u4(a: u8) -> u8 {
    (((a as u16) * 15 + 127) / 255) as u8
}

/// Errors returned while parsing or validating an `.afnt` binary atlas.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FontError {
    /// Input slice is shorter than the 32-byte `.afnt` header.
    TooShort,
    /// Header magic does not equal `b"AFNT"`.
    InvalidMagic,
    /// Header version is not supported by this reader.
    UnsupportedVersion(u16),
    /// Alpha encoding in header flags is not recognized.
    UnsupportedAlphaFormat(u16),
    /// Header declares unknown/unsupported flag bits.
    UnsupportedFlags(u16),
    /// Atlas contains zero font size faces.
    NoFaces,
    /// A table or bitmap range extends past the end of the file buffer or overflows.
    OutOfBounds,
    /// Face descriptors are not strictly sorted by `size_px` ascending.
    UnsortedFaces,
    /// Glyph index entries within a face are not strictly sorted by `codepoint` ascending.
    UnsortedGlyphs,
    /// Face metrics (such as `size_px == 0` or `line_height == 0`) are invalid.
    InvalidFaceMetrics,
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "AFNT buffer shorter than 32-byte header"),
            Self::InvalidMagic => write!(f, "invalid AFNT magic bytes"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported AFNT version: {v}"),
            Self::UnsupportedAlphaFormat(fmt_id) => {
                write!(f, "unsupported AFNT alpha format: {fmt_id}")
            }
            Self::UnsupportedFlags(flags) => write!(f, "unsupported AFNT header flags: 0x{flags:04X}"),
            Self::NoFaces => write!(f, "AFNT atlas contains zero size faces"),
            Self::OutOfBounds => write!(f, "AFNT table or bitmap extends out of bounds"),
            Self::UnsortedFaces => write!(f, "AFNT size faces are not strictly ascending"),
            Self::UnsortedGlyphs => write!(f, "AFNT glyph codepoints are not strictly ascending"),
            Self::InvalidFaceMetrics => write!(f, "AFNT face metrics are invalid"),
        }
    }
}

/// Decoded 32-byte `.afnt` file header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AfntHeader {
    pub version: u16,
    pub flags: u16,
    pub alpha_format: AlphaFormat,
    pub size_count: u16,
    pub size_table_offset: u32,
    pub glyph_table_offset: u32,
    pub bitmap_pool_offset: u32,
    pub total_glyphs: u32,
    pub bitmap_pool_size: u32,
}

impl AfntHeader {
    /// Decodes and validates the 32-byte `.afnt` file header from `bytes`.
    pub fn parse(bytes: &[u8]) -> Result<Self, FontError> {
        if bytes.len() < AFNT_HEADER_SIZE {
            return Err(FontError::TooShort);
        }
        if bytes[0..4] != AFNT_MAGIC {
            return Err(FontError::InvalidMagic);
        }
        let version = read_u16_le(bytes, 4);
        if version != AFNT_VERSION {
            return Err(FontError::UnsupportedVersion(version));
        }
        let flags = read_u16_le(bytes, 6);
        if (flags & !AFNT_FLAG_ALPHA_MASK) != 0 {
            return Err(FontError::UnsupportedFlags(flags));
        }
        let alpha_format = AlphaFormat::from_flags(flags)?;
        let size_count = read_u16_le(bytes, 8);
        if size_count == 0 {
            return Err(FontError::NoFaces);
        }
        let size_table_offset = read_u32_le(bytes, 12);
        let glyph_table_offset = read_u32_le(bytes, 16);
        let bitmap_pool_offset = read_u32_le(bytes, 20);
        let total_glyphs = read_u32_le(bytes, 24);
        let bitmap_pool_size = read_u32_le(bytes, 28);

        // Validate table ranges lie within `bytes`.
        let size_table_len = (size_count as usize)
            .checked_mul(AFNT_FACE_ENTRY_SIZE)
            .ok_or(FontError::OutOfBounds)?;
        let size_end = (size_table_offset as usize)
            .checked_add(size_table_len)
            .ok_or(FontError::OutOfBounds)?;
        if size_end > bytes.len() {
            return Err(FontError::OutOfBounds);
        }

        let glyph_table_len = (total_glyphs as usize)
            .checked_mul(AFNT_GLYPH_ENTRY_SIZE)
            .ok_or(FontError::OutOfBounds)?;
        let glyph_end = (glyph_table_offset as usize)
            .checked_add(glyph_table_len)
            .ok_or(FontError::OutOfBounds)?;
        if glyph_end > bytes.len() {
            return Err(FontError::OutOfBounds);
        }

        let bitmap_end = (bitmap_pool_offset as usize)
            .checked_add(bitmap_pool_size as usize)
            .ok_or(FontError::OutOfBounds)?;
        if bitmap_end > bytes.len() {
            return Err(FontError::OutOfBounds);
        }

        Ok(Self {
            version,
            flags,
            alpha_format,
            size_count,
            size_table_offset,
            glyph_table_offset,
            bitmap_pool_offset,
            total_glyphs,
            bitmap_pool_size,
        })
    }
}

/// Decoded 24-byte per-size face descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaceDescriptor {
    pub size_px: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_height: u16,
    pub glyph_start_index: u32,
    pub glyph_count: u32,
    pub bitmap_base_offset: u32,
    pub default_advance: u16,
    pub flags: u16,
}

impl FaceDescriptor {
    /// Decodes a face descriptor at byte offset `off` inside `bytes`.
    #[inline]
    pub fn parse_at(bytes: &[u8], off: usize) -> Self {
        Self {
            size_px: read_u16_le(bytes, off),
            ascender: read_i16_le(bytes, off + 2),
            descender: read_i16_le(bytes, off + 4),
            line_height: read_u16_le(bytes, off + 6),
            glyph_start_index: read_u32_le(bytes, off + 8),
            glyph_count: read_u32_le(bytes, off + 12),
            bitmap_base_offset: read_u32_le(bytes, off + 16),
            default_advance: read_u16_le(bytes, off + 20),
            flags: read_u16_le(bytes, off + 22),
        }
    }
}

/// Decoded 16-byte glyph index entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphRecord {
    pub codepoint: u32,
    pub bitmap_offset: u32,
    pub width: u8,
    pub height: u8,
    pub bearing_x: i8,
    pub bearing_y: i8,
    pub advance: u16,
    pub reserved: u16,
}

impl GlyphRecord {
    /// Decodes a glyph index entry at byte offset `off` inside `bytes`.
    #[inline]
    pub fn parse_at(bytes: &[u8], off: usize) -> Self {
        Self {
            codepoint: read_u32_le(bytes, off),
            bitmap_offset: read_u32_le(bytes, off + 4),
            width: bytes[off + 8],
            height: bytes[off + 9],
            bearing_x: bytes[off + 10] as i8,
            bearing_y: bytes[off + 11] as i8,
            advance: read_u16_le(bytes, off + 12),
            reserved: read_u16_le(bytes, off + 14),
        }
    }
}

/// Input glyph description supplied to [`AfntBuilder`] when baking an `.afnt` file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphInput {
    pub codepoint: u32,
    pub width: u8,
    pub height: u8,
    pub bearing_x: i8,
    pub bearing_y: i8,
    pub advance: u16,
    /// Unpacked 8-bit grayscale alpha bitmap (`width * height` bytes, row-major).
    pub alpha_u8: Vec<u8>,
}

/// Input face description (one pixel size) supplied to [`AfntBuilder`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceInput {
    pub size_px: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_height: u16,
    pub default_advance: u16,
    pub glyphs: Vec<GlyphInput>,
}

/// Deterministic `.afnt` v1 binary encoder shared between `tools/fontbake` and unit tests.
#[derive(Debug, Clone)]
pub struct AfntBuilder {
    alpha_format: AlphaFormat,
    faces: Vec<FaceInput>,
}

impl AfntBuilder {
    /// Creates a new `.afnt` encoder with the selected pixel alpha storage format.
    pub fn new(alpha_format: AlphaFormat) -> Self {
        Self {
            alpha_format,
            faces: Vec::new(),
        }
    }

    /// Adds a pixel-size face to the atlas. Faces are automatically sorted by `size_px`.
    pub fn add_face(&mut self, face: FaceInput) {
        self.faces.push(face);
    }

    /// Serializes all added faces and glyphs into a valid `.afnt` v1 binary blob.
    pub fn encode(&self) -> Vec<u8> {
        let mut faces = self.faces.clone();
        faces.sort_by_key(|f| f.size_px);

        let mut face_descs = Vec::with_capacity(faces.len());
        let mut glyph_records = Vec::new();
        let mut bitmap_pool = Vec::new();

        for mut face in faces {
            face.glyphs.sort_by_key(|g| g.codepoint);
            face.glyphs.dedup_by_key(|g| g.codepoint);

            let glyph_start_index = glyph_records.len() as u32;
            let bitmap_base_offset = bitmap_pool.len() as u32;

            for g in &face.glyphs {
                let expected_px = (g.width as usize) * (g.height as usize);
                debug_assert_eq!(g.alpha_u8.len(), expected_px);

                let rel_offset = if expected_px == 0 {
                    0u32
                } else {
                    let off = (bitmap_pool.len() as u32) - bitmap_base_offset;
                    self.alpha_format.encode_a8_into(&g.alpha_u8, &mut bitmap_pool);
                    off
                };

                glyph_records.push(GlyphRecord {
                    codepoint: g.codepoint,
                    bitmap_offset: rel_offset,
                    width: g.width,
                    height: g.height,
                    bearing_x: g.bearing_x,
                    bearing_y: g.bearing_y,
                    advance: g.advance,
                    reserved: 0,
                });
            }

            face_descs.push(FaceDescriptor {
                size_px: face.size_px,
                ascender: face.ascender,
                descender: face.descender,
                line_height: face.line_height,
                glyph_start_index,
                glyph_count: face.glyphs.len() as u32,
                bitmap_base_offset,
                default_advance: face.default_advance,
                flags: 0,
            });
        }

        let size_table_offset = AFNT_HEADER_SIZE as u32;
        let glyph_table_offset =
            size_table_offset + (face_descs.len() * AFNT_FACE_ENTRY_SIZE) as u32;
        let bitmap_pool_offset =
            glyph_table_offset + (glyph_records.len() * AFNT_GLYPH_ENTRY_SIZE) as u32;
        let total_glyphs = glyph_records.len() as u32;
        let bitmap_pool_size = bitmap_pool.len() as u32;

        let total_size = bitmap_pool_offset as usize + bitmap_pool.len();
        let mut out = Vec::with_capacity(total_size);

        // 32-byte header
        out.extend_from_slice(&AFNT_MAGIC);
        out.extend_from_slice(&AFNT_VERSION.to_le_bytes());
        out.extend_from_slice(&self.alpha_format.to_flags().to_le_bytes());
        out.extend_from_slice(&(face_descs.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&size_table_offset.to_le_bytes());
        out.extend_from_slice(&glyph_table_offset.to_le_bytes());
        out.extend_from_slice(&bitmap_pool_offset.to_le_bytes());
        out.extend_from_slice(&total_glyphs.to_le_bytes());
        out.extend_from_slice(&bitmap_pool_size.to_le_bytes());
        debug_assert_eq!(out.len(), AFNT_HEADER_SIZE);

        // Face descriptors (24 bytes each)
        for fd in &face_descs {
            out.extend_from_slice(&fd.size_px.to_le_bytes());
            out.extend_from_slice(&fd.ascender.to_le_bytes());
            out.extend_from_slice(&fd.descender.to_le_bytes());
            out.extend_from_slice(&fd.line_height.to_le_bytes());
            out.extend_from_slice(&fd.glyph_start_index.to_le_bytes());
            out.extend_from_slice(&fd.glyph_count.to_le_bytes());
            out.extend_from_slice(&fd.bitmap_base_offset.to_le_bytes());
            out.extend_from_slice(&fd.default_advance.to_le_bytes());
            out.extend_from_slice(&fd.flags.to_le_bytes());
        }

        // Glyph records (16 bytes each)
        for gr in &glyph_records {
            out.extend_from_slice(&gr.codepoint.to_le_bytes());
            out.extend_from_slice(&gr.bitmap_offset.to_le_bytes());
            out.push(gr.width);
            out.push(gr.height);
            out.push(gr.bearing_x as u8);
            out.push(gr.bearing_y as u8);
            out.extend_from_slice(&gr.advance.to_le_bytes());
            out.extend_from_slice(&gr.reserved.to_le_bytes());
        }

        // Bitmap pool
        out.extend_from_slice(&bitmap_pool);
        out
    }
}

#[inline]
pub(crate) fn read_u16_le(bytes: &[u8], off: usize) -> u16 {
    u16::from_le_bytes([bytes[off], bytes[off + 1]])
}

#[inline]
pub(crate) fn read_i16_le(bytes: &[u8], off: usize) -> i16 {
    i16::from_le_bytes([bytes[off], bytes[off + 1]])
}

#[inline]
pub(crate) fn read_u32_le(bytes: &[u8], off: usize) -> u32 {
    u32::from_le_bytes([bytes[off], bytes[off + 1], bytes[off + 2], bytes[off + 3]])
}
