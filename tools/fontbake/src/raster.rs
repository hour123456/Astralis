//! Quadratic-Bezier contour flattener and 4x4 supersampled anti-aliased non-zero-winding
//! scanline rasterizer for TrueType outlines.

use crate::ttf::{GlyphOutline, OutlinePoint};

/// Vertical supersampling factor (4 sub-scanlines per pixel row).
const SUBPIXEL_ROWS: usize = 4;

/// A flattened non-horizontal directed polygon edge in pixel coordinates (`+y` downward).
#[derive(Debug, Clone, Copy)]
struct Edge {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
}

/// Tightly cropped anti-aliased 8-bit grayscale rasterization of a single glyph.
#[derive(Debug, Clone)]
pub struct RasterizedGlyph {
    pub width: u8,
    pub height: u8,
    pub bearing_x: i8,
    pub bearing_y: i8,
    pub alpha_u8: Vec<u8>,
}

impl RasterizedGlyph {
    pub fn empty() -> Self {
        Self {
            width: 0,
            height: 0,
            bearing_x: 0,
            bearing_y: 0,
            alpha_u8: Vec::new(),
        }
    }
}

/// Rasterizes a TrueType [`GlyphOutline`] at scale `scale = size_px / units_per_em` into a
/// tightly cropped anti-aliased 8-bit grayscale bitmap.
///
/// Pixels with alpha strictly less than `trim_threshold` are treated as empty when trimming
/// the outer bounding box (pass `1` for `A8`, or `9` for `A4` where `0..=8` quantizes to `0`).
pub fn rasterize_outline(
    outline: &GlyphOutline,
    scale: f32,
    trim_threshold: u8,
) -> RasterizedGlyph {
    if outline.is_empty() || scale <= 0.0 {
        return RasterizedGlyph::empty();
    }

    // 1. Expand TrueType quadratic Bezier contours into flattened pixel-space line edges.
    let mut edges: Vec<Edge> = Vec::new();
    for contour in &outline.contours {
        flatten_contour(contour, scale, &mut edges);
    }
    if edges.is_empty() {
        return RasterizedGlyph::empty();
    }

    // 2. Compute pixel-aligned bounding box.
    let mut min_x = f32::INFINITY;
    let mut max_x = f32::NEG_INFINITY;
    let mut min_y = f32::INFINITY;
    let mut max_y = f32::NEG_INFINITY;
    for e in &edges {
        min_x = min_x.min(e.x0).min(e.x1);
        max_x = max_x.max(e.x0).max(e.x1);
        min_y = min_y.min(e.y0).min(e.y1);
        max_y = max_y.max(e.y0).max(e.y1);
    }

    let ix0 = min_x.floor() as i32;
    let ix1 = max_x.ceil() as i32;
    let iy0 = min_y.floor() as i32;
    let iy1 = max_y.ceil() as i32;

    if ix1 <= ix0 || iy1 <= iy0 {
        return RasterizedGlyph::empty();
    }
    let raw_w = (ix1 - ix0) as usize;
    let raw_h = (iy1 - iy0) as usize;
    if raw_w > 255 || raw_h > 255 {
        // Safety cap for extreme/corrupt font outlines
        return RasterizedGlyph::empty();
    }

    // 3. Scanline non-zero winding rasterization with 4x vertical supersampling +
    //    exact horizontal pixel-interval coverage integration.
    let mut coverage = vec![0.0f32; raw_w * raw_h];
    let mut crossings: Vec<(f32, i32)> = Vec::with_capacity(32);
    let sub_weight = 1.0f32 / (SUBPIXEL_ROWS as f32);

    for py in 0..raw_h {
        let row_base = py * raw_w;
        for sv in 0..SUBPIXEL_ROWS {
            let y_sample = (iy0 + py as i32) as f32 + (sv as f32 + 0.5) * sub_weight;
            crossings.clear();

            for e in &edges {
                let (ymin, ymax, dir) = if e.y0 < e.y1 {
                    (e.y0, e.y1, 1i32)
                } else {
                    (e.y1, e.y0, -1i32)
                };
                // Half-open interval [ymin, ymax) prevents double-counting shared vertices.
                if y_sample >= ymin && y_sample < ymax {
                    let t = (y_sample - e.y0) / (e.y1 - e.y0);
                    let x_hit = e.x0 + t * (e.x1 - e.x0);
                    crossings.push((x_hit, dir));
                }
            }

            if crossings.len() < 2 {
                continue;
            }
            crossings.sort_by(|a, b| a.0.total_cmp(&b.0));

            let mut winding = 0i32;
            let mut span_start = 0.0f32;
            for &(x_hit, dir) in &crossings {
                let prev = winding;
                winding += dir;
                if prev == 0 && winding != 0 {
                    span_start = x_hit;
                } else if prev != 0 && winding == 0 {
                    let x_a = span_start - ix0 as f32;
                    let x_b = x_hit - ix0 as f32;
                    if x_b > x_a {
                        let px_start = (x_a.floor() as i32).max(0) as usize;
                        let px_end = (x_b.ceil() as i32).min(raw_w as i32).max(0) as usize;
                        for px in px_start..px_end {
                            let lo = x_a.max(px as f32);
                            let hi = x_b.min((px + 1) as f32);
                            if hi > lo {
                                coverage[row_base + px] += (hi - lo) * sub_weight;
                            }
                        }
                    }
                }
            }
        }
    }

    // 4. Quantize coverage to 8-bit grayscale and trim outer zero/invisible rows & columns.
    let mut raw_alpha = vec![0u8; raw_w * raw_h];
    let mut trim_x0 = raw_w;
    let mut trim_x1 = 0usize;
    let mut trim_y0 = raw_h;
    let mut trim_y1 = 0usize;

    for y in 0..raw_h {
        for x in 0..raw_w {
            let a = (coverage[y * raw_w + x].clamp(0.0, 1.0) * 255.0).round() as u8;
            raw_alpha[y * raw_w + x] = a;
            if a >= trim_threshold {
                trim_x0 = trim_x0.min(x);
                trim_x1 = trim_x1.max(x + 1);
                trim_y0 = trim_y0.min(y);
                trim_y1 = trim_y1.max(y + 1);
            }
        }
    }

    if trim_x1 <= trim_x0 || trim_y1 <= trim_y0 {
        return RasterizedGlyph::empty();
    }

    let width = trim_x1 - trim_x0;
    let height = trim_y1 - trim_y0;
    let mut alpha_u8 = Vec::with_capacity(width * height);
    for y in trim_y0..trim_y1 {
        let src = y * raw_w;
        alpha_u8.extend_from_slice(&raw_alpha[src + trim_x0..src + trim_x1]);
    }

    let bearing_x = (ix0 + trim_x0 as i32).clamp(i8::MIN as i32, i8::MAX as i32) as i8;
    // iy0 + trim_y0 is top edge relative to baseline (+y downward), so bearing_y (+y upward) is its negation.
    let bearing_y = (-(iy0 + trim_y0 as i32)).clamp(i8::MIN as i32, i8::MAX as i32) as i8;

    RasterizedGlyph {
        width: width as u8,
        height: height as u8,
        bearing_x,
        bearing_y,
        alpha_u8,
    }
}

/// Expands a closed TrueType quadratic-Bezier contour (with implicit midpoints between
/// consecutive off-curve points) into flattened pixel-space directed edges (`+y` downward).
fn flatten_contour(contour: &[OutlinePoint], scale: f32, edges: &mut Vec<Edge>) {
    let n = contour.len();
    if n < 2 {
        return;
    }

    let to_px = |p: OutlinePoint| -> (f32, f32) { (p.x * scale, -p.y * scale) };
    let mid = |a: (f32, f32), b: (f32, f32)| -> (f32, f32) { ((a.0 + b.0) * 0.5, (a.1 + b.1) * 0.5) };

    let (start, iter_start, iter_end) = if contour[0].on_curve {
        (to_px(contour[0]), 1usize, n)
    } else if contour[n - 1].on_curve {
        (to_px(contour[n - 1]), 0usize, n - 1)
    } else {
        (mid(to_px(contour[n - 1]), to_px(contour[0])), 0usize, n)
    };

    let mut cur = start;
    let mut pending_ctrl: Option<(f32, f32)> = None;

    for pt in &contour[iter_start..iter_end] {
        let q = to_px(*pt);
        if pt.on_curve {
            if let Some(ctrl) = pending_ctrl.take() {
                flatten_quad(cur, ctrl, q, edges, 0);
            } else {
                push_edge(cur, q, edges);
            }
            cur = q;
        } else if let Some(ctrl) = pending_ctrl {
            let implied = mid(ctrl, q);
            flatten_quad(cur, ctrl, implied, edges, 0);
            cur = implied;
            pending_ctrl = Some(q);
        } else {
            pending_ctrl = Some(q);
        }
    }

    // Close loop back to `start`
    if let Some(ctrl) = pending_ctrl.take() {
        flatten_quad(cur, ctrl, start, edges, 0);
    } else {
        push_edge(cur, start, edges);
    }
}

#[inline]
fn push_edge(a: (f32, f32), b: (f32, f32), edges: &mut Vec<Edge>) {
    if (a.1 - b.1).abs() > 1e-6 {
        edges.push(Edge {
            x0: a.0,
            y0: a.1,
            x1: b.0,
            y1: b.1,
        });
    }
}

/// Adaptive de Casteljau quadratic Bezier subdivision down to <= 0.05px chord deviation.
fn flatten_quad(
    p0: (f32, f32),
    p1: (f32, f32),
    p2: (f32, f32),
    edges: &mut Vec<Edge>,
    depth: u8,
) {
    const FLATNESS_TOL_SQ: f32 = 0.05 * 0.05;
    let chord_mid = ((p0.0 + p2.0) * 0.5, (p0.1 + p2.1) * 0.5);
    let dx = chord_mid.0 - p1.0;
    let dy = chord_mid.1 - p1.1;

    if dx * dx + dy * dy <= FLATNESS_TOL_SQ || depth >= 8 {
        push_edge(p0, p2, edges);
        return;
    }

    let q0 = ((p0.0 + p1.0) * 0.5, (p0.1 + p1.1) * 0.5);
    let q1 = ((p1.0 + p2.0) * 0.5, (p1.1 + p2.1) * 0.5);
    let r = ((q0.0 + q1.0) * 0.5, (q0.1 + q1.1) * 0.5);

    flatten_quad(p0, q0, r, edges, depth + 1);
    flatten_quad(r, q1, p2, edges, depth + 1);
}

/// Synthesizes crisp, font-proportional vector outlines for UI symbols (`✓`, `✔`, `✕`)
/// that are absent from `NanumGothic.ttf`'s `cmap` so they never render as tofu boxes.
///
/// Returns `Some((outline, advance_funits))` in the font's `units_per_em` coordinate system.
pub fn synthetic_ui_glyph(codepoint: u32, units_per_em: u16) -> Option<(GlyphOutline, u16)> {
    let s = (units_per_em as f32) / 1000.0;
    let poly = |pts: &[(f32, f32)]| -> Vec<OutlinePoint> {
        pts.iter()
            .map(|&(x, y)| OutlinePoint {
                x: x * s,
                y: y * s,
                on_curve: true,
            })
            .collect()
    };

    match codepoint {
        // U+2713 CHECK MARK '✓'
        0x2713 => {
            let contour = poly(&[
                (90.0, 330.0),
                (165.0, 405.0),
                (355.0, 200.0),
                (765.0, 690.0),
                (845.0, 620.0),
                (365.0, 50.0),
            ]);
            Some((
                GlyphOutline {
                    contours: vec![contour],
                },
                (920.0 * s).round() as u16,
            ))
        }
        // U+2714 HEAVY CHECK MARK '✔'
        0x2714 => {
            let contour = poly(&[
                (75.0, 330.0),
                (175.0, 430.0),
                (355.0, 240.0),
                (755.0, 720.0),
                (860.0, 630.0),
                (365.0, 45.0),
            ]);
            Some((
                GlyphOutline {
                    contours: vec![contour],
                },
                (920.0 * s).round() as u16,
            ))
        }
        // U+2715 MULTIPLICATION X '✕'
        0x2715 => {
            // Two crossing diagonal bars forming a crisp symmetrical X centered at (430, 370)
            let bar1 = poly(&[
                (125.0, 610.0),
                (195.0, 680.0),
                (735.0, 140.0),
                (665.0, 70.0),
            ]);
            let bar2 = poly(&[
                (665.0, 680.0),
                (735.0, 610.0),
                (195.0, 70.0),
                (125.0, 140.0),
            ]);
            Some((
                GlyphOutline {
                    contours: vec![bar1, bar2],
                },
                (860.0 * s).round() as u16,
            ))
        }
        _ => None,
    }
}
