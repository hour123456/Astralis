//! Zero-allocation `.afnt` font atlas reader, O(log N) binary-search glyph lookup,
//! text measurement, and anti-aliased `0xAARRGGBB` alpha-blending text renderer.

use crate::fallback::FallbackFont8x16;
use crate::format::{
    read_u32_le, AfntHeader, AlphaFormat, FaceDescriptor, FontError, GlyphRecord,
    AFNT_FACE_ENTRY_SIZE, AFNT_GLYPH_ENTRY_SIZE,
};

/// Fast bit-exact `(x + 127) / 255` rounding for `x in 0..=65025` without hardware division.
#[inline]
pub const fn div255_round(x: u32) -> u32 {
    let t = x + 128;
    (t + (t >> 8)) >> 8
}

/// Blends an `0xAARRGGBB` foreground `src_argb` pixel with anti-aliased glyph `coverage` (`0..=255`)
/// over a `dst` `0xAARRGGBB` pixel using standard Porter-Duff source-over compositing.
#[inline]
pub const fn blend_argb(dst: u32, src_argb: u32, coverage: u8) -> u32 {
    if coverage == 0 {
        return dst;
    }
    let src_a = (src_argb >> 24) & 0xFF;
    let alpha = if coverage == 255 {
        src_a
    } else if src_a == 255 {
        coverage as u32
    } else {
        div255_round(src_a * (coverage as u32))
    };

    if alpha == 0 {
        return dst;
    }
    if alpha == 255 {
        return 0xFF00_0000 | (src_argb & 0x00FF_FFFF);
    }

    let inv = 255 - alpha;

    let sr = (src_argb >> 16) & 0xFF;
    let sg = (src_argb >> 8) & 0xFF;
    let sb = src_argb & 0xFF;

    let da = (dst >> 24) & 0xFF;
    let dr = (dst >> 16) & 0xFF;
    let dg = (dst >> 8) & 0xFF;
    let db = dst & 0xFF;

    let out_r = div255_round(sr * alpha + dr * inv);
    let out_g = div255_round(sg * alpha + dg * inv);
    let out_b = div255_round(sb * alpha + db * inv);
    let out_a = alpha + div255_round(da * inv);
    let out_a = if out_a > 255 { 255 } else { out_a };

    (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b
}

/// A single rasterized glyph looked up inside a [`FontAtlas`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Glyph<'a> {
    /// Unicode scalar codepoint (`char as u32`).
    pub codepoint: u32,
    /// Tight bitmap bounding box width in pixels.
    pub width: u8,
    /// Tight bitmap bounding box height in pixels.
    pub height: u8,
    /// Horizontal offset from pen X to bitmap left edge (pixels).
    pub bearing_x: i8,
    /// Vertical offset from baseline to bitmap top edge (positive upward, pixels).
    pub bearing_y: i8,
    /// Horizontal pen advance in pixels.
    pub advance: u16,
    /// Byte offset of this glyph's bitmap relative to its face's bitmap pool base.
    pub bitmap_offset: u32,
    /// Pixel encoding used by [`Self::bitmap_raw`].
    pub alpha_format: AlphaFormat,
    bitmap: &'a [u8],
}

impl<'a> Glyph<'a> {
    /// Returns `true` if this glyph has no inked bitmap pixels (e.g., ASCII space `' '`).
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// Returns the raw encoded bitmap bytes (`A8` or packed `A4`) backed directly by the atlas.
    #[inline]
    pub const fn bitmap_raw(&self) -> &'a [u8] {
        self.bitmap
    }

    /// Returns the 8-bit anti-aliased grayscale alpha (`0..=255`) at `(x, y)` within the glyph bitmap.
    #[inline]
    pub fn alpha_at(&self, x: u32, y: u32) -> u8 {
        if x >= self.width as u32 || y >= self.height as u32 {
            return 0;
        }
        let idx = (y as usize) * (self.width as usize) + (x as usize);
        self.alpha_format.read_pixel(self.bitmap, idx)
    }

    /// Expands this glyph's bitmap into caller-provided 8-bit grayscale slice `dst`
    /// (`dst.len()` must be at least `width * height`). Zero heap allocation.
    pub fn expand_to_a8(&self, dst: &mut [u8]) {
        let count = (self.width as usize) * (self.height as usize);
        let limit = count.min(dst.len());
        match self.alpha_format {
            AlphaFormat::A8 => {
                let copy_len = limit.min(self.bitmap.len());
                dst[..copy_len].copy_from_slice(&self.bitmap[..copy_len]);
            }
            AlphaFormat::A4 => {
                let mut i = 0;
                while i < limit {
                    let b = self.bitmap[i >> 1];
                    let hi = b >> 4;
                    dst[i] = (hi << 4) | hi;
                    if i + 1 < limit {
                        let lo = b & 0x0F;
                        dst[i + 1] = (lo << 4) | lo;
                    }
                    i += 2;
                }
            }
        }
    }

    /// Invokes `f(x, y, alpha_u8)` for every pixel in the glyph bitmap (row-major).
    #[inline]
    pub fn for_each_pixel<F>(&self, mut f: F)
    where
        F: FnMut(u32, u32, u8),
    {
        let w = self.width as usize;
        let h = self.height as usize;
        if w == 0 || h == 0 {
            return;
        }
        match self.alpha_format {
            AlphaFormat::A8 => {
                for y in 0..h {
                    let row = &self.bitmap[y * w..(y + 1) * w];
                    for (x, &alpha) in row.iter().enumerate() {
                        if alpha != 0 {
                            f(x as u32, y as u32, alpha);
                        }
                    }
                }
            }
            AlphaFormat::A4 => {
                let mut idx = 0usize;
                for y in 0..h {
                    for x in 0..w {
                        let byte = self.bitmap[idx >> 1];
                        let nibble = if (idx & 1) == 0 {
                            byte >> 4
                        } else {
                            byte & 0x0F
                        };
                        if nibble != 0 {
                            f(x as u32, y as u32, (nibble << 4) | nibble);
                        }
                        idx += 1;
                    }
                }
            }
        }
    }
}

/// A single pixel-size font face inside a [`FontAtlas`].
#[derive(Debug, Clone, Copy)]
pub struct FontFace<'a> {
    bytes: &'a [u8],
    header: AfntHeader,
    desc: FaceDescriptor,
}

impl<'a> FontFace<'a> {
    /// Nominal pixel size (em height) of this face (e.g., 14, 16, 22).
    #[inline]
    pub const fn size_px(&self) -> u16 {
        self.desc.size_px
    }

    /// Ascender in pixels above the baseline (positive upward).
    #[inline]
    pub const fn ascender(&self) -> i16 {
        self.desc.ascender
    }

    /// Descender in pixels below the baseline (typically negative).
    #[inline]
    pub const fn descender(&self) -> i16 {
        self.desc.descender
    }

    /// Recommended baseline-to-baseline vertical spacing in pixels.
    #[inline]
    pub const fn line_height(&self) -> u16 {
        self.desc.line_height
    }

    /// Default horizontal advance for fallback/missing glyphs in pixels.
    #[inline]
    pub const fn default_advance(&self) -> u16 {
        self.desc.default_advance
    }

    /// Number of sorted glyphs stored in this face.
    #[inline]
    pub const fn glyph_count(&self) -> usize {
        self.desc.glyph_count as usize
    }

    /// Pixel alpha encoding of this face.
    #[inline]
    pub const fn alpha_format(&self) -> AlphaFormat {
        self.header.alpha_format
    }

    /// Looks up a glyph by Unicode codepoint in O(log N) time via binary search.
    pub fn glyph_by_codepoint(&self, codepoint: u32) -> Option<Glyph<'a>> {
        let count = self.desc.glyph_count as usize;
        if count == 0 {
            return None;
        }
        let table_base = self.header.glyph_table_offset as usize
            + (self.desc.glyph_start_index as usize) * AFNT_GLYPH_ENTRY_SIZE;

        let mut lo = 0usize;
        let mut hi = count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let entry_off = table_base + mid * AFNT_GLYPH_ENTRY_SIZE;
            let mid_cp = read_u32_le(self.bytes, entry_off);
            if mid_cp < codepoint {
                lo = mid + 1;
            } else if mid_cp > codepoint {
                hi = mid;
            } else {
                let rec = GlyphRecord::parse_at(self.bytes, entry_off);
                let byte_len = self.header.alpha_format.bitmap_byte_len(rec.width, rec.height);
                let bitmap = if byte_len == 0 {
                    &[]
                } else {
                    let abs_off = self.header.bitmap_pool_offset as usize
                        + self.desc.bitmap_base_offset as usize
                        + rec.bitmap_offset as usize;
                    &self.bytes[abs_off..abs_off + byte_len]
                };
                return Some(Glyph {
                    codepoint: rec.codepoint,
                    width: rec.width,
                    height: rec.height,
                    bearing_x: rec.bearing_x,
                    bearing_y: rec.bearing_y,
                    advance: rec.advance,
                    bitmap_offset: rec.bitmap_offset,
                    alpha_format: self.header.alpha_format,
                    bitmap,
                });
            }
        }
        None
    }

    /// Looks up a glyph by `char` in O(log N) time via binary search.
    #[inline]
    pub fn glyph(&self, ch: char) -> Option<Glyph<'a>> {
        self.glyph_by_codepoint(ch as u32)
    }

    /// Returns fallback tofu-box dimensions `(box_w, box_h, advance)` for missing glyphs.
    #[inline]
    fn fallback_box_metrics(&self) -> (i32, i32, u32) {
        let adv = (self.desc.default_advance as i32).max((self.desc.size_px as i32 + 1) / 2).max(6);
        let box_w = (adv - 2).max(5);
        let box_h = ((self.desc.ascender as i32) * 4 / 5).max(7);
        (box_w, box_h, (box_w + 2) as u32)
    }

    /// Returns space advance width in pixels (used for `'\t'` tab stops).
    #[inline]
    fn space_advance(&self) -> u32 {
        self.glyph(' ')
            .map(|g| g.advance as u32)
            .unwrap_or_else(|| (self.desc.default_advance as u32).max(4))
            .max(1)
    }

    /// Measures `(width_px, height_px)` of `text` laid out with this face.
    ///
    /// Supports multi-line strings (`'\n'`) and 4-space tab stops (`'\t'`).
    pub fn measure_str(&self, text: &str) -> (u32, u32) {
        if text.is_empty() {
            return (0, 0);
        }
        let tab_w = self.space_advance().saturating_mul(4);
        let (_, _, fallback_adv) = self.fallback_box_metrics();

        let mut max_w = 0u32;
        let mut cur_w = 0u32;
        let mut lines = 1u32;

        for ch in text.chars() {
            match ch {
                '\r' => {}
                '\n' => {
                    if cur_w > max_w {
                        max_w = cur_w;
                    }
                    cur_w = 0;
                    lines += 1;
                }
                '\t' => {
                    cur_w = (cur_w / tab_w + 1) * tab_w;
                }
                _ => {
                    let adv = match self.glyph(ch) {
                        Some(g) => g.advance as u32,
                        None => fallback_adv,
                    };
                    cur_w = cur_w.saturating_add(adv);
                }
            }
        }
        if cur_w > max_w {
            max_w = cur_w;
        }
        (max_w, lines.saturating_mul(self.desc.line_height as u32))
    }

    /// Draws `text` starting at top-left `(x, y)` via callback `plot(px, py, alpha_u8)`.
    ///
    /// Unknown codepoints render as a clean hollow rectangular fallback box.
    /// Returns the measured `(width_px, height_px)` bounding dimensions of the laid-out text.
    pub fn draw_text_with<F>(&self, text: &str, x: i32, y: i32, mut plot: F) -> (u32, u32)
    where
        F: FnMut(i32, i32, u8),
    {
        if text.is_empty() {
            return (0, 0);
        }

        let line_h = self.desc.line_height as i32;
        let tab_w = (self.space_advance() * 4) as i32;
        let (box_w, box_h, fallback_adv) = self.fallback_box_metrics();
        let border = if self.desc.size_px >= 22 { 2 } else { 1 };

        let mut pen_x = x;
        let mut baseline_y = y.saturating_add(self.desc.ascender as i32);
        let mut max_w = 0u32;
        let mut lines = 1u32;

        for ch in text.chars() {
            match ch {
                '\r' => {}
                '\n' => {
                    let line_w = (pen_x - x).max(0) as u32;
                    if line_w > max_w {
                        max_w = line_w;
                    }
                    pen_x = x;
                    baseline_y = baseline_y.saturating_add(line_h);
                    lines += 1;
                }
                '\t' => {
                    let rel = (pen_x - x).max(0);
                    pen_x = x + (rel / tab_w + 1) * tab_w;
                }
                _ => {
                    if let Some(glyph) = self.glyph(ch) {
                        let gx = pen_x.saturating_add(glyph.bearing_x as i32);
                        let gy = baseline_y.saturating_sub(glyph.bearing_y as i32);
                        glyph.for_each_pixel(|px, py, alpha| {
                            plot(gx + px as i32, gy + py as i32, alpha);
                        });
                        pen_x = pen_x.saturating_add(glyph.advance as i32);
                    } else {
                        // Crisp hollow fallback rectangle for unknown glyphs.
                        let bx = pen_x + 1;
                        let by = baseline_y - box_h;
                        for ry in 0..box_h {
                            for rx in 0..box_w {
                                let on_edge = rx < border
                                    || rx >= box_w - border
                                    || ry < border
                                    || ry >= box_h - border;
                                if on_edge {
                                    plot(bx + rx, by + ry, 255);
                                }
                            }
                        }
                        pen_x = pen_x.saturating_add(fallback_adv as i32);
                    }
                }
            }
        }

        let line_w = (pen_x - x).max(0) as u32;
        if line_w > max_w {
            max_w = line_w;
        }
        (max_w, lines.saturating_mul(self.desc.line_height as u32))
    }

    /// Alpha-blends `text` directly onto an `0xAARRGGBB` pixel framebuffer slice.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &self,
        fb: &mut [u32],
        fb_width: usize,
        fb_height: usize,
        stride: usize,
        x: i32,
        y: i32,
        text: &str,
        color_argb: u32,
    ) -> (u32, u32) {
        self.draw_text_with(text, x, y, |px, py, alpha| {
            if px >= 0 && py >= 0 {
                let ux = px as usize;
                let uy = py as usize;
                if ux < fb_width && uy < fb_height {
                    if let Some(idx) = uy.checked_mul(stride).and_then(|r| r.checked_add(ux)) {
                        if idx < fb.len() {
                            fb[idx] = blend_argb(fb[idx], color_argb, alpha);
                        }
                    }
                }
            }
        })
    }

    /// Alpha-blends `text` onto an `0xAARRGGBB` framebuffer clipped to `(clip_x, clip_y, clip_w, clip_h)`.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_clipped(
        &self,
        fb: &mut [u32],
        fb_width: usize,
        fb_height: usize,
        stride: usize,
        clip_x: i32,
        clip_y: i32,
        clip_w: u32,
        clip_h: u32,
        x: i32,
        y: i32,
        text: &str,
        color_argb: u32,
    ) -> (u32, u32) {
        let cx0 = clip_x.max(0);
        let cy0 = clip_y.max(0);
        let cx1 = clip_x.saturating_add(clip_w as i32).min(fb_width as i32);
        let cy1 = clip_y.saturating_add(clip_h as i32).min(fb_height as i32);
        if cx0 >= cx1 || cy0 >= cy1 {
            return self.measure_str(text);
        }
        self.draw_text_with(text, x, y, |px, py, alpha| {
            if px >= cx0 && px < cx1 && py >= cy0 && py < cy1 {
                let idx = (py as usize) * stride + (px as usize);
                if idx < fb.len() {
                    fb[idx] = blend_argb(fb[idx], color_argb, alpha);
                }
            }
        })
    }
}

/// Iterator over all pixel-size [`FontFace`] entries inside a [`FontAtlas`].
#[derive(Debug, Clone)]
pub struct FaceIter<'a> {
    atlas: FontAtlas<'a>,
    index: usize,
}

impl<'a> Iterator for FaceIter<'a> {
    type Item = FontFace<'a>;

    fn next(&mut self) -> Option<Self::Item> {
        let face = self.atlas.face_at(self.index)?;
        self.index += 1;
        Some(face)
    }

    fn size_hint(&self) -> (usize, Option<usize>) {
        let rem = self.atlas.face_count().saturating_sub(self.index);
        (rem, Some(rem))
    }
}

impl<'a> ExactSizeIterator for FaceIter<'a> {}

/// Zero-allocation, validated reader over a baked `.afnt` font atlas byte slice.
#[derive(Debug, Clone, Copy)]
pub struct FontAtlas<'a> {
    bytes: &'a [u8],
    header: AfntHeader,
}

impl<'a> FontAtlas<'a> {
    /// Parses and validates an `.afnt` v1 binary font atlas from `bytes` without heap allocation.
    ///
    /// Passing a `&'static [u8]` slice (e.g. `include_bytes!(...)` or an initrd mapping)
    /// yields `Result<FontAtlas<'static>, FontError>`.
    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, FontError> {
        let header = AfntHeader::parse(bytes)?;

        // Validate every face descriptor and glyph index entry up front so all
        // subsequent O(log N) lookups and pixel reads are guaranteed bounds-safe.
        let mut prev_size_px = 0u16;
        for i in 0..(header.size_count as usize) {
            let face_off = header.size_table_offset as usize + i * AFNT_FACE_ENTRY_SIZE;
            let fd = FaceDescriptor::parse_at(bytes, face_off);
            if fd.size_px == 0 || fd.line_height == 0 {
                return Err(FontError::InvalidFaceMetrics);
            }
            if i > 0 && fd.size_px <= prev_size_px {
                return Err(FontError::UnsortedFaces);
            }
            prev_size_px = fd.size_px;

            let glyph_end = fd
                .glyph_start_index
                .checked_add(fd.glyph_count)
                .ok_or(FontError::OutOfBounds)?;
            if glyph_end > header.total_glyphs {
                return Err(FontError::OutOfBounds);
            }
            if fd.bitmap_base_offset > header.bitmap_pool_size {
                return Err(FontError::OutOfBounds);
            }

            let mut prev_cp = 0u32;
            for g in 0..(fd.glyph_count as usize) {
                let g_off = header.glyph_table_offset as usize
                    + (fd.glyph_start_index as usize + g) * AFNT_GLYPH_ENTRY_SIZE;
                let rec = GlyphRecord::parse_at(bytes, g_off);
                if g > 0 && rec.codepoint <= prev_cp {
                    return Err(FontError::UnsortedGlyphs);
                }
                prev_cp = rec.codepoint;

                let byte_len = header.alpha_format.bitmap_byte_len(rec.width, rec.height);
                if byte_len > 0 {
                    let end = (fd.bitmap_base_offset as usize)
                        .checked_add(rec.bitmap_offset as usize)
                        .and_then(|v| v.checked_add(byte_len))
                        .ok_or(FontError::OutOfBounds)?;
                    if end > header.bitmap_pool_size as usize {
                        return Err(FontError::OutOfBounds);
                    }
                }
            }
        }

        Ok(Self { bytes, header })
    }

    /// Returns the decoded `.afnt` file header.
    #[inline]
    pub const fn header(&self) -> AfntHeader {
        self.header
    }

    /// Returns the alpha pixel encoding of this atlas (`A8` or `A4`).
    #[inline]
    pub const fn alpha_format(&self) -> AlphaFormat {
        self.header.alpha_format
    }

    /// Returns the number of pixel-size faces present in this atlas.
    #[inline]
    pub const fn face_count(&self) -> usize {
        self.header.size_count as usize
    }

    /// Returns the total number of glyphs stored across all faces.
    #[inline]
    pub const fn total_glyphs(&self) -> usize {
        self.header.total_glyphs as usize
    }

    /// Returns the face at index `index` (`0..self.face_count()`).
    pub fn face_at(&self, index: usize) -> Option<FontFace<'a>> {
        if index >= self.face_count() {
            return None;
        }
        let off = self.header.size_table_offset as usize + index * AFNT_FACE_ENTRY_SIZE;
        let desc = FaceDescriptor::parse_at(self.bytes, off);
        Some(FontFace {
            bytes: self.bytes,
            header: self.header,
            desc,
        })
    }

    /// Iterates over all faces in ascending `size_px` order.
    #[inline]
    pub fn faces(&self) -> FaceIter<'a> {
        FaceIter {
            atlas: *self,
            index: 0,
        }
    }

    /// Returns the face matching `size_px` exactly, if present.
    pub fn face_exact(&self, size_px: u16) -> Option<FontFace<'a>> {
        let mut lo = 0usize;
        let mut hi = self.face_count();
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let face = self.face_at(mid)?;
            if face.size_px() < size_px {
                lo = mid + 1;
            } else if face.size_px() > size_px {
                hi = mid;
            } else {
                return Some(face);
            }
        }
        None
    }

    /// Returns the face matching `size_px`, or the nearest available size if `size_px` is not exact.
    pub fn face(&self, size_px: u16) -> FontFace<'a> {
        let mut best = self
            .face_at(0)
            .expect("validated FontAtlas always contains at least one face");
        let mut best_diff = best.size_px().abs_diff(size_px);

        for i in 1..self.face_count() {
            let cand = self.face_at(i).unwrap();
            let diff = cand.size_px().abs_diff(size_px);
            if diff < best_diff || (diff == best_diff && cand.size_px() > best.size_px()) {
                best = cand;
                best_diff = diff;
            }
        }
        best
    }

    /// Looks up `ch` at `size_px` (using the exact or nearest face) via O(log N) binary search.
    #[inline]
    pub fn glyph(&self, size_px: u16, ch: char) -> Option<Glyph<'a>> {
        self.face(size_px).glyph(ch)
    }

    /// Looks up `ch` at an exact `size_px` face only, returning `None` if either the size or glyph is absent.
    #[inline]
    pub fn glyph_exact(&self, size_px: u16, ch: char) -> Option<Glyph<'a>> {
        self.face_exact(size_px)?.glyph(ch)
    }

    /// Returns recommended line height in pixels for `size_px`.
    #[inline]
    pub fn line_height(&self, size_px: u16) -> u32 {
        self.face(size_px).line_height() as u32
    }

    /// Returns ascender in pixels above baseline for `size_px`.
    #[inline]
    pub fn ascender(&self, size_px: u16) -> i32 {
        self.face(size_px).ascender() as i32
    }

    /// Returns descender in pixels below baseline for `size_px`.
    #[inline]
    pub fn descender(&self, size_px: u16) -> i32 {
        self.face(size_px).descender() as i32
    }

    /// Measures `(width_px, height_px)` of `text` at `size_px`.
    #[inline]
    pub fn measure_str(&self, size_px: u16, text: &str) -> (u32, u32) {
        self.face(size_px).measure_str(text)
    }

    /// Draws `text` at `(x, y)` using pixel callback `plot(px, py, alpha_u8)`.
    #[inline]
    pub fn draw_text_with<F>(
        &self,
        size_px: u16,
        text: &str,
        x: i32,
        y: i32,
        plot: F,
    ) -> (u32, u32)
    where
        F: FnMut(i32, i32, u8),
    {
        self.face(size_px).draw_text_with(text, x, y, plot)
    }

    /// Alpha-blends `text` onto an `0xAARRGGBB` pixel framebuffer slice.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn draw_text(
        &self,
        fb: &mut [u32],
        fb_width: usize,
        fb_height: usize,
        stride: usize,
        size_px: u16,
        x: i32,
        y: i32,
        text: &str,
        color_argb: u32,
    ) -> (u32, u32) {
        self.face(size_px)
            .draw_text(fb, fb_width, fb_height, stride, x, y, text, color_argb)
    }

    /// Alpha-blends `text` onto an `0xAARRGGBB` framebuffer clipped to `(clip_x, clip_y, clip_w, clip_h)`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub fn draw_text_clipped(
        &self,
        fb: &mut [u32],
        fb_width: usize,
        fb_height: usize,
        stride: usize,
        clip_x: i32,
        clip_y: i32,
        clip_w: u32,
        clip_h: u32,
        size_px: u16,
        x: i32,
        y: i32,
        text: &str,
        color_argb: u32,
    ) -> (u32, u32) {
        self.face(size_px).draw_text_clipped(
            fb, fb_width, fb_height, stride, clip_x, clip_y, clip_w, clip_h, x, y, text, color_argb,
        )
    }

    /// Draws `text` with a soft drop shadow (ideal for Aero Glass titlebars and desktop icons).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_shadow(
        &self,
        fb: &mut [u32],
        fb_width: usize,
        fb_height: usize,
        stride: usize,
        size_px: u16,
        x: i32,
        y: i32,
        text: &str,
        color_argb: u32,
        shadow_argb: u32,
        shadow_dx: i32,
        shadow_dy: i32,
    ) -> (u32, u32) {
        let face = self.face(size_px);
        face.draw_text(
            fb,
            fb_width,
            fb_height,
            stride,
            x.saturating_add(shadow_dx),
            y.saturating_add(shadow_dy),
            text,
            shadow_argb,
        );
        face.draw_text(fb, fb_width, fb_height, stride, x, y, text, color_argb)
    }
}

/// High-level text renderer that transparently uses a loaded [`FontAtlas`] when available
/// and falls back to the built-in [`FallbackFont8x16`] before the atlas is loaded.
#[derive(Debug, Clone, Copy)]
pub enum FontRenderer<'a> {
    Atlas(FontAtlas<'a>),
    Fallback,
}

impl<'a> Default for FontRenderer<'a> {
    fn default() -> Self {
        Self::Fallback
    }
}

impl<'a> FontRenderer<'a> {
    /// Creates a renderer backed by a validated `.afnt` atlas.
    #[inline]
    pub const fn from_atlas(atlas: FontAtlas<'a>) -> Self {
        Self::Atlas(atlas)
    }

    /// Creates a renderer using only the built-in 8x16 ASCII fallback font.
    #[inline]
    pub const fn fallback() -> Self {
        Self::Fallback
    }

    /// Attempts to parse `bytes` as a [`FontAtlas`], falling back gracefully to 8x16 ASCII on error.
    pub fn from_bytes_or_fallback(bytes: &'a [u8]) -> Self {
        match FontAtlas::from_bytes(bytes) {
            Ok(atlas) => Self::Atlas(atlas),
            Err(_) => Self::Fallback,
        }
    }

    /// Returns `true` if a baked `.afnt` font atlas is currently loaded.
    #[inline]
    pub const fn has_atlas(&self) -> bool {
        matches!(self, Self::Atlas(_))
    }

    /// Maps a requested pixel size to an integer scale for the 8x16 fallback font.
    #[inline]
    const fn fallback_scale(size_px: u16) -> u32 {
        if size_px >= 24 {
            2
        } else {
            1
        }
    }

    /// Measures `(width_px, height_px)` of `text` at `size_px`.
    pub fn measure_str(&self, size_px: u16, text: &str) -> (u32, u32) {
        match self {
            Self::Atlas(atlas) => atlas.measure_str(size_px, text),
            Self::Fallback => FallbackFont8x16::measure_str_scaled(text, Self::fallback_scale(size_px)),
        }
    }

    /// Draws `text` at `(x, y)` through pixel callback `plot(px, py, alpha_u8)`.
    pub fn draw_text_with<F>(
        &self,
        size_px: u16,
        text: &str,
        x: i32,
        y: i32,
        plot: F,
    ) -> (u32, u32)
    where
        F: FnMut(i32, i32, u8),
    {
        match self {
            Self::Atlas(atlas) => atlas.draw_text_with(size_px, text, x, y, plot),
            Self::Fallback => {
                FallbackFont8x16::draw_text_with_scaled(text, x, y, Self::fallback_scale(size_px), plot)
            }
        }
    }

    /// Draws `text` onto an `0xAARRGGBB` pixel framebuffer slice.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &self,
        fb: &mut [u32],
        fb_width: usize,
        fb_height: usize,
        stride: usize,
        size_px: u16,
        x: i32,
        y: i32,
        text: &str,
        color_argb: u32,
    ) -> (u32, u32) {
        match self {
            Self::Atlas(atlas) => {
                atlas.draw_text(fb, fb_width, fb_height, stride, size_px, x, y, text, color_argb)
            }
            Self::Fallback => FallbackFont8x16::draw_text_scaled(
                fb,
                fb_width,
                fb_height,
                stride,
                x,
                y,
                Self::fallback_scale(size_px),
                text,
                color_argb,
            ),
        }
    }
}
