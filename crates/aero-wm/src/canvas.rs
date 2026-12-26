//! 2D integer-math ARGB (`0xAARRGGBB`) drawing canvas, clipping rectangle,
//! anti-aliased rounded primitives, gradients, Xiaolin Wu lines, and glowing Aero text.

use alloc::vec;
use astralis_abi::DirtyRect;
use astralis_font::{blend_argb, div255_round, FontRenderer};

// ============================================================================
// Color Math Utilities (Pure Integer)
// ============================================================================

/// Packs 8-bit `(a, r, g, b)` channels into `0xAARRGGBB`.
#[inline]
pub const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Packs opaque `(r, g, b)` channels into `0xFFRRGGBB`.
#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    0xFF00_0000 | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

/// Extracts the alpha byte from `0xAARRGGBB`.
#[inline]
pub const fn alpha_of(c: u32) -> u8 {
    ((c >> 24) & 0xFF) as u8
}

/// Extracts the red byte from `0xAARRGGBB`.
#[inline]
pub const fn red_of(c: u32) -> u8 {
    ((c >> 16) & 0xFF) as u8
}

/// Extracts the green byte from `0xAARRGGBB`.
#[inline]
pub const fn green_of(c: u32) -> u8 {
    ((c >> 8) & 0xFF) as u8
}

/// Extracts the blue byte from `0xAARRGGBB`.
#[inline]
pub const fn blue_of(c: u32) -> u8 {
    (c & 0xFF) as u8
}

/// Replaces the alpha channel of `c` with `a`.
#[inline]
pub const fn with_alpha(c: u32, a: u8) -> u32 {
    ((a as u32) << 24) | (c & 0x00FF_FFFF)
}

/// Multiplies the alpha channel of `c` by `factor / 255`.
#[inline]
pub const fn scale_alpha(c: u32, factor: u8) -> u32 {
    let a = div255_round(((c >> 24) & 0xFF) * (factor as u32));
    (a << 24) | (c & 0x00FF_FFFF)
}

/// Linearly interpolates all 4 channels between `c0` (`t = 0`) and `c1` (`t = 255`).
#[inline]
pub const fn lerp_color(c0: u32, c1: u32, t: u8) -> u32 {
    if t == 0 {
        return c0;
    }
    if t == 255 {
        return c1;
    }
    let tu = t as u32;
    let inv = 255 - tu;
    let a = div255_round(((c0 >> 24) & 0xFF) * inv + ((c1 >> 24) & 0xFF) * tu);
    let r = div255_round(((c0 >> 16) & 0xFF) * inv + ((c1 >> 16) & 0xFF) * tu);
    let g = div255_round(((c0 >> 8) & 0xFF) * inv + ((c1 >> 8) & 0xFF) * tu);
    let b = div255_round((c0 & 0xFF) * inv + (c1 & 0xFF) * tu);
    (a << 24) | (r << 16) | (g << 8) | b
}

/// Linearly interpolates between `c0` and `c1` by fraction `num / den`.
#[inline]
pub const fn lerp_color_frac(c0: u32, c1: u32, num: u32, den: u32) -> u32 {
    if den == 0 || num == 0 {
        return c0;
    }
    if num >= den {
        return c1;
    }
    let t = (((num as u64) * 255 + (den as u64 / 2)) / (den as u64)) as u8;
    lerp_color(c0, c1, t)
}

/// Mixes `c` towards white by `amount` (`0..=255`), preserving alpha.
#[inline]
pub const fn lighten(c: u32, amount: u8) -> u32 {
    with_alpha(lerp_color(c, 0xFFFF_FFFF, amount), alpha_of(c))
}

/// Mixes `c` towards black by `amount` (`0..=255`), preserving alpha.
#[inline]
pub const fn darken(c: u32, amount: u8) -> u32 {
    with_alpha(lerp_color(c, 0xFF00_0000, amount), alpha_of(c))
}

/// Standard Porter-Duff source-over compositing of `src` (`0xAARRGGBB`) over `dst`.
#[inline]
pub const fn blend_over(dst: u32, src: u32) -> u32 {
    blend_argb(dst, src, 255)
}

/// Exact integer square root `floor(sqrt(n))` with zero floating-point instructions.
#[inline]
pub const fn isqrt_u64(n: u64) -> u64 {
    if n < 2 {
        return n;
    }
    let shift = (64 - n.leading_zeros() + 1) >> 1;
    let mut x = 1u64 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

#[inline]
const fn clamp_i64_to_i32(v: i64) -> i32 {
    if v < i32::MIN as i64 {
        i32::MIN
    } else if v > i32::MAX as i64 {
        i32::MAX
    } else {
        v as i32
    }
}

// ============================================================================
// Rect
// ============================================================================

/// Axis-aligned integer rectangle with signed top-left origin and unsigned dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    /// Empty zero-sized rectangle at origin.
    pub const EMPTY: Self = Self {
        x: 0,
        y: 0,
        w: 0,
        h: 0,
    };

    /// Creates a new rectangle.
    #[inline]
    pub const fn new(x: i32, y: i32, w: u32, h: u32) -> Self {
        Self { x, y, w, h }
    }

    /// Creates a rectangle from left, top, right (exclusive), and bottom (exclusive) edges.
    #[inline]
    pub const fn from_ltrb(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        if right <= left || bottom <= top {
            return Self::EMPTY;
        }
        let w = (right as i64 - left as i64) as u32;
        let h = (bottom as i64 - top as i64) as u32;
        Self {
            x: left,
            y: top,
            w,
            h,
        }
    }

    /// Returns `true` if either width or height is zero.
    #[inline]
    pub const fn is_empty(self) -> bool {
        self.w == 0 || self.h == 0
    }

    /// Exclusive right edge coordinate (`x + w`, saturating into `i32`).
    #[inline]
    pub const fn right(self) -> i32 {
        clamp_i64_to_i32(self.x as i64 + self.w as i64)
    }

    /// Exclusive bottom edge coordinate (`y + h`, saturating into `i32`).
    #[inline]
    pub const fn bottom(self) -> i32 {
        clamp_i64_to_i32(self.y as i64 + self.h as i64)
    }

    /// Returns `true` if point `(px, py)` lies inside this rectangle.
    #[inline]
    pub const fn contains(self, px: i32, py: i32) -> bool {
        if self.is_empty() {
            return false;
        }
        let px64 = px as i64;
        let py64 = py as i64;
        let x0 = self.x as i64;
        let y0 = self.y as i64;
        px64 >= x0
            && px64 < x0 + self.w as i64
            && py64 >= y0
            && py64 < y0 + self.h as i64
    }

    /// Returns `true` if `self` and `other` overlap with non-zero area.
    #[inline]
    pub const fn intersects(self, other: Self) -> bool {
        !self.intersect(other).is_empty()
    }

    /// Returns the intersection of `self` and `other`, or [`Rect::EMPTY`] if disjoint.
    #[inline]
    pub const fn intersect(self, other: Self) -> Self {
        if self.is_empty() || other.is_empty() {
            return Self::EMPTY;
        }
        let ax0 = self.x as i64;
        let ay0 = self.y as i64;
        let ax1 = ax0 + self.w as i64;
        let ay1 = ay0 + self.h as i64;

        let bx0 = other.x as i64;
        let by0 = other.y as i64;
        let bx1 = bx0 + other.w as i64;
        let by1 = by0 + other.h as i64;

        let x0 = if ax0 > bx0 { ax0 } else { bx0 };
        let y0 = if ay0 > by0 { ay0 } else { by0 };
        let x1 = if ax1 < bx1 { ax1 } else { bx1 };
        let y1 = if ay1 < by1 { ay1 } else { by1 };

        if x1 <= x0 || y1 <= y0 {
            return Self::EMPTY;
        }
        Self {
            x: clamp_i64_to_i32(x0),
            y: clamp_i64_to_i32(y0),
            w: (x1 - x0) as u32,
            h: (y1 - y0) as u32,
        }
    }

    /// Returns the smallest rectangle containing both `self` and `other`.
    /// Empty rectangles act as identity elements.
    #[inline]
    pub const fn union(self, other: Self) -> Self {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return self;
        }
        let ax0 = self.x as i64;
        let ay0 = self.y as i64;
        let ax1 = ax0 + self.w as i64;
        let ay1 = ay0 + self.h as i64;

        let bx0 = other.x as i64;
        let by0 = other.y as i64;
        let bx1 = bx0 + other.w as i64;
        let by1 = by0 + other.h as i64;

        let x0 = if ax0 < bx0 { ax0 } else { bx0 };
        let y0 = if ay0 < by0 { ay0 } else { by0 };
        let x1 = if ax1 > bx1 { ax1 } else { bx1 };
        let y1 = if ay1 > by1 { ay1 } else { by1 };

        let w = x1 - x0;
        let h = y1 - y0;
        Self {
            x: clamp_i64_to_i32(x0),
            y: clamp_i64_to_i32(y0),
            w: if w > u32::MAX as i64 { u32::MAX } else { w as u32 },
            h: if h > u32::MAX as i64 { u32::MAX } else { h as u32 },
        }
    }

    /// Shrinks this rectangle inward by `dx` horizontally and `dy` vertically on each side.
    /// Negative `dx`/`dy` expands outward. Returns [`Rect::EMPTY`] if collapsed.
    #[inline]
    pub const fn inset(self, dx: i32, dy: i32) -> Self {
        let x0 = self.x as i64 + dx as i64;
        let y0 = self.y as i64 + dy as i64;
        let x1 = self.x as i64 + self.w as i64 - dx as i64;
        let y1 = self.y as i64 + self.h as i64 - dy as i64;
        if x1 <= x0 || y1 <= y0 {
            return Self::EMPTY;
        }
        let w = x1 - x0;
        let h = y1 - y0;
        Self {
            x: clamp_i64_to_i32(x0),
            y: clamp_i64_to_i32(y0),
            w: if w > u32::MAX as i64 { u32::MAX } else { w as u32 },
            h: if h > u32::MAX as i64 { u32::MAX } else { h as u32 },
        }
    }

    /// Expands this rectangle outward by `dx` horizontally and `dy` vertically on each side.
    #[inline]
    pub const fn outset(self, dx: i32, dy: i32) -> Self {
        self.inset(dx.saturating_neg(), dy.saturating_neg())
    }

    /// Translates this rectangle by `(dx, dy)`.
    #[inline]
    pub const fn translate(self, dx: i32, dy: i32) -> Self {
        Self {
            x: self.x.saturating_add(dx),
            y: self.y.saturating_add(dy),
            w: self.w,
            h: self.h,
        }
    }

    /// Area in pixels.
    #[inline]
    pub const fn area(self) -> u64 {
        (self.w as u64).saturating_mul(self.h as u64)
    }

    /// Clamps this rectangle to `(0, 0, screen_w, screen_h)` and converts to [`DirtyRect`].
    #[inline]
    pub const fn to_dirty_rect(self, screen_w: u32, screen_h: u32) -> Option<DirtyRect> {
        let clipped = self.intersect(Rect::new(0, 0, screen_w, screen_h));
        if clipped.is_empty() {
            None
        } else {
            Some(DirtyRect::new(
                clipped.x as u32,
                clipped.y as u32,
                clipped.w,
                clipped.h,
            ))
        }
    }

    /// Converts an [`astralis_abi::DirtyRect`] into a [`Rect`].
    #[inline]
    pub const fn from_dirty_rect(d: DirtyRect) -> Self {
        Self::new(d.x as i32, d.y as i32, d.width, d.height)
    }
}

// ============================================================================
// Corner Anti-Aliasing Helper (Fixed-Point 1/16th Pixel Signed Distance)
// ============================================================================

/// Returns anti-aliased fill coverage (`0..=255`) for a pixel at offset `(dx_edge, dy_edge)`
/// inside a corner box of radius `r` (where `0 <= dx_edge < r` and `0 <= dy_edge < r`,
/// with `(0, 0)` being the outermost corner pixel).
#[inline]
pub(crate) const fn corner_fill_coverage(dx_edge: u32, dy_edge: u32, r: u32) -> u8 {
    if r == 0 {
        return 255;
    }
    // Pixel center distance from circle center in 1/16th pixel units:
    // dist = (r - 0.5 - d) * 16 = (2*(r - d) - 1) * 8
    let cx = (2 * (r - dx_edge) - 1) as u64 * 8;
    let cy = (2 * (r - dy_edge) - 1) as u64 * 8;
    let dist = isqrt_u64(cx * cx + cy * cy) as i64;
    let r16 = (r as i64) * 16;
    let signed = r16 - dist;
    if signed >= 8 {
        255
    } else if signed <= -8 {
        0
    } else {
        (((signed + 8) * 255 + 8) / 16) as u8
    }
}

/// Returns anti-aliased 1px inward border coverage (`0..=255`) for a corner pixel
/// at `(dx_edge, dy_edge)` inside a corner box of radius `r`.
#[inline]
const fn corner_stroke_coverage(dx_edge: u32, dy_edge: u32, r: u32) -> u8 {
    if r == 0 {
        return 255;
    }
    let cx = (2 * (r - dx_edge) - 1) as u64 * 8;
    let cy = (2 * (r - dy_edge) - 1) as u64 * 8;
    let dist = isqrt_u64(cx * cx + cy * cy) as i64;
    // 1px stroke ring centerline is at radius - 0.5px = r*16 - 8.
    let ring_center = (r as i64) * 16 - 8;
    let delta = (dist - ring_center).abs();
    if delta >= 16 {
        0
    } else if delta == 0 {
        255
    } else {
        (((16 - delta) * 255 + 8) / 16) as u8
    }
}

/// Computes fill coverage (`0..=255`) at `(px, py)` inside rounded rect `rect` with per-corner radii.
#[inline]
pub(crate) fn rounded_rect_coverage_corners(
    rect: Rect,
    px: i32,
    py: i32,
    r_tl: u32,
    r_tr: u32,
    r_br: u32,
    r_bl: u32,
) -> u8 {
    if !rect.contains(px, py) {
        return 0;
    }
    let lx = (px - rect.x) as u32;
    let ly = (py - rect.y) as u32;
    let rx = rect.w - 1 - lx;
    let ry = rect.h - 1 - ly;

    if r_tl > 0 && lx < r_tl && ly < r_tl {
        return corner_fill_coverage(lx, ly, r_tl);
    }
    if r_tr > 0 && rx < r_tr && ly < r_tr {
        return corner_fill_coverage(rx, ly, r_tr);
    }
    if r_bl > 0 && lx < r_bl && ry < r_bl {
        return corner_fill_coverage(lx, ry, r_bl);
    }
    if r_br > 0 && rx < r_br && ry < r_br {
        return corner_fill_coverage(rx, ry, r_br);
    }
    255
}

// ============================================================================
// Canvas
// ============================================================================

/// Fast clipped 2D drawing surface over an `0xAARRGGBB` pixel framebuffer slice.
pub struct Canvas<'a> {
    buf: &'a mut [u32],
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub clip: Rect,
}

impl<'a> Canvas<'a> {
    /// Wraps a mutable `0xAARRGGBB` pixel slice with dimensions `(width, height)` and row `stride` (in pixels).
    pub fn new(buf: &'a mut [u32], width: u32, height: u32, stride: usize) -> Self {
        let safe_stride = if stride == 0 { width as usize } else { stride };
        let max_rows = buf
            .len()
            .checked_div(safe_stride)
            .map_or(0, |r| r.min(height as usize) as u32);
        let safe_w = width.min(safe_stride as u32);
        Self {
            buf,
            width: safe_w,
            height: max_rows,
            stride: safe_stride,
            clip: Rect::new(0, 0, safe_w, max_rows),
        }
    }

    /// Convenience constructor for tightly packed buffers where `stride == width`.
    #[inline]
    pub fn from_tight(buf: &'a mut [u32], width: u32, height: u32) -> Self {
        Self::new(buf, width, height, width as usize)
    }

    #[inline]
    pub const fn width(&self) -> u32 {
        self.width
    }

    #[inline]
    pub const fn height(&self) -> u32 {
        self.height
    }

    #[inline]
    pub const fn stride(&self) -> usize {
        self.stride
    }

    #[inline]
    pub const fn bounds(&self) -> Rect {
        Rect::new(0, 0, self.width, self.height)
    }

    #[inline]
    pub const fn clip(&self) -> Rect {
        self.clip
    }

    /// Effective clip rectangle guaranteed to lie inside canvas bounds.
    #[inline]
    pub const fn effective_clip(&self) -> Rect {
        self.clip.intersect(self.bounds())
    }

    /// Sets the active clipping rectangle (clamped to canvas bounds).
    #[inline]
    pub fn set_clip(&mut self, rect: Rect) {
        self.clip = rect.intersect(self.bounds());
    }

    /// Intersects the current clipping rectangle with `rect`, returning the previous clip.
    #[inline]
    pub fn push_clip(&mut self, rect: Rect) -> Rect {
        let prev = self.clip;
        self.clip = self.effective_clip().intersect(rect);
        prev
    }

    /// Resets the clipping rectangle to the entire canvas.
    #[inline]
    pub fn reset_clip(&mut self) {
        self.clip = self.bounds();
    }

    /// Runs `f` with the clipping rectangle narrowed to `rect`, restoring the prior clip afterwards.
    #[inline]
    pub fn with_clip<R, F: FnOnce(&mut Self) -> R>(&mut self, rect: Rect, f: F) -> R {
        let prev = self.push_clip(rect);
        let result = f(self);
        self.clip = prev;
        result
    }

    /// Immutable access to the underlying framebuffer slice.
    #[inline]
    pub fn pixels(&self) -> &[u32] {
        self.buf
    }

    /// Mutable access to the underlying framebuffer slice.
    #[inline]
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        self.buf
    }

    /// Reads the pixel at `(x, y)` or returns `0` if out of canvas bounds.
    #[inline]
    pub fn get_pixel(&self, x: i32, y: i32) -> u32 {
        if x < 0 || y < 0 || x as u32 >= self.width || y as u32 >= self.height {
            return 0;
        }
        let idx = (y as usize) * self.stride + (x as usize);
        if idx < self.buf.len() {
            self.buf[idx]
        } else {
            0
        }
    }

    /// Writes `color` directly (without alpha blending) if `(x, y)` is inside the active clip.
    #[inline]
    pub fn put_pixel_opaque(&mut self, x: i32, y: i32, color: u32) {
        let clip = self.effective_clip();
        if !clip.contains(x, y) {
            return;
        }
        let idx = (y as usize) * self.stride + (x as usize);
        if idx < self.buf.len() {
            self.buf[idx] = color;
        }
    }

    /// Alpha-blends `color` (`0xAARRGGBB`) over the pixel at `(x, y)` respecting the active clip.
    #[inline]
    pub fn put_pixel_alpha(&mut self, x: i32, y: i32, color: u32) {
        let a = alpha_of(color);
        if a == 0 {
            return;
        }
        let clip = self.effective_clip();
        if !clip.contains(x, y) {
            return;
        }
        let idx = (y as usize) * self.stride + (x as usize);
        if idx < self.buf.len() {
            if a == 255 {
                self.buf[idx] = color;
            } else {
                self.buf[idx] = blend_argb(self.buf[idx], color, 255);
            }
        }
    }

    /// Alpha-blends `color` scaled by anti-aliased `coverage` (`0..=255`) at `(x, y)`.
    #[inline]
    pub fn put_pixel_cov(&mut self, x: i32, y: i32, color: u32, coverage: u8) {
        if coverage == 0 || alpha_of(color) == 0 {
            return;
        }
        let clip = self.effective_clip();
        if !clip.contains(x, y) {
            return;
        }
        let idx = (y as usize) * self.stride + (x as usize);
        if idx < self.buf.len() {
            self.buf[idx] = blend_argb(self.buf[idx], color, coverage);
        }
    }

    /// Clears the clipped region with `color` (opaque write).
    pub fn clear(&mut self, color: u32) {
        let clip = self.effective_clip();
        if clip.is_empty() {
            return;
        }
        let x0 = clip.x as usize;
        let x1 = x0 + clip.w as usize;
        for y in clip.y..clip.bottom() {
            let row_start = (y as usize) * self.stride + x0;
            let row_end = (y as usize) * self.stride + x1;
            if row_end <= self.buf.len() {
                self.buf[row_start..row_end].fill(color);
            }
        }
    }

    /// Fills `rect` with `color` (fast solid fill when opaque; alpha-blended when translucent).
    pub fn fill_rect(&mut self, rect: Rect, color: u32) {
        let a = alpha_of(color);
        if a == 0 {
            return;
        }
        if a < 255 {
            self.fill_rect_alpha(rect, color);
            return;
        }
        let vis = rect.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let x0 = vis.x as usize;
        let x1 = x0 + vis.w as usize;
        for y in vis.y..vis.bottom() {
            let row_start = (y as usize) * self.stride + x0;
            let row_end = (y as usize) * self.stride + x1;
            if row_end <= self.buf.len() {
                self.buf[row_start..row_end].fill(color);
            }
        }
    }

    /// Alpha-blends `color` (`0xAARRGGBB`) across `rect`.
    pub fn fill_rect_alpha(&mut self, rect: Rect, color: u32) {
        let sa = alpha_of(color) as u32;
        if sa == 0 {
            return;
        }
        if sa == 255 {
            self.fill_rect(rect, color);
            return;
        }
        let vis = rect.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let inv = 255 - sa;
        let sr_a = ((color >> 16) & 0xFF) * sa;
        let sg_a = ((color >> 8) & 0xFF) * sa;
        let sb_a = (color & 0xFF) * sa;

        let x0 = vis.x as usize;
        let x1 = x0 + vis.w as usize;
        for y in vis.y..vis.bottom() {
            let row_start = (y as usize) * self.stride + x0;
            let row_end = (y as usize) * self.stride + x1;
            if row_end <= self.buf.len() {
                for px in &mut self.buf[row_start..row_end] {
                    let dst = *px;
                    let da = (dst >> 24) & 0xFF;
                    let dr = (dst >> 16) & 0xFF;
                    let dg = (dst >> 8) & 0xFF;
                    let db = dst & 0xFF;
                    let out_r = div255_round(sr_a + dr * inv);
                    let out_g = div255_round(sg_a + dg * inv);
                    let out_b = div255_round(sb_a + db * inv);
                    let out_a = (sa + div255_round(da * inv)).min(255);
                    *px = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b;
                }
            }
        }
    }

    /// Fills a rounded rectangle with smooth anti-aliased corners (`radius` uniform on all 4 corners).
    pub fn fill_rounded_rect(&mut self, rect: Rect, radius: u32, color: u32) {
        self.fill_rounded_rect_corners(rect, radius, radius, radius, radius, color);
    }

    /// Fills a rounded rectangle with top corners rounded and bottom corners square.
    pub fn fill_rounded_rect_top(&mut self, rect: Rect, radius: u32, color: u32) {
        self.fill_rounded_rect_corners(rect, radius, radius, 0, 0, color);
    }

    /// Fills a rounded rectangle with individually specified corner radii `(tl, tr, br, bl)`.
    pub fn fill_rounded_rect_corners(
        &mut self,
        rect: Rect,
        r_tl: u32,
        r_tr: u32,
        r_br: u32,
        r_bl: u32,
        color: u32,
    ) {
        if rect.is_empty() || alpha_of(color) == 0 {
            return;
        }
        let max_r = (rect.w / 2).min(rect.h / 2);
        let tl = r_tl.min(max_r);
        let tr = r_tr.min(max_r);
        let br = r_br.min(max_r);
        let bl = r_bl.min(max_r);

        if tl == 0 && tr == 0 && br == 0 && bl == 0 {
            self.fill_rect(rect, color);
            return;
        }

        let vis = rect.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }

        let top_band = tl.max(tr);
        let bot_band = bl.max(br);
        let mid_y0 = rect.y + top_band as i32;
        let mid_y1 = rect.bottom() - bot_band as i32;

        // Fast horizontal fill for the unrounded middle body.
        if mid_y1 > mid_y0 {
            let mid_rect = Rect::new(rect.x, mid_y0, rect.w, (mid_y1 - mid_y0) as u32);
            self.fill_rect(mid_rect, color);
        }

        // Top and bottom rounded corner bands.
        for y in vis.y..vis.bottom() {
            if y >= mid_y0 && y < mid_y1 {
                continue;
            }
            let ly = (y - rect.y) as u32;
            let ry = rect.h - 1 - ly;

            let left_r = if ly < tl {
                tl
            } else if ry < bl {
                bl
            } else {
                0
            };
            let right_r = if ly < tr {
                tr
            } else if ry < br {
                br
            } else {
                0
            };

            let inner_x0 = rect.x + left_r as i32;
            let inner_x1 = rect.right() - right_r as i32;

            // Fast center span between the two corners on this scanline.
            let span_x0 = inner_x0.max(vis.x);
            let span_x1 = inner_x1.min(vis.right());
            if span_x1 > span_x0 {
                self.fill_span(y, span_x0, span_x1, color);
            }

            // Left corner AA pixels.
            if left_r > 0 {
                let cx0 = vis.x.max(rect.x);
                let cx1 = vis.right().min(inner_x0);
                let dy_e = if ly < tl { ly } else { ry };
                for x in cx0..cx1 {
                    let dx_e = (x - rect.x) as u32;
                    let cov = corner_fill_coverage(dx_e, dy_e, left_r);
                    if cov > 0 {
                        let idx = (y as usize) * self.stride + (x as usize);
                        if idx < self.buf.len() {
                            self.buf[idx] = blend_argb(self.buf[idx], color, cov);
                        }
                    }
                }
            }

            // Right corner AA pixels.
            if right_r > 0 {
                let cx0 = vis.x.max(inner_x1);
                let cx1 = vis.right().min(rect.right());
                let dy_e = if ly < tr { ly } else { ry };
                for x in cx0..cx1 {
                    let dx_e = (rect.right() - 1 - x) as u32;
                    let cov = corner_fill_coverage(dx_e, dy_e, right_r);
                    if cov > 0 {
                        let idx = (y as usize) * self.stride + (x as usize);
                        if idx < self.buf.len() {
                            self.buf[idx] = blend_argb(self.buf[idx], color, cov);
                        }
                    }
                }
            }
        }
    }

    /// Internal fast horizontal scanline fill (assumes `y` and `[x0, x1)` are already clipped).
    #[inline]
    fn fill_span(&mut self, y: i32, x0: i32, x1: i32, color: u32) {
        if x1 <= x0 {
            return;
        }
        let sa = alpha_of(color) as u32;
        if sa == 0 {
            return;
        }
        let row_start = (y as usize) * self.stride + (x0 as usize);
        let row_end = (y as usize) * self.stride + (x1 as usize);
        if row_end > self.buf.len() {
            return;
        }
        if sa == 255 {
            self.buf[row_start..row_end].fill(color);
        } else {
            let inv = 255 - sa;
            let sr_a = ((color >> 16) & 0xFF) * sa;
            let sg_a = ((color >> 8) & 0xFF) * sa;
            let sb_a = (color & 0xFF) * sa;
            for px in &mut self.buf[row_start..row_end] {
                let dst = *px;
                let da = (dst >> 24) & 0xFF;
                let dr = (dst >> 16) & 0xFF;
                let dg = (dst >> 8) & 0xFF;
                let db = dst & 0xFF;
                let out_r = div255_round(sr_a + dr * inv);
                let out_g = div255_round(sg_a + dg * inv);
                let out_b = div255_round(sb_a + db * inv);
                let out_a = (sa + div255_round(da * inv)).min(255);
                *px = (out_a << 24) | (out_r << 16) | (out_g << 8) | out_b;
            }
        }
    }

    /// Fills `rect` with a vertical linear gradient from `top_argb` to `bottom_argb`.
    pub fn fill_gradient_v(&mut self, rect: Rect, top_argb: u32, bottom_argb: u32) {
        if rect.is_empty() || (alpha_of(top_argb) == 0 && alpha_of(bottom_argb) == 0) {
            return;
        }
        let vis = rect.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let den = rect.h.saturating_sub(1);
        for y in vis.y..vis.bottom() {
            let num = (y - rect.y) as u32;
            let c = lerp_color_frac(top_argb, bottom_argb, num, den);
            self.fill_span(y, vis.x, vis.right(), c);
        }
    }

    /// Fills `rect` with a horizontal linear gradient from `left_argb` to `right_argb`.
    pub fn fill_gradient_h(&mut self, rect: Rect, left_argb: u32, right_argb: u32) {
        if rect.is_empty() || (alpha_of(left_argb) == 0 && alpha_of(right_argb) == 0) {
            return;
        }
        let vis = rect.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let den = rect.w.saturating_sub(1);
        let vis_w = vis.w as usize;
        // Precompute the gradient color for each visible column once.
        let mut col_colors = vec![0u32; vis_w];
        for (i, slot) in col_colors.iter_mut().enumerate() {
            let num = (vis.x - rect.x) as u32 + i as u32;
            *slot = lerp_color_frac(left_argb, right_argb, num, den);
        }
        let x0 = vis.x as usize;
        for y in vis.y..vis.bottom() {
            let row_base = (y as usize) * self.stride + x0;
            if row_base + vis_w > self.buf.len() {
                break;
            }
            let row = &mut self.buf[row_base..row_base + vis_w];
            for (dst, &src) in row.iter_mut().zip(col_colors.iter()) {
                let sa = alpha_of(src);
                if sa == 255 {
                    *dst = src;
                } else if sa > 0 {
                    *dst = blend_argb(*dst, src, 255);
                }
            }
        }
    }

    /// Fills an anti-aliased rounded rectangle with a vertical gradient.
    pub fn fill_rounded_gradient_v(
        &mut self,
        rect: Rect,
        radius: u32,
        top_argb: u32,
        bottom_argb: u32,
    ) {
        self.fill_rounded_gradient_v_corners(
            rect,
            radius,
            radius,
            radius,
            radius,
            top_argb,
            bottom_argb,
        );
    }

    /// Fills an anti-aliased rounded rectangle with per-corner radii and a vertical gradient.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_gradient_v_corners(
        &mut self,
        rect: Rect,
        r_tl: u32,
        r_tr: u32,
        r_br: u32,
        r_bl: u32,
        top_argb: u32,
        bottom_argb: u32,
    ) {
        if rect.is_empty() || (alpha_of(top_argb) == 0 && alpha_of(bottom_argb) == 0) {
            return;
        }
        let max_r = (rect.w / 2).min(rect.h / 2);
        let tl = r_tl.min(max_r);
        let tr = r_tr.min(max_r);
        let br = r_br.min(max_r);
        let bl = r_bl.min(max_r);
        if tl == 0 && tr == 0 && br == 0 && bl == 0 {
            self.fill_gradient_v(rect, top_argb, bottom_argb);
            return;
        }
        let vis = rect.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let den = rect.h.saturating_sub(1);
        for y in vis.y..vis.bottom() {
            let ly = (y - rect.y) as u32;
            let ry = rect.h - 1 - ly;
            let c = lerp_color_frac(top_argb, bottom_argb, ly, den);
            if alpha_of(c) == 0 {
                continue;
            }
            let left_r = if ly < tl {
                tl
            } else if ry < bl {
                bl
            } else {
                0
            };
            let right_r = if ly < tr {
                tr
            } else if ry < br {
                br
            } else {
                0
            };
            let inner_x0 = rect.x + left_r as i32;
            let inner_x1 = rect.right() - right_r as i32;

            let span_x0 = inner_x0.max(vis.x);
            let span_x1 = inner_x1.min(vis.right());
            if span_x1 > span_x0 {
                self.fill_span(y, span_x0, span_x1, c);
            }

            if left_r > 0 {
                let cx0 = vis.x.max(rect.x);
                let cx1 = vis.right().min(inner_x0);
                let dy_e = if ly < tl { ly } else { ry };
                for x in cx0..cx1 {
                    let cov = corner_fill_coverage((x - rect.x) as u32, dy_e, left_r);
                    if cov > 0 {
                        let idx = (y as usize) * self.stride + (x as usize);
                        if idx < self.buf.len() {
                            self.buf[idx] = blend_argb(self.buf[idx], c, cov);
                        }
                    }
                }
            }
            if right_r > 0 {
                let cx0 = vis.x.max(inner_x1);
                let cx1 = vis.right().min(rect.right());
                let dy_e = if ly < tr { ly } else { ry };
                for x in cx0..cx1 {
                    let cov = corner_fill_coverage((rect.right() - 1 - x) as u32, dy_e, right_r);
                    if cov > 0 {
                        let idx = (y as usize) * self.stride + (x as usize);
                        if idx < self.buf.len() {
                            self.buf[idx] = blend_argb(self.buf[idx], c, cov);
                        }
                    }
                }
            }
        }
    }

    /// Draws a crisp 1px axis-aligned rectangle outline just inside `rect`.
    pub fn stroke_rect(&mut self, rect: Rect, color: u32) {
        if rect.is_empty() || alpha_of(color) == 0 {
            return;
        }
        // Top edge
        self.fill_rect(Rect::new(rect.x, rect.y, rect.w, 1), color);
        if rect.h > 1 {
            // Bottom edge
            self.fill_rect(Rect::new(rect.x, rect.bottom() - 1, rect.w, 1), color);
        }
        if rect.h > 2 {
            // Left edge
            self.fill_rect(Rect::new(rect.x, rect.y + 1, 1, rect.h - 2), color);
            if rect.w > 1 {
                // Right edge
                self.fill_rect(Rect::new(rect.right() - 1, rect.y + 1, 1, rect.h - 2), color);
            }
        }
    }

    /// Draws a smooth 1px anti-aliased rounded rectangle outline just inside `rect`.
    pub fn stroke_rounded_rect(&mut self, rect: Rect, radius: u32, color: u32) {
        self.stroke_rounded_rect_corners(rect, radius, radius, radius, radius, color);
    }

    /// Draws a smooth 1px anti-aliased rounded rectangle outline with per-corner radii.
    pub fn stroke_rounded_rect_corners(
        &mut self,
        rect: Rect,
        r_tl: u32,
        r_tr: u32,
        r_br: u32,
        r_bl: u32,
        color: u32,
    ) {
        if rect.is_empty() || alpha_of(color) == 0 {
            return;
        }
        let max_r = (rect.w / 2).min(rect.h / 2);
        let tl = r_tl.min(max_r);
        let tr = r_tr.min(max_r);
        let br = r_br.min(max_r);
        let bl = r_bl.min(max_r);
        if tl == 0 && tr == 0 && br == 0 && bl == 0 {
            self.stroke_rect(rect, color);
            return;
        }

        // Straight segments between corners.
        let top_w = rect.w.saturating_sub(tl + tr);
        if top_w > 0 {
            self.fill_rect(Rect::new(rect.x + tl as i32, rect.y, top_w, 1), color);
        }
        let bot_w = rect.w.saturating_sub(bl + br);
        if bot_w > 0 && rect.h > 1 {
            self.fill_rect(
                Rect::new(rect.x + bl as i32, rect.bottom() - 1, bot_w, 1),
                color,
            );
        }
        let left_h = rect.h.saturating_sub(tl + bl);
        if left_h > 0 {
            self.fill_rect(Rect::new(rect.x, rect.y + tl as i32, 1, left_h), color);
        }
        let right_h = rect.h.saturating_sub(tr + br);
        if right_h > 0 && rect.w > 1 {
            self.fill_rect(
                Rect::new(rect.right() - 1, rect.y + tr as i32, 1, right_h),
                color,
            );
        }

        // Anti-aliased corner arcs.
        let clip = self.effective_clip();
        if clip.is_empty() {
            return;
        }

        // Top-left
        if tl > 0 {
            for dy in 0..tl {
                for dx in 0..tl {
                    let cov = corner_stroke_coverage(dx, dy, tl);
                    if cov > 0 {
                        self.put_pixel_cov(rect.x + dx as i32, rect.y + dy as i32, color, cov);
                    }
                }
            }
        }
        // Top-right
        if tr > 0 {
            for dy in 0..tr {
                for dx in 0..tr {
                    let cov = corner_stroke_coverage(dx, dy, tr);
                    if cov > 0 {
                        self.put_pixel_cov(
                            rect.right() - 1 - dx as i32,
                            rect.y + dy as i32,
                            color,
                            cov,
                        );
                    }
                }
            }
        }
        // Bottom-left
        if bl > 0 {
            for dy in 0..bl {
                for dx in 0..bl {
                    let cov = corner_stroke_coverage(dx, dy, bl);
                    if cov > 0 {
                        self.put_pixel_cov(
                            rect.x + dx as i32,
                            rect.bottom() - 1 - dy as i32,
                            color,
                            cov,
                        );
                    }
                }
            }
        }
        // Bottom-right
        if br > 0 {
            for dy in 0..br {
                for dx in 0..br {
                    let cov = corner_stroke_coverage(dx, dy, br);
                    if cov > 0 {
                        self.put_pixel_cov(
                            rect.right() - 1 - dx as i32,
                            rect.bottom() - 1 - dy as i32,
                            color,
                            cov,
                        );
                    }
                }
            }
        }
    }

    /// Draws an anti-aliased line from `(x0, y0)` to `(x1, y1)` using pure integer fixed-point Xiaolin Wu.
    pub fn draw_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, color: u32) {
        if alpha_of(color) == 0 {
            return;
        }
        if x0 == x1 && y0 == y1 {
            self.put_pixel_alpha(x0, y0, color);
            return;
        }
        if y0 == y1 {
            let lx = x0.min(x1);
            let rx = x0.max(x1);
            self.fill_rect(Rect::from_ltrb(lx, y0, rx + 1, y0 + 1), color);
            return;
        }
        if x0 == x1 {
            let ty = y0.min(y1);
            let by = y0.max(y1);
            self.fill_rect(Rect::from_ltrb(x0, ty, x0 + 1, by + 1), color);
            return;
        }

        let dx = (x1 as i64 - x0 as i64).abs();
        let dy = (y1 as i64 - y0 as i64).abs();
        let steep = dy > dx;

        let (mut ax0, mut ay0, mut ax1, mut ay1) = if steep {
            (y0 as i64, x0 as i64, y1 as i64, x1 as i64)
        } else {
            (x0 as i64, y0 as i64, x1 as i64, y1 as i64)
        };
        if ax0 > ax1 {
            core::mem::swap(&mut ax0, &mut ax1);
            core::mem::swap(&mut ay0, &mut ay1);
        }

        let adx = ax1 - ax0;
        let ady = ay1 - ay0;
        // 16.16 fixed-point slope
        let grad = (ady << 16) / adx;
        let mut inter_y = ay0 << 16;

        for x in ax0..=ax1 {
            let iy = (inter_y >> 16) as i32;
            let frac = ((inter_y >> 8) & 0xFF) as u8;
            let inv_frac = 255 - frac;
            if steep {
                self.put_pixel_cov(iy, x as i32, color, inv_frac);
                if frac > 0 {
                    self.put_pixel_cov(iy + 1, x as i32, color, frac);
                }
            } else {
                self.put_pixel_cov(x as i32, iy, color, inv_frac);
                if frac > 0 {
                    self.put_pixel_cov(x as i32, iy + 1, color, frac);
                }
            }
            inter_y += grad;
        }
    }

    /// Draws an anti-aliased filled circle centered at `(cx, cy)` with `radius` in pixels.
    pub fn draw_circle_aa(&mut self, cx: i32, cy: i32, radius: u32, color: u32) {
        if radius == 0 || alpha_of(color) == 0 {
            return;
        }
        let r = radius as i32;
        let bbox = Rect::new(cx - r, cy - r, radius * 2 + 1, radius * 2 + 1);
        let vis = bbox.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let r16 = (radius as i64) * 16;
        for y in vis.y..vis.bottom() {
            let dy16 = ((y - cy) as i64) * 16;
            let dy2 = (dy16 * dy16) as u64;
            let row_base = (y as usize) * self.stride;
            for x in vis.x..vis.right() {
                let dx16 = ((x - cx) as i64) * 16;
                let dist = isqrt_u64((dx16 * dx16) as u64 + dy2) as i64;
                let signed = r16 - dist;
                if signed <= -8 {
                    continue;
                }
                let cov = if signed >= 8 {
                    255u8
                } else {
                    (((signed + 8) * 255 + 8) / 16) as u8
                };
                let idx = row_base + (x as usize);
                if idx < self.buf.len() {
                    self.buf[idx] = blend_argb(self.buf[idx], color, cov);
                }
            }
        }
    }

    /// Draws an anti-aliased 1px circle ring centered at `(cx, cy)` with `radius` in pixels.
    pub fn stroke_circle_aa(&mut self, cx: i32, cy: i32, radius: u32, color: u32) {
        if radius == 0 || alpha_of(color) == 0 {
            return;
        }
        let r = radius as i32 + 1;
        let bbox = Rect::new(cx - r, cy - r, (radius + 1) * 2 + 1, (radius + 1) * 2 + 1);
        let vis = bbox.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let ring = (radius as i64) * 16 - 8;
        for y in vis.y..vis.bottom() {
            let dy16 = ((y - cy) as i64) * 16;
            let dy2 = (dy16 * dy16) as u64;
            let row_base = (y as usize) * self.stride;
            for x in vis.x..vis.right() {
                let dx16 = ((x - cx) as i64) * 16;
                let dist = isqrt_u64((dx16 * dx16) as u64 + dy2) as i64;
                let delta = (dist - ring).abs();
                if delta >= 16 {
                    continue;
                }
                let cov = if delta == 0 {
                    255u8
                } else {
                    (((16 - delta) * 255 + 8) / 16) as u8
                };
                let idx = row_base + (x as usize);
                if idx < self.buf.len() {
                    self.buf[idx] = blend_argb(self.buf[idx], color, cov);
                }
            }
        }
    }

    /// Blits an `0xAARRGGBB` pixel buffer onto the canvas at `(dst_x, dst_y)` with per-pixel alpha blending.
    pub fn blit_argb(
        &mut self,
        dst_x: i32,
        dst_y: i32,
        src: &[u32],
        src_w: u32,
        src_h: u32,
        src_stride: usize,
    ) {
        if src_w == 0 || src_h == 0 || src_stride == 0 {
            return;
        }
        let dst_rect = Rect::new(dst_x, dst_y, src_w, src_h);
        let vis = dst_rect.intersect(self.effective_clip());
        if vis.is_empty() {
            return;
        }
        let sx_off = (vis.x - dst_x) as usize;
        let sy_off = (vis.y - dst_y) as usize;
        let copy_w = vis.w as usize;
        let dx0 = vis.x as usize;

        for row in 0..(vis.h as usize) {
            let s_start = (sy_off + row) * src_stride + sx_off;
            let d_start = (vis.y as usize + row) * self.stride + dx0;
            if s_start + copy_w > src.len() || d_start + copy_w > self.buf.len() {
                break;
            }
            let s_row = &src[s_start..s_start + copy_w];
            let d_row = &mut self.buf[d_start..d_start + copy_w];
            for (dst, &px) in d_row.iter_mut().zip(s_row.iter()) {
                let a = alpha_of(px);
                if a == 255 {
                    *dst = px;
                } else if a > 0 {
                    *dst = blend_argb(*dst, px, 255);
                }
            }
        }
    }

    /// Fast opaque sub-rectangle copy from a matching screen-sized `src` buffer (ideal for dirty-rect wallpaper blits).
    pub fn blit_opaque_subrect(
        &mut self,
        rect: Rect,
        src: &[u32],
        src_stride: usize,
    ) {
        let vis = rect.intersect(self.effective_clip());
        if vis.is_empty() || src_stride == 0 {
            return;
        }
        let x0 = vis.x as usize;
        let copy_w = vis.w as usize;
        for y in vis.y..vis.bottom() {
            let uy = y as usize;
            let s_start = uy * src_stride + x0;
            let d_start = uy * self.stride + x0;
            if s_start + copy_w > src.len() || d_start + copy_w > self.buf.len() {
                break;
            }
            self.buf[d_start..d_start + copy_w].copy_from_slice(&src[s_start..s_start + copy_w]);
        }
    }

    /// Draws anti-aliased text using `font` at `(x, y)` respecting the active clip rectangle.
    /// Returns the measured `(width_px, height_px)` of the laid-out text.
    pub fn draw_text(
        &mut self,
        font: &FontRenderer<'_>,
        size_px: u16,
        x: i32,
        y: i32,
        text: &str,
        argb: u32,
    ) -> (u32, u32) {
        if text.is_empty() || alpha_of(argb) == 0 {
            return font.measure_str(size_px, text);
        }
        let clip = self.effective_clip();
        if clip.is_empty() {
            return font.measure_str(size_px, text);
        }
        let cx0 = clip.x;
        let cy0 = clip.y;
        let cx1 = clip.right();
        let cy1 = clip.bottom();
        let stride = self.stride;
        let buf = &mut *self.buf;

        font.draw_text_with(size_px, text, x, y, |px, py, alpha| {
            if px >= cx0 && px < cx1 && py >= cy0 && py < cy1 {
                let idx = (py as usize) * stride + (px as usize);
                if idx < buf.len() {
                    buf[idx] = blend_argb(buf[idx], argb, alpha);
                }
            }
        })
    }

    /// Draws text clipped to `clip` (intersected with the canvas's current clip rectangle).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_clipped(
        &mut self,
        font: &FontRenderer<'_>,
        size_px: u16,
        clip: Rect,
        x: i32,
        y: i32,
        text: &str,
        argb: u32,
    ) -> (u32, u32) {
        self.with_clip(clip, |c| c.draw_text(font, size_px, x, y, text, argb))
    }

    /// Draws text with an authentic Windows 7 Aero Glass radiant halo behind the glyphs
    /// (typically a bright white halo behind dark titlebar text for crisp legibility on glass).
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_glow(
        &mut self,
        font: &FontRenderer<'_>,
        size_px: u16,
        x: i32,
        y: i32,
        text: &str,
        argb: u32,
        glow_argb: u32,
    ) -> (u32, u32) {
        if text.is_empty() {
            return (0, 0);
        }
        if alpha_of(glow_argb) == 0 {
            return self.draw_text(font, size_px, x, y, text, argb);
        }
        let clip = self.effective_clip();
        if clip.is_empty() {
            return font.measure_str(size_px, text);
        }

        let (tw, th) = font.measure_str(size_px, text);
        if tw == 0 || th == 0 {
            return (tw, th);
        }

        const PAD: i32 = 5;
        let text_box = Rect::new(
            x.saturating_sub(PAD),
            y.saturating_sub(PAD),
            tw.saturating_add((PAD * 2) as u32),
            th.saturating_add((PAD * 2) as u32),
        );
        // Restrict halo scratch mask to visible clip (padded for blur kernel continuity).
        let region = text_box.intersect(clip.outset(PAD, PAD));
        if region.is_empty() {
            return (tw, th);
        }

        let mw = region.w as usize;
        let mh = region.h as usize;
        // Guard against absurdly huge masks (e.g., giant offscreen multiline blocks).
        if mw.saturating_mul(mh) > 512 * 1024 {
            // Multi-offset radial fallback for giant blocks.
            let soft = scale_alpha(glow_argb, 96);
            for &(ox, oy) in &[
                (-2, 0), (2, 0), (0, -2), (0, 2),
                (-1, -1), (1, -1), (-1, 1), (1, 1),
                (-1, 0), (1, 0), (0, -1), (0, 1),
            ] {
                self.draw_text(font, size_px, x + ox, y + oy, text, soft);
            }
            return self.draw_text(font, size_px, x, y, text, argb);
        }

        // Step 1: Rasterize crisp glyph alpha once into a single-channel mask.
        let mut mask = vec![0u8; mw * mh];
        let rx0 = region.x;
        let ry0 = region.y;
        let rx1 = region.right();
        let ry1 = region.bottom();

        font.draw_text_with(size_px, text, x, y, |px, py, alpha| {
            if px >= rx0 && px < rx1 && py >= ry0 && py < ry1 {
                let idx = (py - ry0) as usize * mw + (px - rx0) as usize;
                if alpha > mask[idx] {
                    mask[idx] = alpha;
                }
            }
        });

        // Step 2: 2-pass separable box blur on the alpha mask (radius = 3) for a soft Aero halo.
        let mut tmp = vec![0u8; mw * mh];
        let mut blurred = mask.clone();
        blur_alpha_u8(&mut blurred, &mut tmp, mw, mh, 3);
        blur_alpha_u8(&mut blurred, &mut tmp, mw, mh, 2);

        // Step 3: Composite radiant halo + sharp foreground text in one pass inside `clip`.
        let cx0 = clip.x;
        let cy0 = clip.y;
        let cx1 = clip.right();
        let cy1 = clip.bottom();
        let stride = self.stride;
        let buf = &mut *self.buf;

        for my in 0..mh {
            let py = ry0 + my as i32;
            if py < cy0 || py >= cy1 {
                continue;
            }
            let row_m = my * mw;
            let row_fb = (py as usize) * stride;
            for mx in 0..mw {
                let px = rx0 + mx as i32;
                if px < cx0 || px >= cx1 {
                    continue;
                }
                let fb_idx = row_fb + (px as usize);
                if fb_idx >= buf.len() {
                    continue;
                }
                let m_idx = row_m + mx;
                let glow_cov = blurred[m_idx];
                if glow_cov > 0 {
                    // Boost halo slightly so Windows 7 white glow stays crisp and legible on dark glass.
                    let boosted = (glow_cov as u32 * 5 / 2).min(255) as u8;
                    buf[fb_idx] = blend_argb(buf[fb_idx], glow_argb, boosted);
                }
                let fg_cov = mask[m_idx];
                if fg_cov > 0 {
                    buf[fb_idx] = blend_argb(buf[fb_idx], argb, fg_cov);
                }
            }
        }

        (tw, th)
    }
}

/// Fast O(1)-per-pixel separable horizontal + vertical box blur for a 1-channel `u8` alpha mask.
fn blur_alpha_u8(src_dst: &mut [u8], tmp: &mut [u8], w: usize, h: usize, radius: usize) {
    if w == 0 || h == 0 || radius == 0 {
        return;
    }
    let d = 2 * radius + 1;
    let inv = ((1u64 << 20) + (d as u64 / 2)) / (d as u64);

    // Horizontal pass: src_dst -> tmp
    for y in 0..h {
        let row = y * w;
        let mut sum = (src_dst[row] as u32) * (radius as u32 + 1);
        for k in 1..=radius {
            sum += src_dst[row + k.min(w - 1)] as u32;
        }
        for x in 0..w {
            let val = ((sum as u64 * inv + (1 << 19)) >> 20).min(255) as u8;
            tmp[row + x] = val;
            let out_x = x.saturating_sub(radius);
            let in_x = (x + radius + 1).min(w - 1);
            sum = sum + (src_dst[row + in_x] as u32) - (src_dst[row + out_x] as u32);
        }
    }

    // Vertical pass (row-major cache-friendly): tmp -> src_dst
    let mut acc = vec![0u32; w];
    for x in 0..w {
        acc[x] = (tmp[x] as u32) * (radius as u32 + 1);
    }
    for k in 1..=radius {
        let r_off = k.min(h - 1) * w;
        for x in 0..w {
            acc[x] += tmp[r_off + x] as u32;
        }
    }
    for y in 0..h {
        let dst_row = y * w;
        for x in 0..w {
            src_dst[dst_row + x] = ((acc[x] as u64 * inv + (1 << 19)) >> 20).min(255) as u8;
        }
        if y + 1 < h {
            let out_row = y.saturating_sub(radius) * w;
            let in_row = (y + radius + 1).min(h - 1) * w;
            if out_row != in_row {
                for x in 0..w {
                    acc[x] = acc[x] + (tmp[in_row + x] as u32) - (tmp[out_row + x] as u32);
                }
            }
        }
    }
}
