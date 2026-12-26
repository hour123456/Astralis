//! Anti-aliased Korean/English bitmap font atlas reader (`.afnt`) and built-in
//! 8x16 ASCII fallback renderer for Astralis OS.
//!
//! This crate has zero external dependencies (only workspace `astralis-abi`) and
//! compiles cleanly for both bare-metal `x86_64-unknown-none` kernels and Linux host tools.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod atlas;
pub mod fallback;
pub mod format;

pub use astralis_abi::Language;
pub use atlas::{blend_argb, div255_round, FaceIter, FontAtlas, FontFace, FontRenderer, Glyph};
pub use fallback::{
    FallbackFont8x16, FALLBACK_ASCII_8X16, FALLBACK_GLYPH_HEIGHT, FALLBACK_GLYPH_WIDTH,
    FALLBACK_UNKNOWN_GLYPH,
};
pub use format::{
    quantize_u8_to_u4, AfntBuilder, AfntHeader, AlphaFormat, FaceDescriptor, FaceInput, FontError,
    GlyphInput, GlyphRecord, AFNT_FACE_ENTRY_SIZE, AFNT_FLAG_ALPHA_MASK, AFNT_GLYPH_ENTRY_SIZE,
    AFNT_HEADER_SIZE, AFNT_MAGIC, AFNT_VERSION,
};

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::vec::Vec;

    fn sample_atlas_bytes(alpha_format: AlphaFormat) -> Vec<u8> {
        let mut builder = AfntBuilder::new(alpha_format);

        // Intentionally add faces out of order to verify builder sorts ascending by size_px.
        builder.add_face(FaceInput {
            size_px: 22,
            ascender: 20,
            descender: -5,
            line_height: 26,
            default_advance: 13,
            glyphs: vec![
                GlyphInput {
                    codepoint: '아' as u32,
                    width: 4,
                    height: 4,
                    bearing_x: 1,
                    bearing_y: 16,
                    advance: 20,
                    alpha_u8: vec![
                        0, 85, 170, 255, //
                        85, 255, 255, 170, //
                        170, 255, 255, 85, //
                        255, 170, 85, 0,
                    ],
                },
                GlyphInput {
                    codepoint: 'A' as u32,
                    width: 3,
                    height: 5,
                    bearing_x: 1,
                    bearing_y: 15,
                    advance: 13,
                    alpha_u8: vec![
                        0, 255, 0, //
                        255, 0, 255, //
                        255, 255, 255, //
                        255, 0, 255, //
                        255, 0, 255,
                    ],
                },
                GlyphInput {
                    codepoint: ' ' as u32,
                    width: 0,
                    height: 0,
                    bearing_x: 0,
                    bearing_y: 0,
                    advance: 6,
                    alpha_u8: Vec::new(),
                },
            ],
        });

        builder.add_face(FaceInput {
            size_px: 14,
            ascender: 13,
            descender: -3,
            line_height: 17,
            default_advance: 8,
            glyphs: vec![
                GlyphInput {
                    codepoint: '한' as u32,
                    width: 3,
                    height: 3,
                    bearing_x: 1,
                    bearing_y: 11,
                    advance: 13,
                    alpha_u8: vec![17, 119, 255, 68, 255, 136, 255, 187, 34],
                },
                GlyphInput {
                    codepoint: 'A' as u32,
                    width: 2,
                    height: 3,
                    bearing_x: 1,
                    bearing_y: 10,
                    advance: 9,
                    alpha_u8: vec![128, 255, 255, 255, 255, 64],
                },
                GlyphInput {
                    codepoint: ' ' as u32,
                    width: 0,
                    height: 0,
                    bearing_x: 0,
                    bearing_y: 0,
                    advance: 4,
                    alpha_u8: Vec::new(),
                },
            ],
        });

        builder.encode()
    }

    #[test]
    fn div255_round_is_bit_exact_for_all_8bit_products() {
        for x in 0u32..=65_025 {
            assert_eq!(div255_round(x), (x + 127) / 255, "mismatch at x={x}");
        }
    }

    #[test]
    fn blend_argb_exact_compositing() {
        let bg = 0xFF10_2030u32;
        let white = 0xFFFF_FFFFu32;

        assert_eq!(blend_argb(bg, white, 0), bg);
        assert_eq!(blend_argb(bg, white, 255), white);

        // ~50% coverage white over pure black -> mid gray
        let mid = blend_argb(0xFF00_0000, 0xFFFF_FFFF, 128);
        assert_eq!(mid, 0xFF80_8080);

        // Semi-transparent foreground (alpha=0x80) at full glyph coverage
        let half_fg = blend_argb(0xFF00_0000, 0x80FF_0000, 255);
        assert_eq!(half_fg, 0xFF80_0000);

        // Transparent foreground alpha yields background unchanged
        assert_eq!(blend_argb(bg, 0x00FF_FFFF, 255), bg);
    }

    #[test]
    fn roundtrip_a8_and_a4_atlases_and_binary_search() {
        for fmt in [AlphaFormat::A8, AlphaFormat::A4] {
            let bytes = sample_atlas_bytes(fmt);
            let atlas = FontAtlas::from_bytes(&bytes).expect("valid AFNT should parse");

            assert_eq!(atlas.header().version, AFNT_VERSION);
            assert_eq!(atlas.alpha_format(), fmt);
            assert_eq!(atlas.face_count(), 2);
            assert_eq!(atlas.total_glyphs(), 6);

            // Faces are sorted ascending: 14px then 22px
            let sizes: Vec<u16> = atlas.faces().map(|f| f.size_px()).collect();
            assert_eq!(sizes, vec![14, 22]);

            // Exact & nearest face lookup
            assert!(atlas.face_exact(14).is_some());
            assert!(atlas.face_exact(16).is_none());
            assert_eq!(atlas.face(15).size_px(), 14);
            assert_eq!(atlas.face(18).size_px(), 22); // equidistant tie-breaks larger
            assert_eq!(atlas.face(20).size_px(), 22);

            // Glyph lookup: ASCII + Korean + space + missing
            let space = atlas.glyph(14, ' ').expect("space glyph present");
            assert!(space.is_empty());
            assert_eq!(space.advance, 4);

            let han = atlas.glyph(14, '한').expect("Korean '한' glyph present");
            assert_eq!((han.width, han.height), (3, 3));
            assert_eq!((han.bearing_x, han.bearing_y, han.advance), (1, 11, 13));
            // Every value in '한' is a multiple of 17, so both A8 and A4 preserve it exactly!
            assert_eq!(han.alpha_at(0, 0), 17);
            assert_eq!(han.alpha_at(1, 0), 119);
            assert_eq!(han.alpha_at(2, 0), 255);
            assert_eq!(han.alpha_at(1, 1), 255);
            assert_eq!(han.alpha_at(2, 2), 34);
            assert_eq!(han.alpha_at(99, 99), 0);

            let mut expanded = [0u8; 9];
            han.expand_to_a8(&mut expanded);
            assert_eq!(expanded, [17, 119, 255, 68, 255, 136, 255, 187, 34]);

            // Glyph '아' exists only in 22px face
            assert!(atlas.glyph(14, '아').is_none());
            let a_ko = atlas.glyph(22, '아').expect("Korean '아' present at 22px");
            assert_eq!((a_ko.width, a_ko.height, a_ko.advance), (4, 4, 20));
            assert_eq!(a_ko.alpha_at(3, 0), 255);
            assert_eq!(a_ko.alpha_at(0, 0), 0);
            assert_eq!(a_ko.alpha_at(1, 0), 85);

            // Unknown glyph returns None
            assert!(atlas.glyph(14, '🚀').is_none());
        }

        // Verify A4 is strictly smaller than A8 on non-empty bitmaps
        let a8 = sample_atlas_bytes(AlphaFormat::A8);
        let a4 = sample_atlas_bytes(AlphaFormat::A4);
        assert!(a4.len() < a8.len());
    }

    #[test]
    fn measure_and_draw_text_including_multiline_clipping_and_fallback_box() {
        let bytes = sample_atlas_bytes(AlphaFormat::A4);
        let atlas = FontAtlas::from_bytes(&bytes).unwrap();

        assert_eq!(atlas.measure_str(14, ""), (0, 0));
        // "A 한" = 9 + 4 + 13 = 26, height = 17
        assert_eq!(atlas.measure_str(14, "A 한"), (26, 17));
        // Multi-line: line 1 "A 한" (26), line 2 "한한" (26), total height = 34
        assert_eq!(atlas.measure_str(14, "A 한\n한한"), (26, 34));
        // Tab: space_advance=4 -> tab_w=16; "A\tA" -> 9 -> tab to 16 -> +9 = 25
        assert_eq!(atlas.measure_str(14, "A\tA"), (25, 17));

        // Draw onto a 64x48 dark framebuffer
        let w = 64usize;
        let h = 48usize;
        let mut fb = vec![0xFF00_0000u32; w * h];
        let measured = atlas.draw_text(&mut fb, w, h, w, 14, 4, 4, "A 한?", 0xFFFF_FFFF);
        assert_eq!(measured, atlas.measure_str(14, "A 한?"));

        // Verify pixels were actually drawn for 'A', '한', and the fallback box for '?'
        let lit_pixels = fb.iter().filter(|&&px| px != 0xFF00_0000).count();
        assert!(lit_pixels > 20, "expected glyph + fallback box ink, got {lit_pixels}");

        // Check exact pixel position of '한':
        // pen_x after "A " = 4 + 9 + 4 = 17, bearing_x = 1 -> gx = 18
        // baseline_y = 4 + 13 = 17, bearing_y = 11 -> gy = 6
        // '한' (1,1) has alpha 255 -> (19, 7) must be pure white
        assert_eq!(fb[7 * w + 19], 0xFFFF_FFFF);

        // Verify fallback box for unknown '?' is hollow (border lit, interior black)
        // pen_x after "A 한" = 4 + 26 = 30; bx = 31, box_w = 6, box_h = 10, by = 17 - 10 = 7
        assert_eq!(fb[7 * w + 31], 0xFFFF_FFFF); // top-left border corner
        assert_eq!(fb[9 * w + 33], 0xFF00_0000); // hollow center

        // Clipped draw must never touch pixels outside clip rect
        let mut clipped_fb = vec![0xFF00_0000u32; w * h];
        atlas.draw_text_clipped(
            &mut clipped_fb,
            w,
            h,
            w,
            18,
            6,
            2,
            2,
            14,
            4,
            4,
            "A 한",
            0xFF00_FF00,
        );
        for py in 0..h {
            for px in 0..w {
                let inside = (18..20).contains(&px) && (6..8).contains(&py);
                if !inside {
                    assert_eq!(clipped_fb[py * w + px], 0xFF00_0000);
                }
            }
        }
        assert_ne!(clipped_fb[7 * w + 19], 0xFF00_0000);

        // Shadow draw writes both shadow and foreground
        let mut shadow_fb = vec![0xFF00_0000u32; w * h];
        atlas.draw_text_shadow(
            &mut shadow_fb,
            w,
            h,
            w,
            14,
            4,
            4,
            "한",
            0xFFFF_FFFF,
            0xFF00_00FF,
            2,
            2,
        );
        let has_white = shadow_fb.contains(&0xFFFF_FFFF);
        let has_blue_shadow = shadow_fb.iter().any(|&c| (c & 0xFF) > 0 && (c >> 16 & 0xFF) == 0);
        assert!(has_white && has_blue_shadow);
    }

    #[test]
    fn rejects_corrupt_afnt_inputs() {
        assert_eq!(FontAtlas::from_bytes(&[0u8; 10]).unwrap_err(), FontError::TooShort);

        let valid = sample_atlas_bytes(AlphaFormat::A4);

        let mut bad_magic = valid.clone();
        bad_magic[0] = b'X';
        assert_eq!(FontAtlas::from_bytes(&bad_magic).unwrap_err(), FontError::InvalidMagic);

        let mut bad_ver = valid.clone();
        bad_ver[4..6].copy_from_slice(&99u16.to_le_bytes());
        assert_eq!(
            FontAtlas::from_bytes(&bad_ver).unwrap_err(),
            FontError::UnsupportedVersion(99)
        );

        let mut bad_alpha = valid.clone();
        bad_alpha[6..8].copy_from_slice(&3u16.to_le_bytes());
        assert_eq!(
            FontAtlas::from_bytes(&bad_alpha).unwrap_err(),
            FontError::UnsupportedAlphaFormat(3)
        );

        let mut bad_flags = valid.clone();
        bad_flags[6..8].copy_from_slice(&0x0010u16.to_le_bytes());
        assert_eq!(
            FontAtlas::from_bytes(&bad_flags).unwrap_err(),
            FontError::UnsupportedFlags(0x0010)
        );

        let mut no_faces = valid.clone();
        no_faces[8..10].copy_from_slice(&0u16.to_le_bytes());
        assert_eq!(FontAtlas::from_bytes(&no_faces).unwrap_err(), FontError::NoFaces);

        // Truncated bitmap pool
        let truncated = &valid[..valid.len() - 2];
        assert_eq!(FontAtlas::from_bytes(truncated).unwrap_err(), FontError::OutOfBounds);

        // Corrupt unsorted face sizes (swap face 0 and face 1 size_px)
        let mut unsorted_faces = valid.clone();
        let face0 = AFNT_HEADER_SIZE;
        let face1 = AFNT_HEADER_SIZE + AFNT_FACE_ENTRY_SIZE;
        unsorted_faces[face0..face0 + 2].copy_from_slice(&22u16.to_le_bytes());
        unsorted_faces[face1..face1 + 2].copy_from_slice(&14u16.to_le_bytes());
        assert_eq!(
            FontAtlas::from_bytes(&unsorted_faces).unwrap_err(),
            FontError::UnsortedFaces
        );

        // Corrupt unsorted glyph codepoints inside face 0
        let mut unsorted_glyphs = valid.clone();
        let hdr = AfntHeader::parse(&valid).unwrap();
        let g0 = hdr.glyph_table_offset as usize;
        let g1 = g0 + AFNT_GLYPH_ENTRY_SIZE;
        unsorted_glyphs[g0..g0 + 4].copy_from_slice(&0xFFFFu32.to_le_bytes());
        unsorted_glyphs[g1..g1 + 4].copy_from_slice(&0x0020u32.to_le_bytes());
        assert_eq!(
            FontAtlas::from_bytes(&unsorted_glyphs).unwrap_err(),
            FontError::UnsortedGlyphs
        );
    }

    #[test]
    fn fallback_8x16_ascii_font_and_renderer_fallback() {
        // Space has zero ink; all visible ASCII 0x21..=0x7E have non-zero ink
        assert!(FallbackFont8x16::glyph_rows(' ').iter().all(|&b| b == 0));
        for code in 0x21u8..=0x7Eu8 {
            let ch = code as char;
            let ink: u32 = FallbackFont8x16::glyph_rows(ch)
                .iter()
                .map(|b| b.count_ones())
                .sum();
            assert!(ink >= 4, "ASCII char '{ch}' (0x{code:02X}) has too little ink: {ink}");
        }

        // Non-ASCII maps to unknown fallback box
        assert_eq!(FallbackFont8x16::glyph_rows('한'), &FALLBACK_UNKNOWN_GLYPH);

        assert_eq!(FallbackFont8x16::measure_str("Astralis"), (64, 16));
        assert_eq!(FallbackFont8x16::measure_str("Hi\nOS"), (16, 32));
        assert_eq!(FallbackFont8x16::measure_str_scaled("OS", 2), (32, 32));

        // FontRenderer seamlessly falls back on invalid/empty bytes
        let fb_renderer = FontRenderer::from_bytes_or_fallback(b"not-an-afnt");
        assert!(!fb_renderer.has_atlas());
        let mut buf = vec![0xFF00_0000u32; 128 * 48];
        let dim = fb_renderer.draw_text(&mut buf, 128, 48, 128, 16, 2, 2, "Astralis", 0xFFFF_FFFF);
        assert_eq!(dim, (64, 16));
        assert!(buf.iter().any(|&px| px == 0xFFFF_FFFF));

        // And switches to Atlas mode when given valid bytes
        let bytes = sample_atlas_bytes(AlphaFormat::A4);
        let atlas_renderer = FontRenderer::from_bytes_or_fallback(&bytes);
        assert!(atlas_renderer.has_atlas());
        assert_eq!(atlas_renderer.measure_str(14, "A 한"), (26, 17));
    }
}
