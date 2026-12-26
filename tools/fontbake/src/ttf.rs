//! Pure-Rust TrueType (`.ttf`) binary parser with zero external dependencies.
//!
//! Supports the core TrueType/OpenType outline tables:
//! `head`, `maxp`, `hhea`, `hmtx`, `cmap` (Format 4 and Format 12), `loca` (short & long),
//! and `glyf` (both simple and nested compound glyphs with 2x2 affine transforms and point matching).

use std::fmt;

/// A single control/on-curve point in a TrueType glyph contour (in font units, `+y` upward).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct OutlinePoint {
    pub x: f32,
    pub y: f32,
    pub on_curve: bool,
}

/// Decoded glyph outline consisting of zero or more closed TrueType quadratic-Bezier contours.
#[derive(Debug, Clone, Default)]
pub struct GlyphOutline {
    pub contours: Vec<Vec<OutlinePoint>>,
}

impl GlyphOutline {
    pub fn is_empty(&self) -> bool {
        self.contours.is_empty()
    }
}

/// Horizontal metrics for a glyph in font units.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HMetrics {
    pub advance_width: u16,
    pub left_side_bearing: i16,
}

/// Errors returned while parsing a TrueType `.ttf` font file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TtfError {
    TooShort,
    InvalidSfntVersion(u32),
    MissingTable(&'static str),
    MalformedTable(&'static str),
    UnsupportedCmap,
    InvalidGlyphId(u16),
    CompoundDepthExceeded,
}

impl fmt::Display for TtfError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort => write!(f, "TTF file is truncated"),
            Self::InvalidSfntVersion(v) => write!(f, "unsupported SFNT version: 0x{v:08X}"),
            Self::MissingTable(t) => write!(f, "missing required TTF table '{t}'"),
            Self::MalformedTable(t) => write!(f, "malformed TTF table '{t}'"),
            Self::UnsupportedCmap => write!(f, "no supported Unicode cmap (format 4 or 12) found"),
            Self::InvalidGlyphId(g) => write!(f, "glyph id out of range: {g}"),
            Self::CompoundDepthExceeded => write!(f, "compound glyph recursion depth exceeded"),
        }
    }
}

impl std::error::Error for TtfError {}

#[derive(Debug, Clone, Copy)]
struct TableRange {
    offset: usize,
    length: usize,
}

#[derive(Debug, Clone, Copy)]
enum CmapSubtable {
    Format4 { sub_offset: usize, seg_count: usize },
    Format12 { sub_offset: usize, num_groups: usize },
}

/// Parsed TrueType font handle borrowing the raw `.ttf` bytes.
#[derive(Debug, Clone)]
pub struct TrueTypeFont<'a> {
    data: &'a [u8],
    pub units_per_em: u16,
    pub ascender: i16,
    pub descender: i16,
    pub line_gap: i16,
    pub num_glyphs: u16,
    number_of_hmetrics: u16,
    index_to_loc_format: i16,
    hmtx: TableRange,
    loca: TableRange,
    glyf: TableRange,
    cmap: CmapSubtable,
}

impl<'a> TrueTypeFont<'a> {
    /// Parses a TrueType `.ttf` binary from `data`.
    pub fn parse(data: &'a [u8]) -> Result<Self, TtfError> {
        if data.len() < 12 {
            return Err(TtfError::TooShort);
        }

        let sfnt = read_u32_be(data, 0);
        if sfnt != 0x0001_0000 && sfnt != u32::from_be_bytes(*b"true") {
            return Err(TtfError::InvalidSfntVersion(sfnt));
        }

        let num_tables = read_u16_be(data, 4) as usize;
        let dir_end = 12usize
            .checked_add(num_tables.checked_mul(16).ok_or(TtfError::TooShort)?)
            .ok_or(TtfError::TooShort)?;
        if dir_end > data.len() {
            return Err(TtfError::TooShort);
        }

        let mut head = None;
        let mut maxp = None;
        let mut hhea = None;
        let mut hmtx = None;
        let mut cmap = None;
        let mut loca = None;
        let mut glyf = None;

        for i in 0..num_tables {
            let off = 12 + i * 16;
            let tag = &data[off..off + 4];
            let tbl_off = read_u32_be(data, off + 8) as usize;
            let tbl_len = read_u32_be(data, off + 12) as usize;
            let tbl_end = tbl_off.checked_add(tbl_len).ok_or(TtfError::TooShort)?;
            if tbl_end > data.len() {
                return Err(TtfError::TooShort);
            }
            let range = TableRange {
                offset: tbl_off,
                length: tbl_len,
            };
            match tag {
                b"head" => head = Some(range),
                b"maxp" => maxp = Some(range),
                b"hhea" => hhea = Some(range),
                b"hmtx" => hmtx = Some(range),
                b"cmap" => cmap = Some(range),
                b"loca" => loca = Some(range),
                b"glyf" => glyf = Some(range),
                _ => {}
            }
        }

        let head = head.ok_or(TtfError::MissingTable("head"))?;
        let maxp = maxp.ok_or(TtfError::MissingTable("maxp"))?;
        let hhea = hhea.ok_or(TtfError::MissingTable("hhea"))?;
        let hmtx = hmtx.ok_or(TtfError::MissingTable("hmtx"))?;
        let cmap_tbl = cmap.ok_or(TtfError::MissingTable("cmap"))?;
        let loca = loca.ok_or(TtfError::MissingTable("loca"))?;
        let glyf = glyf.ok_or(TtfError::MissingTable("glyf"))?;

        // Parse `head`
        if head.length < 54 {
            return Err(TtfError::MalformedTable("head"));
        }
        let units_per_em = read_u16_be(data, head.offset + 18);
        if units_per_em == 0 {
            return Err(TtfError::MalformedTable("head"));
        }
        let index_to_loc_format = read_i16_be(data, head.offset + 50);
        if index_to_loc_format != 0 && index_to_loc_format != 1 {
            return Err(TtfError::MalformedTable("head"));
        }

        // Parse `maxp`
        if maxp.length < 6 {
            return Err(TtfError::MalformedTable("maxp"));
        }
        let num_glyphs = read_u16_be(data, maxp.offset + 4);
        if num_glyphs == 0 {
            return Err(TtfError::MalformedTable("maxp"));
        }

        // Parse `hhea`
        if hhea.length < 36 {
            return Err(TtfError::MalformedTable("hhea"));
        }
        let ascender = read_i16_be(data, hhea.offset + 4);
        let descender = read_i16_be(data, hhea.offset + 6);
        let line_gap = read_i16_be(data, hhea.offset + 8);
        let number_of_hmetrics = read_u16_be(data, hhea.offset + 34);
        if number_of_hmetrics == 0 {
            return Err(TtfError::MalformedTable("hhea"));
        }

        // Validate `hmtx` minimum length
        let extra_lsb = (num_glyphs as usize).saturating_sub(number_of_hmetrics as usize);
        let hmtx_min = (number_of_hmetrics as usize) * 4 + extra_lsb * 2;
        if hmtx.length < hmtx_min {
            return Err(TtfError::MalformedTable("hmtx"));
        }

        // Validate `loca` minimum length
        let loca_entry_size = if index_to_loc_format == 0 { 2 } else { 4 };
        let loca_min = (num_glyphs as usize + 1) * loca_entry_size;
        if loca.length < loca_min {
            return Err(TtfError::MalformedTable("loca"));
        }

        // Parse `cmap` and pick the best Unicode subtable (Format 12 preferred over Format 4)
        let cmap_sub = select_cmap_subtable(data, cmap_tbl)?;

        Ok(Self {
            data,
            units_per_em,
            ascender,
            descender,
            line_gap,
            num_glyphs,
            number_of_hmetrics,
            index_to_loc_format,
            hmtx,
            loca,
            glyf,
            cmap: cmap_sub,
        })
    }

    /// Maps a Unicode codepoint to a TrueType glyph index (`0` = `.notdef` / missing).
    pub fn glyph_id(&self, codepoint: u32) -> u16 {
        match self.cmap {
            CmapSubtable::Format12 {
                sub_offset,
                num_groups,
            } => lookup_cmap_format12(self.data, sub_offset, num_groups, codepoint),
            CmapSubtable::Format4 {
                sub_offset,
                seg_count,
            } => {
                if codepoint > 0xFFFF {
                    0
                } else {
                    lookup_cmap_format4(self.data, sub_offset, seg_count, codepoint as u16)
                }
            }
        }
    }

    /// Returns horizontal metrics (`advance_width`, `left_side_bearing`) in font units for `gid`.
    pub fn hmetrics(&self, gid: u16) -> Result<HMetrics, TtfError> {
        if gid >= self.num_glyphs {
            return Err(TtfError::InvalidGlyphId(gid));
        }
        let n = self.number_of_hmetrics;
        if gid < n {
            let off = self.hmtx.offset + (gid as usize) * 4;
            Ok(HMetrics {
                advance_width: read_u16_be(self.data, off),
                left_side_bearing: read_i16_be(self.data, off + 2),
            })
        } else {
            let last_adv_off = self.hmtx.offset + ((n - 1) as usize) * 4;
            let advance_width = read_u16_be(self.data, last_adv_off);
            let lsb_off =
                self.hmtx.offset + (n as usize) * 4 + ((gid - n) as usize) * 2;
            let left_side_bearing = read_i16_be(self.data, lsb_off);
            Ok(HMetrics {
                advance_width,
                left_side_bearing,
            })
        }
    }

    /// Returns the byte slice inside `glyf` for `gid`, or `None` for empty glyphs (such as space).
    fn glyf_slice(&self, gid: u16) -> Result<Option<&'a [u8]>, TtfError> {
        if gid >= self.num_glyphs {
            return Err(TtfError::InvalidGlyphId(gid));
        }
        let (start, end) = if self.index_to_loc_format == 0 {
            let o = self.loca.offset + (gid as usize) * 2;
            (
                (read_u16_be(self.data, o) as usize) * 2,
                (read_u16_be(self.data, o + 2) as usize) * 2,
            )
        } else {
            let o = self.loca.offset + (gid as usize) * 4;
            (
                read_u32_be(self.data, o) as usize,
                read_u32_be(self.data, o + 4) as usize,
            )
        };
        if start == end {
            return Ok(None);
        }
        if start > end || end > self.glyf.length {
            return Err(TtfError::MalformedTable("loca"));
        }
        let abs_start = self.glyf.offset + start;
        let abs_end = self.glyf.offset + end;
        Ok(Some(&self.data[abs_start..abs_end]))
    }

    /// Returns `true` if `gid` is encoded as a compound (composite) glyph in `glyf`.
    #[cfg(test)]
    pub fn is_compound_glyph(&self, gid: u16) -> Result<bool, TtfError> {
        match self.glyf_slice(gid)? {
            None => Ok(false),
            Some(s) if s.len() >= 10 => Ok(read_i16_be(s, 0) < 0),
            Some(_) => Err(TtfError::MalformedTable("glyf")),
        }
    }

    /// Decodes the complete quadratic-Bezier contour outline for `gid` (simple or compound).
    pub fn glyph_outline(&self, gid: u16) -> Result<GlyphOutline, TtfError> {
        self.decode_glyph_outline(gid, 0)
    }

    fn decode_glyph_outline(&self, gid: u16, depth: u8) -> Result<GlyphOutline, TtfError> {
        if depth > 16 {
            return Err(TtfError::CompoundDepthExceeded);
        }
        let Some(glyph_bytes) = self.glyf_slice(gid)? else {
            return Ok(GlyphOutline::default());
        };
        if glyph_bytes.len() < 10 {
            return Err(TtfError::MalformedTable("glyf"));
        }

        let num_contours = read_i16_be(glyph_bytes, 0);
        if num_contours == 0 {
            return Ok(GlyphOutline::default());
        }
        if num_contours > 0 {
            parse_simple_glyph(glyph_bytes, num_contours as usize)
        } else {
            self.parse_compound_glyph(glyph_bytes, depth)
        }
    }

    fn parse_compound_glyph(
        &self,
        glyph_bytes: &[u8],
        depth: u8,
    ) -> Result<GlyphOutline, TtfError> {
        const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
        const ARGS_ARE_XY_VALUES: u16 = 0x0002;
        const WE_HAVE_A_SCALE: u16 = 0x0008;
        const MORE_COMPONENTS: u16 = 0x0020;
        const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
        const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
        const SCALED_COMPONENT_OFFSET: u16 = 0x0800;
        const UNSCALED_COMPONENT_OFFSET: u16 = 0x1000;

        let mut cursor = 10usize;
        let mut contours: Vec<Vec<OutlinePoint>> = Vec::new();
        let mut parent_points: Vec<(f32, f32)> = Vec::new();

        loop {
            if cursor + 4 > glyph_bytes.len() {
                return Err(TtfError::MalformedTable("glyf"));
            }
            let flags = read_u16_be(glyph_bytes, cursor);
            let comp_gid = read_u16_be(glyph_bytes, cursor + 2);
            cursor += 4;

            let (arg1_i32, arg2_i32, arg1_u16, arg2_u16) =
                if (flags & ARG_1_AND_2_ARE_WORDS) != 0 {
                    if cursor + 4 > glyph_bytes.len() {
                        return Err(TtfError::MalformedTable("glyf"));
                    }
                    let u1 = read_u16_be(glyph_bytes, cursor);
                    let u2 = read_u16_be(glyph_bytes, cursor + 2);
                    cursor += 4;
                    (u1 as i16 as i32, u2 as i16 as i32, u1, u2)
                } else {
                    if cursor + 2 > glyph_bytes.len() {
                        return Err(TtfError::MalformedTable("glyf"));
                    }
                    let b1 = glyph_bytes[cursor];
                    let b2 = glyph_bytes[cursor + 1];
                    cursor += 2;
                    (b1 as i8 as i32, b2 as i8 as i32, b1 as u16, b2 as u16)
                };

            // Row-vector 2x2 matrix:
            // x' = x * xscale + y * scale10
            // y' = x * scale01 + y * yscale
            let mut xscale = 1.0f32;
            let mut scale01 = 0.0f32;
            let mut scale10 = 0.0f32;
            let mut yscale = 1.0f32;

            if (flags & WE_HAVE_A_SCALE) != 0 {
                if cursor + 2 > glyph_bytes.len() {
                    return Err(TtfError::MalformedTable("glyf"));
                }
                let s = read_f2dot14(glyph_bytes, cursor);
                cursor += 2;
                xscale = s;
                yscale = s;
            } else if (flags & WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                if cursor + 4 > glyph_bytes.len() {
                    return Err(TtfError::MalformedTable("glyf"));
                }
                xscale = read_f2dot14(glyph_bytes, cursor);
                yscale = read_f2dot14(glyph_bytes, cursor + 2);
                cursor += 4;
            } else if (flags & WE_HAVE_A_TWO_BY_TWO) != 0 {
                if cursor + 8 > glyph_bytes.len() {
                    return Err(TtfError::MalformedTable("glyf"));
                }
                xscale = read_f2dot14(glyph_bytes, cursor);
                scale01 = read_f2dot14(glyph_bytes, cursor + 2);
                scale10 = read_f2dot14(glyph_bytes, cursor + 4);
                yscale = read_f2dot14(glyph_bytes, cursor + 6);
                cursor += 8;
            }

            let mut comp_outline = self.decode_glyph_outline(comp_gid, depth + 1)?;

            // Apply linear 2x2 matrix to component points first
            let mut comp_flat: Vec<(f32, f32)> = Vec::new();
            for contour in &mut comp_outline.contours {
                for pt in contour.iter_mut() {
                    let nx = pt.x * xscale + pt.y * scale10;
                    let ny = pt.x * scale01 + pt.y * yscale;
                    pt.x = nx;
                    pt.y = ny;
                    comp_flat.push((nx, ny));
                }
            }

            // Compute translation (either XY offsets or matched-point alignment)
            let (dx, dy) = if (flags & ARGS_ARE_XY_VALUES) != 0 {
                let raw_dx = arg1_i32 as f32;
                let raw_dy = arg2_i32 as f32;
                let scaled = (flags & SCALED_COMPONENT_OFFSET) != 0
                    && (flags & UNSCALED_COMPONENT_OFFSET) == 0;
                if scaled {
                    (
                        raw_dx * xscale + raw_dy * scale10,
                        raw_dx * scale01 + raw_dy * yscale,
                    )
                } else {
                    (raw_dx, raw_dy)
                }
            } else {
                let p_idx = arg1_u16 as usize;
                let c_idx = arg2_u16 as usize;
                if p_idx < parent_points.len() && c_idx < comp_flat.len() {
                    (
                        parent_points[p_idx].0 - comp_flat[c_idx].0,
                        parent_points[p_idx].1 - comp_flat[c_idx].1,
                    )
                } else {
                    (0.0, 0.0)
                }
            };

            for mut contour in comp_outline.contours {
                for pt in &mut contour {
                    pt.x += dx;
                    pt.y += dy;
                    parent_points.push((pt.x, pt.y));
                }
                contours.push(contour);
            }

            if (flags & MORE_COMPONENTS) == 0 {
                break;
            }
        }

        Ok(GlyphOutline { contours })
    }
}

fn parse_simple_glyph(glyph_bytes: &[u8], num_contours: usize) -> Result<GlyphOutline, TtfError> {
    let mut cursor = 10usize;
    let end_pts_bytes = num_contours
        .checked_mul(2)
        .ok_or(TtfError::MalformedTable("glyf"))?;
    if cursor + end_pts_bytes + 2 > glyph_bytes.len() {
        return Err(TtfError::MalformedTable("glyf"));
    }

    let mut end_pts = Vec::with_capacity(num_contours);
    for i in 0..num_contours {
        end_pts.push(read_u16_be(glyph_bytes, cursor + i * 2) as usize);
    }
    cursor += end_pts_bytes;

    // Validate monotonic contour endpoints
    for w in end_pts.windows(2) {
        if w[1] < w[0] {
            return Err(TtfError::MalformedTable("glyf"));
        }
    }
    let num_points = end_pts.last().copied().unwrap_or(0) + 1;

    // Skip TrueType hinting instructions
    let instr_len = read_u16_be(glyph_bytes, cursor) as usize;
    cursor += 2;
    cursor = cursor
        .checked_add(instr_len)
        .ok_or(TtfError::MalformedTable("glyf"))?;
    if cursor > glyph_bytes.len() {
        return Err(TtfError::MalformedTable("glyf"));
    }

    // Decode per-point flags
    const ON_CURVE: u8 = 0x01;
    const X_SHORT_VECTOR: u8 = 0x02;
    const Y_SHORT_VECTOR: u8 = 0x04;
    const REPEAT_FLAG: u8 = 0x08;
    const X_SAME_OR_POS: u8 = 0x10;
    const Y_SAME_OR_POS: u8 = 0x20;

    let mut flags = Vec::with_capacity(num_points);
    while flags.len() < num_points {
        if cursor >= glyph_bytes.len() {
            return Err(TtfError::MalformedTable("glyf"));
        }
        let flag = glyph_bytes[cursor];
        cursor += 1;
        flags.push(flag);
        if (flag & REPEAT_FLAG) != 0 {
            if cursor >= glyph_bytes.len() {
                return Err(TtfError::MalformedTable("glyf"));
            }
            let repeat = glyph_bytes[cursor] as usize;
            cursor += 1;
            for _ in 0..repeat {
                if flags.len() >= num_points {
                    return Err(TtfError::MalformedTable("glyf"));
                }
                flags.push(flag);
            }
        }
    }

    // Decode X coordinates (delta encoded)
    let mut xs = Vec::with_capacity(num_points);
    let mut cur_x = 0i32;
    for &flag in &flags {
        let short = (flag & X_SHORT_VECTOR) != 0;
        let same_or_pos = (flag & X_SAME_OR_POS) != 0;
        if short {
            if cursor >= glyph_bytes.len() {
                return Err(TtfError::MalformedTable("glyf"));
            }
            let dx = glyph_bytes[cursor] as i32;
            cursor += 1;
            if same_or_pos {
                cur_x += dx;
            } else {
                cur_x -= dx;
            }
        } else if !same_or_pos {
            if cursor + 2 > glyph_bytes.len() {
                return Err(TtfError::MalformedTable("glyf"));
            }
            cur_x += read_i16_be(glyph_bytes, cursor) as i32;
            cursor += 2;
        }
        xs.push(cur_x as f32);
    }

    // Decode Y coordinates (delta encoded)
    let mut ys = Vec::with_capacity(num_points);
    let mut cur_y = 0i32;
    for &flag in &flags {
        let short = (flag & Y_SHORT_VECTOR) != 0;
        let same_or_pos = (flag & Y_SAME_OR_POS) != 0;
        if short {
            if cursor >= glyph_bytes.len() {
                return Err(TtfError::MalformedTable("glyf"));
            }
            let dy = glyph_bytes[cursor] as i32;
            cursor += 1;
            if same_or_pos {
                cur_y += dy;
            } else {
                cur_y -= dy;
            }
        } else if !same_or_pos {
            if cursor + 2 > glyph_bytes.len() {
                return Err(TtfError::MalformedTable("glyf"));
            }
            cur_y += read_i16_be(glyph_bytes, cursor) as i32;
            cursor += 2;
        }
        ys.push(cur_y as f32);
    }

    let mut contours = Vec::with_capacity(num_contours);
    let mut start = 0usize;
    for end in end_pts {
        let mut pts = Vec::with_capacity(end - start + 1);
        for i in start..=end {
            pts.push(OutlinePoint {
                x: xs[i],
                y: ys[i],
                on_curve: (flags[i] & ON_CURVE) != 0,
            });
        }
        if !pts.is_empty() {
            contours.push(pts);
        }
        start = end + 1;
    }

    Ok(GlyphOutline { contours })
}

fn select_cmap_subtable(data: &[u8], cmap: TableRange) -> Result<CmapSubtable, TtfError> {
    if cmap.length < 4 {
        return Err(TtfError::MalformedTable("cmap"));
    }
    let num_subtables = read_u16_be(data, cmap.offset + 2) as usize;
    if 4 + num_subtables * 8 > cmap.length {
        return Err(TtfError::MalformedTable("cmap"));
    }

    let mut best: Option<(u8, CmapSubtable)> = None;

    for i in 0..num_subtables {
        let rec_off = cmap.offset + 4 + i * 8;
        let platform_id = read_u16_be(data, rec_off);
        let encoding_id = read_u16_be(data, rec_off + 2);
        let rel_sub = read_u32_be(data, rec_off + 4) as usize;
        if rel_sub + 2 > cmap.length {
            continue;
        }
        let sub_offset = cmap.offset + rel_sub;
        let format = read_u16_be(data, sub_offset);

        let is_unicode_platform =
            platform_id == 0 || (platform_id == 3 && (encoding_id == 1 || encoding_id == 10));
        if !is_unicode_platform {
            continue;
        }

        let candidate = match format {
            12 => {
                if rel_sub + 16 > cmap.length {
                    continue;
                }
                let num_groups = read_u32_be(data, sub_offset + 12) as usize;
                let needed = 16usize.saturating_add(num_groups.saturating_mul(12));
                if rel_sub + needed > cmap.length {
                    continue;
                }
                let prio = if platform_id == 3 && encoding_id == 10 {
                    4
                } else {
                    3
                };
                (
                    prio,
                    CmapSubtable::Format12 {
                        sub_offset,
                        num_groups,
                    },
                )
            }
            4 => {
                if rel_sub + 16 > cmap.length {
                    continue;
                }
                let seg_count_x2 = read_u16_be(data, sub_offset + 6) as usize;
                if seg_count_x2 == 0 || (seg_count_x2 & 1) != 0 {
                    continue;
                }
                let seg_count = seg_count_x2 / 2;
                let needed = 16 + seg_count * 8;
                if rel_sub + needed > cmap.length {
                    continue;
                }
                let prio = if platform_id == 3 && encoding_id == 1 {
                    2
                } else {
                    1
                };
                (
                    prio,
                    CmapSubtable::Format4 {
                        sub_offset,
                        seg_count,
                    },
                )
            }
            _ => continue,
        };

        if best.map_or(true, |(best_prio, _)| candidate.0 > best_prio) {
            best = Some(candidate);
        }
    }

    best.map(|(_, sub)| sub).ok_or(TtfError::UnsupportedCmap)
}

fn lookup_cmap_format12(data: &[u8], sub_offset: usize, num_groups: usize, cp: u32) -> u16 {
    let groups_base = sub_offset + 16;
    let mut lo = 0usize;
    let mut hi = num_groups;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let off = groups_base + mid * 12;
        let start = read_u32_be(data, off);
        let end = read_u32_be(data, off + 4);
        if cp < start {
            hi = mid;
        } else if cp > end {
            lo = mid + 1;
        } else {
            let start_gid = read_u32_be(data, off + 8);
            return (start_gid + (cp - start)) as u16;
        }
    }
    0
}

fn lookup_cmap_format4(data: &[u8], sub_offset: usize, seg_count: usize, cp: u16) -> u16 {
    let end_base = sub_offset + 14;
    let start_base = end_base + seg_count * 2 + 2;
    let delta_base = start_base + seg_count * 2;
    let range_base = delta_base + seg_count * 2;

    // Binary search for first segment where end_code >= cp
    let mut lo = 0usize;
    let mut hi = seg_count;
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        let end_code = read_u16_be(data, end_base + mid * 2);
        if end_code < cp {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= seg_count {
        return 0;
    }

    let start_code = read_u16_be(data, start_base + lo * 2);
    if cp < start_code {
        return 0;
    }

    let id_delta = read_i16_be(data, delta_base + lo * 2);
    let id_range_off = read_u16_be(data, range_base + lo * 2) as usize;
    if id_range_off == 0 {
        cp.wrapping_add(id_delta as u16)
    } else {
        let addr = range_base + lo * 2 + id_range_off + ((cp - start_code) as usize) * 2;
        if addr + 2 > data.len() {
            return 0;
        }
        let raw_gid = read_u16_be(data, addr);
        if raw_gid == 0 {
            0
        } else {
            raw_gid.wrapping_add(id_delta as u16)
        }
    }
}

#[inline]
fn read_u16_be(data: &[u8], off: usize) -> u16 {
    u16::from_be_bytes([data[off], data[off + 1]])
}

#[inline]
fn read_i16_be(data: &[u8], off: usize) -> i16 {
    i16::from_be_bytes([data[off], data[off + 1]])
}

#[inline]
fn read_u32_be(data: &[u8], off: usize) -> u32 {
    u32::from_be_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]])
}

#[inline]
fn read_f2dot14(data: &[u8], off: usize) -> f32 {
    (read_i16_be(data, off) as f32) / 16384.0
}
