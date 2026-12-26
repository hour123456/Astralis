//! Astralis OS pure-Rust TrueType (`.ttf`) to `.afnt` anti-aliased font atlas baker.
//!
//! Zero external crates — parses `head`, `maxp`, `hhea`, `hmtx`, `cmap` (format 4 & 12),
//! `loca`, and `glyf` (simple + compound) directly and rasterizes quadratic Bezier outlines
//! using a 4x supersampled anti-aliased non-zero-winding scanline rasterizer.

mod ksx1001;
mod raster;
mod ttf;

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process;

use astralis_font::{AfntBuilder, AlphaFormat, FaceInput, FontAtlas, GlyphInput};
use ksx1001::astralis_codepoints;
use raster::{rasterize_outline, synthetic_ui_glyph};
use ttf::TrueTypeFont;

/// Default TrueType source font installed on Ubuntu dev/build hosts.
pub const DEFAULT_TTF_PATH: &str = "/usr/share/fonts/truetype/nanum/NanumGothic.ttf";

/// Default pixel sizes baked for Astralis OS UI (body, titles/menus, headings).
pub const DEFAULT_SIZES: &[u16] = &[14, 16, 22];

/// Bakes `codepoints` at every pixel size in `sizes` from `ttf_bytes` into a compact `.afnt` blob.
pub fn bake_atlas(
    ttf_bytes: &[u8],
    sizes: &[u16],
    codepoints: &[u32],
    alpha_format: AlphaFormat,
) -> Result<Vec<u8>, String> {
    let font = TrueTypeFont::parse(ttf_bytes).map_err(|e| format!("failed to parse TTF: {e}"))?;
    let trim_threshold = match alpha_format {
        AlphaFormat::A8 => 1u8,
        // In A4, 8-bit values 0..=8 quantize to nibble 0, so trimming < 9 strips blank borders.
        AlphaFormat::A4 => 9u8,
    };

    let mut builder = AfntBuilder::new(alpha_format);

    for &size_px in sizes {
        let scale = (size_px as f32) / (font.units_per_em as f32);
        let ascender = (font.ascender as f32 * scale).round() as i16;
        let descender = (font.descender as f32 * scale).round() as i16;
        let line_gap = (font.line_gap as f32 * scale).round() as i16;
        let line_height = ((ascender as i32) - (descender as i32) + (line_gap as i32))
            .max(size_px as i32) as u16;

        let default_advance = {
            let sp_gid = font.glyph_id(' ' as u32);
            let adv_fu = font
                .hmetrics(sp_gid)
                .map(|m| m.advance_width)
                .unwrap_or(font.units_per_em / 2);
            ((adv_fu as f32 * scale).round() as u16).max((size_px + 1) / 2)
        };

        let mut glyphs = Vec::with_capacity(codepoints.len());

        for &cp in codepoints {
            let gid = font.glyph_id(cp);
            let (outline, advance_fu) = if gid != 0 {
                let outline = font
                    .glyph_outline(gid)
                    .map_err(|e| format!("glyph U+{cp:04X} (gid {gid}) decode error: {e}"))?;
                let hm = font
                    .hmetrics(gid)
                    .map_err(|e| format!("hmtx U+{cp:04X} (gid {gid}) error: {e}"))?;
                (outline, hm.advance_width)
            } else if let Some((syn_outline, syn_adv)) = synthetic_ui_glyph(cp, font.units_per_em) {
                (syn_outline, syn_adv)
            } else {
                // Skip codepoints absent from both TTF cmap and synthetic UI glyphs.
                continue;
            };

            let advance = (advance_fu as f32 * scale).round().max(1.0) as u16;
            let rast = rasterize_outline(&outline, scale, trim_threshold);

            glyphs.push(GlyphInput {
                codepoint: cp,
                width: rast.width,
                height: rast.height,
                bearing_x: rast.bearing_x,
                bearing_y: rast.bearing_y,
                advance,
                alpha_u8: rast.alpha_u8,
            });
        }

        builder.add_face(FaceInput {
            size_px,
            ascender,
            descender,
            line_height,
            default_advance,
            glyphs,
        });
    }

    Ok(builder.encode())
}

fn render_ascii_preview(atlas: &FontAtlas<'_>, size_px: u16, text: &str) {
    let (w, h) = atlas.measure_str(size_px, text);
    if w == 0 || h == 0 {
        return;
    }
    let width = (w as usize) + 2;
    let height = (h as usize) + 2;
    let mut grid = vec![0u8; width * height];

    atlas.draw_text_with(size_px, text, 1, 1, |px, py, alpha| {
        if px >= 0 && py >= 0 {
            let ux = px as usize;
            let uy = py as usize;
            if ux < width && uy < height {
                let cell = &mut grid[uy * width + ux];
                if alpha > *cell {
                    *cell = alpha;
                }
            }
        }
    });

    const SHADES: &[u8] = b" .:-=+*#%@";
    println!("--- Preview '{text}' @ {size_px}px ({w}x{h}) ---");
    for y in 0..height {
        let mut line = String::with_capacity(width);
        for x in 0..width {
            let a = grid[y * width + x] as usize;
            let idx = (a * (SHADES.len() - 1) + 127) / 255;
            line.push(SHADES[idx] as char);
        }
        if !line.trim_end().is_empty() {
            println!("{line}");
        }
    }
}

fn parse_sizes_arg(s: &str) -> Result<Vec<u16>, String> {
    let mut out = Vec::new();
    for part in s.split(',') {
        let trimmed = part.trim();
        if trimmed.is_empty() {
            continue;
        }
        let val: u16 = trimmed
            .parse()
            .map_err(|_| format!("invalid pixel size: '{trimmed}'"))?;
        if val < 6 || val > 96 {
            return Err(format!("pixel size out of supported range 6..=96: {val}"));
        }
        out.push(val);
    }
    if out.is_empty() {
        return Err("at least one pixel size must be specified".to_string());
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

fn run() -> Result<(), String> {
    let mut input_path = PathBuf::from(DEFAULT_TTF_PATH);
    let mut output_path = PathBuf::from("assets/astralis_font.afnt");
    let mut sizes: Vec<u16> = DEFAULT_SIZES.to_vec();
    let mut alpha_format = AlphaFormat::A4;
    let mut preview_text: Option<String> = None;

    let args: Vec<String> = env::args().skip(1).collect();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--input" | "-i" => {
                i += 1;
                input_path = PathBuf::from(args.get(i).ok_or("--input requires a path")?);
            }
            "--output" | "-o" => {
                i += 1;
                output_path = PathBuf::from(args.get(i).ok_or("--output requires a path")?);
            }
            "--sizes" | "-s" => {
                i += 1;
                sizes = parse_sizes_arg(args.get(i).ok_or("--sizes requires comma-separated px")?)?;
            }
            "--format" | "-f" => {
                i += 1;
                alpha_format = match args.get(i).ok_or("--format requires a4 or a8")?.as_str() {
                    "a4" | "A4" => AlphaFormat::A4,
                    "a8" | "A8" => AlphaFormat::A8,
                    other => return Err(format!("unsupported format '{other}' (expected a4 or a8)")),
                };
            }
            "--preview" => {
                i += 1;
                preview_text = Some(args.get(i).ok_or("--preview requires text")?.clone());
            }
            "--help" | "-h" => {
                println!(
                    "Usage: fontbake [--input <ttf>] [--output <afnt>] [--sizes 14,16,22] [--format a4|a8] [--preview <text>]"
                );
                return Ok(());
            }
            other => return Err(format!("unknown argument: '{other}'")),
        }
        i += 1;
    }

    let ttf_bytes = fs::read(&input_path)
        .map_err(|e| format!("failed to read '{}': {e}", input_path.display()))?;
    let codepoints = astralis_codepoints();

    let afnt_bytes = bake_atlas(&ttf_bytes, &sizes, &codepoints, alpha_format)?;

    // Self-verify round-trip with astralis_font::FontAtlas before writing to disk.
    let atlas = FontAtlas::from_bytes(&afnt_bytes)
        .map_err(|e| format!("baked AFNT failed self-validation: {e}"))?;

    if let Some(parent) = Path::new(&output_path).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("failed to create '{}': {e}", parent.display()))?;
        }
    }
    fs::write(&output_path, &afnt_bytes)
        .map_err(|e| format!("failed to write '{}': {e}", output_path.display()))?;

    println!(
        "Baked {} -> {} ({} bytes / {:.1} KiB, format={:?}, faces={}, total_glyphs={})",
        input_path.display(),
        output_path.display(),
        afnt_bytes.len(),
        (afnt_bytes.len() as f64) / 1024.0,
        atlas.alpha_format(),
        atlas.face_count(),
        atlas.total_glyphs()
    );
    for face in atlas.faces() {
        println!(
            "  {}px: glyphs={}, ascender={}, descender={}, line_height={}, default_advance={}",
            face.size_px(),
            face.glyph_count(),
            face.ascender(),
            face.descender(),
            face.line_height(),
            face.default_advance()
        );
    }

    if let Some(ref text) = preview_text {
        for &sz in &sizes {
            render_ascii_preview(&atlas, sz, text);
        }
    }

    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("fontbake error: {err}");
        process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ksx1001::{KSX1001_HANGUL, UI_SYMBOLS};

    /// Builds a minimal valid TrueType font in memory with a Format 12 `cmap`
    /// (covering BMP + supplementary U+1F600) and both a simple glyph (gid 1)
    /// and a compound glyph (gid 2, scaled 0.5x + translated) to verify both features.
    fn build_synthetic_ttf_format12_and_compound() -> Vec<u8> {
        let mut head = vec![0u8; 54];
        head[18..20].copy_from_slice(&1000u16.to_be_bytes()); // unitsPerEm
        head[50..52].copy_from_slice(&1i16.to_be_bytes()); // indexToLocFormat = 1 (long)

        let mut maxp = vec![0u8; 6];
        maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
        maxp[4..6].copy_from_slice(&3u16.to_be_bytes()); // 3 glyphs: .notdef, simple, compound

        let mut hhea = vec![0u8; 36];
        hhea[4..6].copy_from_slice(&800i16.to_be_bytes()); // ascender
        hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes()); // descender
        hhea[34..36].copy_from_slice(&3u16.to_be_bytes()); // numberOfHMetrics

        let mut hmtx = Vec::new();
        for &(adv, lsb) in &[(500u16, 0i16), (600, 50), (700, 100)] {
            hmtx.extend_from_slice(&adv.to_be_bytes());
            hmtx.extend_from_slice(&lsb.to_be_bytes());
        }

        // cmap with Format 12 (platform 3, encoding 10):
        // Group 0: U+0041 ('A') -> gid 1
        // Group 1: U+1F600 ('😀') -> gid 2 (compound)
        let mut cmap = Vec::new();
        cmap.extend_from_slice(&0u16.to_be_bytes()); // version
        cmap.extend_from_slice(&1u16.to_be_bytes()); // numTables
        cmap.extend_from_slice(&3u16.to_be_bytes()); // platformID = 3
        cmap.extend_from_slice(&10u16.to_be_bytes()); // encodingID = 10
        cmap.extend_from_slice(&12u32.to_be_bytes()); // subtable offset = 12
        // Format 12 subtable (16 + 2*12 = 40 bytes)
        cmap.extend_from_slice(&12u16.to_be_bytes()); // format
        cmap.extend_from_slice(&0u16.to_be_bytes()); // reserved
        cmap.extend_from_slice(&40u32.to_be_bytes()); // length
        cmap.extend_from_slice(&0u32.to_be_bytes()); // language
        cmap.extend_from_slice(&2u32.to_be_bytes()); // numGroups
        // Group 0
        cmap.extend_from_slice(&0x0041u32.to_be_bytes());
        cmap.extend_from_slice(&0x0041u32.to_be_bytes());
        cmap.extend_from_slice(&1u32.to_be_bytes());
        // Group 1
        cmap.extend_from_slice(&0x1F600u32.to_be_bytes());
        cmap.extend_from_slice(&0x1F600u32.to_be_bytes());
        cmap.extend_from_slice(&2u32.to_be_bytes());

        // Simple glyph (gid 1): 400x600 square from (100,0) to (500,600)
        let mut g1 = Vec::new();
        g1.extend_from_slice(&1i16.to_be_bytes()); // numberOfContours = 1
        g1.extend_from_slice(&100i16.to_be_bytes()); // xMin
        g1.extend_from_slice(&0i16.to_be_bytes()); // yMin
        g1.extend_from_slice(&500i16.to_be_bytes()); // xMax
        g1.extend_from_slice(&600i16.to_be_bytes()); // yMax
        g1.extend_from_slice(&3u16.to_be_bytes()); // endPtsOfContours[0] = 3
        g1.extend_from_slice(&0u16.to_be_bytes()); // instructionLength = 0
        // 4 points, all on-curve, 16-bit signed deltas (flags = 0x01)
        g1.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
        // dx: +100, +400, 0, -400
        for dx in [100i16, 400, 0, -400] {
            g1.extend_from_slice(&dx.to_be_bytes());
        }
        // dy: 0, 0, +600, 0
        for dy in [0i16, 0, 600, 0] {
            g1.extend_from_slice(&dy.to_be_bytes());
        }
        while g1.len() % 4 != 0 {
            g1.push(0);
        }

        // Compound glyph (gid 2): two copies of gid 1, scaled by 0.5x (F2Dot14 = 8192)
        // Component 0: gid 1, offset (0, 0), scale 0.5
        // Component 1: gid 1, offset (300, 200), scale 0.5
        let mut g2 = Vec::new();
        g2.extend_from_slice(&(-1i16).to_be_bytes()); // numberOfContours = -1 (compound)
        g2.extend_from_slice(&0i16.to_be_bytes());
        g2.extend_from_slice(&0i16.to_be_bytes());
        g2.extend_from_slice(&600i16.to_be_bytes());
        g2.extend_from_slice(&500i16.to_be_bytes());
        // Component 0: ARG_1_AND_2_ARE_WORDS (1) | ARGS_ARE_XY_VALUES (2) | WE_HAVE_A_SCALE (8) | MORE_COMPONENTS (0x20)
        g2.extend_from_slice(&(0x0001u16 | 0x0002 | 0x0008 | 0x0020).to_be_bytes());
        g2.extend_from_slice(&1u16.to_be_bytes()); // gid 1
        g2.extend_from_slice(&0i16.to_be_bytes()); // dx = 0
        g2.extend_from_slice(&0i16.to_be_bytes()); // dy = 0
        g2.extend_from_slice(&8192i16.to_be_bytes()); // scale = 0.5
        // Component 1: last component
        g2.extend_from_slice(&(0x0001u16 | 0x0002 | 0x0008).to_be_bytes());
        g2.extend_from_slice(&1u16.to_be_bytes()); // gid 1
        g2.extend_from_slice(&300i16.to_be_bytes()); // dx = 300
        g2.extend_from_slice(&200i16.to_be_bytes()); // dy = 200
        g2.extend_from_slice(&8192i16.to_be_bytes()); // scale = 0.5
        while g2.len() % 4 != 0 {
            g2.push(0);
        }

        let g1_off = 0u32;
        let g2_off = g1.len() as u32;
        let g_end = (g1.len() + g2.len()) as u32;
        let mut glyf = Vec::new();
        glyf.extend_from_slice(&g1);
        glyf.extend_from_slice(&g2);

        // loca (format 1, 4 offsets for 3 glyphs: gid 0 empty, gid 1 = g1, gid 2 = g2)
        let mut loca = Vec::new();
        for off in [0u32, g1_off, g2_off, g_end] {
            loca.extend_from_slice(&off.to_be_bytes());
        }

        let tables: [(&[u8; 4], Vec<u8>); 7] = [
            (b"cmap", cmap),
            (b"glyf", glyf),
            (b"head", head),
            (b"hhea", hhea),
            (b"hmtx", hmtx),
            (b"loca", loca),
            (b"maxp", maxp),
        ];

        let mut ttf = Vec::new();
        ttf.extend_from_slice(&0x0001_0000u32.to_be_bytes());
        ttf.extend_from_slice(&(tables.len() as u16).to_be_bytes());
        ttf.extend_from_slice(&[0u8; 6]); // searchRange, entrySelector, rangeShift

        let mut data_off = 12 + tables.len() * 16;
        let mut offsets = Vec::new();
        for (_, tbl) in &tables {
            offsets.push(data_off);
            data_off += (tbl.len() + 3) & !3;
        }

        for ((tag, tbl), off) in tables.iter().zip(offsets.iter()) {
            ttf.extend_from_slice(*tag);
            ttf.extend_from_slice(&0u32.to_be_bytes()); // checksum
            ttf.extend_from_slice(&(*off as u32).to_be_bytes());
            ttf.extend_from_slice(&(tbl.len() as u32).to_be_bytes());
        }

        for (_, tbl) in &tables {
            ttf.extend_from_slice(tbl);
            while ttf.len() % 4 != 0 {
                ttf.push(0);
            }
        }
        ttf
    }

    #[test]
    fn ksx1001_table_is_complete_and_sorted() {
        assert_eq!(KSX1001_HANGUL.len(), 2350);
        for w in KSX1001_HANGUL.windows(2) {
            assert!(w[0] < w[1], "KSX1001 not strictly sorted at 0x{:04X}", w[0]);
        }
        for &cp in &KSX1001_HANGUL {
            assert!((0xAC00..=0xD7A3).contains(&cp));
        }

        let all = astralis_codepoints();
        for w in all.windows(2) {
            assert!(w[0] < w[1]);
        }
        // ASCII printable
        for cp in 0x20u32..=0x7Eu32 {
            assert!(all.binary_search(&cp).is_ok());
        }
        // Hangul Compatibility Jamo
        for cp in 0x3131u32..=0x3163u32 {
            assert!(all.binary_search(&cp).is_ok());
        }
        // Required UI symbols
        for ch in "←→↑↓▲▼●○★✓✕×÷±─│┌┐└┘…°©™₩".chars() {
            assert!(all.binary_search(&(ch as u32)).is_ok(), "missing symbol {ch}");
        }
        assert!(UI_SYMBOLS.len() >= 25);
    }

    #[test]
    fn cmap_format12_and_compound_glyph_parsing() {
        let raw = build_synthetic_ttf_format12_and_compound();
        let font = TrueTypeFont::parse(&raw).expect("synthetic TTF should parse");
        assert_eq!(font.glyph_id('A' as u32), 1);
        assert_eq!(font.glyph_id(0x1F600), 2);
        assert_eq!(font.glyph_id('Z' as u32), 0);

        assert!(!font.is_compound_glyph(1).unwrap());
        assert!(font.is_compound_glyph(2).unwrap());

        let simple = font.glyph_outline(1).unwrap();
        assert_eq!(simple.contours.len(), 1);
        let compound = font.glyph_outline(2).unwrap();
        assert_eq!(compound.contours.len(), 2);

        // Verify component 0 scaled 0.5x -> (50..250, 0..300) and component 1 -> (350..550, 200..500)
        let xs0: Vec<f32> = compound.contours[0].iter().map(|p| p.x).collect();
        assert_eq!(xs0, vec![50.0, 250.0, 250.0, 50.0]);
        let xs1: Vec<f32> = compound.contours[1].iter().map(|p| p.x).collect();
        let ys1: Vec<f32> = compound.contours[1].iter().map(|p| p.y).collect();
        assert_eq!(xs1, vec![350.0, 550.0, 550.0, 350.0]);
        assert_eq!(ys1, vec![200.0, 200.0, 500.0, 500.0]);

        // Rasterize compound glyph at 20px and verify non-empty anti-aliased ink
        let rast = rasterize_outline(&compound, 20.0 / 1000.0, 1);
        assert!(rast.width >= 8 && rast.height >= 8);
        assert!(rast.alpha_u8.iter().any(|&a| a == 255));
    }

    #[test]
    fn parse_nanum_gothic_simple_and_compound_glyphs() {
        let ttf_bytes = fs::read(DEFAULT_TTF_PATH)
            .expect("NanumGothic.ttf must be installed at /usr/share/fonts/truetype/nanum/NanumGothic.ttf");
        let font = TrueTypeFont::parse(&ttf_bytes).expect("NanumGothic.ttf must parse cleanly");

        assert_eq!(font.units_per_em, 1000);
        assert!(font.ascender > 0 && font.descender < 0);
        assert!(font.num_glyphs > 10_000);

        // Verify real compound glyphs inside NanumGothic.ttf decode and rasterize cleanly
        let mut tested_compounds = 0usize;
        for gid in 9333u16..9345u16 {
            if font.is_compound_glyph(gid).unwrap() {
                let outline = font.glyph_outline(gid).unwrap();
                assert!(!outline.is_empty(), "compound gid {gid} produced empty outline");
                let rast = rasterize_outline(&outline, 16.0 / 1000.0, 1);
                assert!(rast.width >= 6 && rast.height >= 6, "compound gid {gid} bbox too small");
                assert!(rast.alpha_u8.iter().any(|&a| a > 128));
                tested_compounds += 1;
            }
        }
        assert!(tested_compounds >= 5, "expected real compound glyphs in NanumGothic.ttf");
    }

    #[test]
    fn bake_and_verify_korean_os_strings_ui_symbols_and_budget() {
        let ttf_bytes = fs::read(DEFAULT_TTF_PATH)
            .expect("NanumGothic.ttf must exist for integration test");
        let codepoints = astralis_codepoints();
        let afnt_bytes = bake_atlas(&ttf_bytes, DEFAULT_SIZES, &codepoints, AlphaFormat::A4)
            .expect("baking NanumGothic into .afnt must succeed");

        // Enforce compact size budget (<= 1.2 MiB = 1,258,291 bytes)
        const MAX_BUDGET_BYTES: usize = 1_258_291;
        assert!(
            afnt_bytes.len() <= MAX_BUDGET_BYTES,
            "baked .afnt size {} exceeds 1.2 MiB budget ({MAX_BUDGET_BYTES})",
            afnt_bytes.len()
        );

        let atlas = FontAtlas::from_bytes(&afnt_bytes).expect("baked .afnt must validate cleanly");
        assert_eq!(atlas.alpha_format(), AlphaFormat::A4);
        assert_eq!(atlas.face_count(), 3);

        for &sz in DEFAULT_SIZES {
            let face = atlas.face_exact(sz).expect("size face must exist");
            assert!(
                face.glyph_count() >= 95 + 25 + 51 + 2350,
                "size {sz}px missing glyphs: {}",
                face.glyph_count()
            );
        }

        // Verify required Korean OS UI strings have non-empty ink and sane bounding boxes
        let korean_phrases = [
            "아스트랄리스",
            "지금 설치",
            "파일 탐색기",
            "작업 관리자",
            "제어판",
            "자동 업데이트",
        ];

        for &sz in DEFAULT_SIZES {
            for phrase in korean_phrases {
                let (w, h) = atlas.measure_str(sz, phrase);
                assert!(w > sz as u32 * 2, "phrase '{phrase}' @ {sz}px too narrow: {w}");
                assert!(h >= sz as u32, "phrase '{phrase}' @ {sz}px height too small: {h}");

                for ch in phrase.chars() {
                    let g = atlas
                        .glyph_exact(sz, ch)
                        .unwrap_or_else(|| panic!("missing char '{ch}' at {sz}px"));
                    if ch == ' ' {
                        assert!(g.is_empty());
                        assert!(g.advance >= 2 && g.advance <= sz);
                    } else {
                        assert!(
                            g.width >= 5 && g.width <= (sz as u8) + 4,
                            "insane width {} for '{ch}' @ {sz}px",
                            g.width
                        );
                        assert!(
                            g.height >= 6 && g.height <= (sz as u8) + 6,
                            "insane height {} for '{ch}' @ {sz}px",
                            g.height
                        );
                        assert!(
                            g.advance >= sz / 2 && g.advance <= sz + 4,
                            "insane advance {} for '{ch}' @ {sz}px",
                            g.advance
                        );
                        let mut ink = 0usize;
                        let mut max_a = 0u8;
                        let mut has_aa_edge = false;
                        g.for_each_pixel(|_, _, a| {
                            ink += 1;
                            if a > max_a {
                                max_a = a;
                            }
                            if a > 0 && a < 255 {
                                has_aa_edge = true;
                            }
                        });
                        assert!(ink >= 15, "Korean glyph '{ch}' @ {sz}px has too little ink: {ink}");
                        assert!(max_a >= 200, "Korean glyph '{ch}' @ {sz}px peak alpha too low: {max_a}");
                        assert!(has_aa_edge, "Korean glyph '{ch}' @ {sz}px lacks anti-aliased edges");
                    }
                }

                // Render phrase onto a real ARGB framebuffer and confirm non-empty blended pixels
                let fb_w = (w as usize) + 16;
                let fb_h = (h as usize) + 16;
                let mut fb = vec![0xFF10_1820u32; fb_w * fb_h];
                let drawn = atlas.draw_text(&mut fb, fb_w, fb_h, fb_w, sz, 4, 4, phrase, 0xFFFF_FFFF);
                assert_eq!(drawn, (w, h));
                let changed = fb.iter().filter(|&&px| px != 0xFF10_1820).count();
                assert!(changed >= 40, "rendered '{phrase}' @ {sz}px touched only {changed} px");
            }

            // Verify all 25 required UI symbols (including synthetic ✓ and ✕) have non-empty ink
            for ch in "←→↑↓▲▼●○★✓✕×÷±─│┌┐└┘…°©™₩".chars() {
                let g = atlas
                    .glyph_exact(sz, ch)
                    .unwrap_or_else(|| panic!("missing UI symbol '{ch}' (U+{:04X}) @ {sz}px", ch as u32));
                assert!(
                    !g.is_empty(),
                    "UI symbol '{ch}' (U+{:04X}) @ {sz}px has empty bitmap",
                    ch as u32
                );
                let mut ink = 0usize;
                g.for_each_pixel(|_, _, _| ink += 1);
                assert!(ink >= 4, "UI symbol '{ch}' @ {sz}px has insufficient ink: {ink}");
            }
        }
    }

    #[test]
    fn baked_asset_on_disk_is_valid_and_deterministic() {
        let asset_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../assets/astralis_font.afnt");
        let on_disk = fs::read(&asset_path)
            .unwrap_or_else(|e| panic!("failed to read baked asset {}: {e}", asset_path.display()));
        assert!(on_disk.len() <= 1_258_291, "asset exceeds 1.2 MiB budget");

        let atlas = FontAtlas::from_bytes(&on_disk).expect("on-disk astralis_font.afnt must parse");
        assert_eq!(atlas.face_count(), 3);
        assert_eq!(atlas.total_glyphs(), 2547 * 3);
        for &sz in DEFAULT_SIZES {
            assert_eq!(atlas.face_exact(sz).unwrap().glyph_count(), 2547);
        }

        // Verify byte-for-byte determinism against fresh bake from NanumGothic.ttf
        let ttf_bytes = fs::read(DEFAULT_TTF_PATH).expect("NanumGothic.ttf readable");
        let rebaked = bake_atlas(&ttf_bytes, DEFAULT_SIZES, &astralis_codepoints(), AlphaFormat::A4)
            .expect("rebake must succeed");
        assert_eq!(on_disk, rebaked, "assets/astralis_font.afnt is out of sync with fontbake");
    }
}
