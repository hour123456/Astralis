//! Release manifest parser/serializer (JSON & `key=value`) and `.aupd` signed
//! update package container format for Astralis OS.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use core::fmt;

use astralis_abi::UpdateManifest;

use crate::ed25519::{sign, verify, PUBLIC_KEY_LEN, SEED_LEN, SIGNATURE_LEN};
use crate::sha::{ct_eq, from_hex_fixed, sha256, to_hex_lower, Sha256, SHA256_LEN};

/// 4-byte magic identifier at the start of every `.aupd` update package (`"AUPD"`).
pub const AUPD_MAGIC: [u8; 4] = *b"AUPD";

/// Current `.aupd` binary container format version.
pub const AUPD_VERSION: u16 = 1;

/// Fixed byte length of the `.aupd` binary header.
pub const AUPD_HEADER_SIZE: usize = 160;

/// Header flag indicating that an optional `INITRD.IMG` payload is embedded.
pub const AUPD_FLAG_HAS_INITRD: u16 = 1 << 0;

/// Maximum nesting depth permitted when skipping unknown JSON fields (prevents kernel stack overflow).
const MAX_JSON_SKIP_DEPTH: usize = 32;

/// Errors produced while parsing, verifying, or validating manifests and `.aupd` packages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BundleError {
    InvalidUtf8,
    InvalidManifestFormat(String),
    MissingField(&'static str),
    InvalidNumber(&'static str),
    InvalidHex(&'static str),
    InvalidSignature,
    ChecksumMismatch {
        component: &'static str,
    },
    InvalidMagic,
    UnsupportedVersion(u16),
    InvalidHeader(&'static str),
    TruncatedPackage,
    TrailingData,
    EmptyKernelPayload,
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidUtf8 => write!(f, "manifest is not valid UTF-8"),
            Self::InvalidManifestFormat(msg) => write!(f, "malformed manifest: {msg}"),
            Self::MissingField(field) => write!(f, "missing required manifest field '{field}'"),
            Self::InvalidNumber(field) => write!(f, "invalid integer in field '{field}'"),
            Self::InvalidHex(field) => write!(f, "invalid hex encoding in field '{field}'"),
            Self::InvalidSignature => write!(f, "Ed25519 signature verification failed"),
            Self::ChecksumMismatch { component } => {
                write!(f, "SHA-256 checksum mismatch for {component}")
            }
            Self::InvalidMagic => write!(f, "invalid .aupd package magic (expected 'AUPD')"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported .aupd package version {v}"),
            Self::InvalidHeader(reason) => write!(f, "invalid .aupd header: {reason}"),
            Self::TruncatedPackage => write!(f, "truncated .aupd package"),
            Self::TrailingData => write!(f, "unexpected trailing bytes in .aupd package"),
            Self::EmptyKernelPayload => write!(f, "kernel payload cannot be empty"),
        }
    }
}

// ============================================================================
// Canonical Manifest & Payload Hashing / Signing
// ============================================================================

/// Computes the canonical payload SHA-256 digest bound by [`UpdateManifest::sha256_hex`].
///
/// - For kernel-only updates (`initrd == None`), returns `SHA-256(kernel)`.
/// - When an initrd is included (`initrd == Some(initrd_bytes)`), returns a
///   length- and domain-separated digest over both `SHA-256(kernel)` and
///   `SHA-256(initrd_bytes)` so tampering with either payload or shifting bytes
///   across the boundary is unconditionally detected.
pub fn compute_payload_sha256(kernel: &[u8], initrd: Option<&[u8]>) -> [u8; SHA256_LEN] {
    match initrd {
        None => sha256(kernel),
        Some(initrd_bytes) => {
            let kernel_digest = sha256(kernel);
            let initrd_digest = sha256(initrd_bytes);
            let mut hasher = Sha256::new();
            hasher.update(b"ASTRALIS-PAYLOAD-V1\0");
            hasher.update(&(kernel.len() as u64).to_le_bytes());
            hasher.update(&kernel_digest);
            hasher.update(&(initrd_bytes.len() as u64).to_le_bytes());
            hasher.update(&initrd_digest);
            hasher.finalize()
        }
    }
}

fn escape_canonical_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

/// Builds the deterministic, format-independent byte sequence signed by
/// [`UpdateManifest::signature_hex`].
///
/// Both JSON and `key=value` representations of the same logical manifest produce
/// identical canonical signing bytes.
pub fn canonical_manifest_signing_bytes(manifest: &UpdateManifest) -> Vec<u8> {
    let text = format!(
        "ASTRALIS-UPDATE-MANIFEST-V1\n\
         version={}\n\
         channel={}\n\
         release_date={}\n\
         release_notes_ko={}\n\
         release_notes_en={}\n\
         package_url={}\n\
         package_size={}\n\
         sha256_hex={}\n\
         min_compatible_version={}\n",
        escape_canonical_value(&manifest.version),
        escape_canonical_value(&manifest.channel),
        escape_canonical_value(&manifest.release_date),
        escape_canonical_value(&manifest.release_notes_ko),
        escape_canonical_value(&manifest.release_notes_en),
        escape_canonical_value(&manifest.package_url),
        manifest.package_size,
        escape_canonical_value(&manifest.sha256_hex.to_ascii_lowercase()),
        escape_canonical_value(&manifest.min_compatible_version),
    );
    text.into_bytes()
}

/// Signs `manifest` in place using `seed`, storing the lowercase hex Ed25519
/// signature in `manifest.signature_hex`, and returns the corresponding public key.
pub fn sign_manifest(seed: &[u8; SEED_LEN], manifest: &mut UpdateManifest) -> [u8; PUBLIC_KEY_LEN] {
    manifest.sha256_hex = manifest.sha256_hex.to_ascii_lowercase();
    let msg = canonical_manifest_signing_bytes(manifest);
    let (pubkey, sig) = sign(seed, &msg);
    manifest.signature_hex = to_hex_lower(&sig);
    pubkey
}

/// Populates `manifest.sha256_hex` (and `package_size` if zero) from `(kernel, initrd)`
/// and signs `manifest` in place with `seed`. Returns the derived public key.
pub fn sign_manifest_for_payload(
    seed: &[u8; SEED_LEN],
    manifest: &mut UpdateManifest,
    kernel: &[u8],
    initrd: Option<&[u8]>,
) -> [u8; PUBLIC_KEY_LEN] {
    let payload_hash = compute_payload_sha256(kernel, initrd);
    manifest.sha256_hex = to_hex_lower(&payload_hash);
    if manifest.package_size == 0 {
        let total = (kernel.len() as u64).saturating_add(initrd.map_or(0, |b| b.len() as u64));
        manifest.package_size = total;
    }
    sign_manifest(seed, manifest)
}

/// Verifies `manifest.signature_hex` against `pubkey` over [`canonical_manifest_signing_bytes`].
pub fn verify_manifest_signature(
    manifest: &UpdateManifest,
    pubkey: &[u8; PUBLIC_KEY_LEN],
) -> Result<(), BundleError> {
    let sig: [u8; SIGNATURE_LEN] =
        from_hex_fixed(&manifest.signature_hex).ok_or(BundleError::InvalidHex("signature_hex"))?;
    let msg = canonical_manifest_signing_bytes(manifest);
    if verify(pubkey, &msg, &sig) {
        Ok(())
    } else {
        Err(BundleError::InvalidSignature)
    }
}

/// Verifies that `(kernel, initrd)` matches `manifest.sha256_hex` in constant time.
pub fn verify_payload_checksum(
    manifest: &UpdateManifest,
    kernel: &[u8],
    initrd: Option<&[u8]>,
) -> Result<(), BundleError> {
    let expected: [u8; SHA256_LEN] =
        from_hex_fixed(&manifest.sha256_hex).ok_or(BundleError::InvalidHex("sha256_hex"))?;
    let actual = compute_payload_sha256(kernel, initrd);
    if ct_eq(&expected, &actual) {
        Ok(())
    } else {
        Err(BundleError::ChecksumMismatch {
            component: if initrd.is_some() {
                "kernel+initrd payload"
            } else {
                "kernel payload"
            },
        })
    }
}

// ============================================================================
// Manifest Parsing & Serialization (JSON and key=value)
// ============================================================================

/// Parses a UTF-8 manifest in either JSON or `key=value` format (auto-detected).
pub fn parse_manifest(input: &str) -> Result<UpdateManifest, BundleError> {
    let trimmed = input.trim_start_matches('\u{feff}').trim();
    if trimmed.is_empty() {
        return Err(BundleError::InvalidManifestFormat(String::from(
            "empty manifest input",
        )));
    }
    if trimmed.starts_with('{') {
        parse_manifest_json(trimmed)
    } else {
        parse_manifest_kv(trimmed)
    }
}

/// Parses raw UTF-8 manifest bytes (JSON or `key=value`).
pub fn parse_manifest_bytes(bytes: &[u8]) -> Result<UpdateManifest, BundleError> {
    let text = core::str::from_utf8(bytes).map_err(|_| BundleError::InvalidUtf8)?;
    parse_manifest(text)
}

/// Serializes an [`UpdateManifest`] into clean, escaped JSON.
pub fn serialize_manifest_json(manifest: &UpdateManifest) -> String {
    let mut out = String::from("{\n");
    push_json_kv_str(&mut out, "version", &manifest.version, true);
    push_json_kv_str(&mut out, "channel", &manifest.channel, true);
    push_json_kv_str(&mut out, "release_date", &manifest.release_date, true);
    push_json_kv_str(&mut out, "release_notes_ko", &manifest.release_notes_ko, true);
    push_json_kv_str(&mut out, "release_notes_en", &manifest.release_notes_en, true);
    push_json_kv_str(&mut out, "package_url", &manifest.package_url, true);
    out.push_str(&format!("  \"package_size\": {},\n", manifest.package_size));
    push_json_kv_str(&mut out, "sha256_hex", &manifest.sha256_hex, true);
    push_json_kv_str(&mut out, "signature_hex", &manifest.signature_hex, true);
    push_json_kv_str(
        &mut out,
        "min_compatible_version",
        &manifest.min_compatible_version,
        false,
    );
    out.push_str("}\n");
    out
}

fn push_json_kv_str(out: &mut String, key: &str, val: &str, comma: bool) {
    out.push_str("  \"");
    out.push_str(key);
    out.push_str("\": \"");
    for ch in val.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\x08' => out.push_str("\\b"),
            '\x0c' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    if comma {
        out.push_str("\",\n");
    } else {
        out.push_str("\"\n");
    }
}

/// Serializes an [`UpdateManifest`] into canonical `key=value` text format.
pub fn serialize_manifest_kv(manifest: &UpdateManifest) -> String {
    format!(
        "# Astralis OS Update Manifest\n\
         version={}\n\
         channel={}\n\
         release_date={}\n\
         release_notes_ko={}\n\
         release_notes_en={}\n\
         package_url={}\n\
         package_size={}\n\
         sha256_hex={}\n\
         signature_hex={}\n\
         min_compatible_version={}\n",
        escape_canonical_value(&manifest.version),
        escape_canonical_value(&manifest.channel),
        escape_canonical_value(&manifest.release_date),
        escape_canonical_value(&manifest.release_notes_ko),
        escape_canonical_value(&manifest.release_notes_en),
        escape_canonical_value(&manifest.package_url),
        manifest.package_size,
        escape_canonical_value(&manifest.sha256_hex),
        escape_canonical_value(&manifest.signature_hex),
        escape_canonical_value(&manifest.min_compatible_version),
    )
}

/// Parses a `key=value` manifest document (comments `#`/`;` and unknown keys are ignored).
pub fn parse_manifest_kv(input: &str) -> Result<UpdateManifest, BundleError> {
    let mut m = UpdateManifest::default();

    for (line_idx, raw_line) in input.lines().enumerate() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        let Some((raw_key, raw_val)) = line.split_once('=') else {
            return Err(BundleError::InvalidManifestFormat(format!(
                "missing '=' at line {}",
                line_idx + 1
            )));
        };
        let key = raw_key.trim().to_ascii_lowercase();
        let val = unescape_kv_value(raw_val.trim());

        match key.as_str() {
            "version" => m.version = val,
            "channel" => m.channel = val,
            "release_date" => m.release_date = val,
            "release_notes_ko" => m.release_notes_ko = val,
            "release_notes_en" => m.release_notes_en = val,
            "package_url" => m.package_url = val,
            "package_size" => {
                m.package_size = val
                    .parse::<u64>()
                    .map_err(|_| BundleError::InvalidNumber("package_size"))?;
            }
            "sha256" | "sha256_hex" => m.sha256_hex = val,
            "signature" | "signature_hex" => m.signature_hex = val,
            "min_compatible_version" => m.min_compatible_version = val,
            _ => {}
        }
    }

    if m.version.is_empty() {
        return Err(BundleError::MissingField("version"));
    }
    Ok(m)
}

fn unescape_kv_value(raw: &str) -> String {
    let s = if raw.len() >= 2 && raw.starts_with('"') && raw.ends_with('"') {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(ch) = chars.next() {
        if ch == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('r') => out.push('\r'),
                Some('t') => out.push('\t'),
                Some('\\') => out.push('\\'),
                Some('"') => out.push('"'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// Parses a JSON manifest object into [`UpdateManifest`].
pub fn parse_manifest_json(input: &str) -> Result<UpdateManifest, BundleError> {
    let mut parser = JsonParser::new(input);
    parser.skip_ws();
    parser.expect_byte(b'{')?;
    parser.skip_ws();

    let mut m = UpdateManifest::default();
    if parser.peek() == Some(b'}') {
        parser.pos += 1;
    } else {
        loop {
            parser.skip_ws();
            let key = parser.parse_string()?;
            parser.skip_ws();
            parser.expect_byte(b':')?;
            parser.skip_ws();

            match key.as_str() {
                "version" => m.version = parser.parse_string()?,
                "channel" => m.channel = parser.parse_string()?,
                "release_date" => m.release_date = parser.parse_string()?,
                "release_notes_ko" => m.release_notes_ko = parser.parse_string()?,
                "release_notes_en" => m.release_notes_en = parser.parse_string()?,
                "package_url" => m.package_url = parser.parse_string()?,
                "package_size" => m.package_size = parser.parse_u64()?,
                "sha256" | "sha256_hex" => m.sha256_hex = parser.parse_string()?,
                "signature" | "signature_hex" => m.signature_hex = parser.parse_string()?,
                "min_compatible_version" => m.min_compatible_version = parser.parse_string()?,
                _ => parser.skip_value(0)?,
            }

            parser.skip_ws();
            match parser.peek() {
                Some(b',') => {
                    parser.pos += 1;
                }
                Some(b'}') => {
                    parser.pos += 1;
                    break;
                }
                _ => {
                    return Err(BundleError::InvalidManifestFormat(String::from(
                        "expected ',' or '}' in JSON object",
                    )));
                }
            }
        }
    }

    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(BundleError::InvalidManifestFormat(String::from(
            "unexpected trailing characters after JSON object",
        )));
    }

    if m.version.is_empty() {
        return Err(BundleError::MissingField("version"));
    }
    Ok(m)
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    #[inline]
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\r' | b'\n') {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn expect_byte(&mut self, expected: u8) -> Result<(), BundleError> {
        match self.peek() {
            Some(b) if b == expected => {
                self.pos += 1;
                Ok(())
            }
            _ => Err(BundleError::InvalidManifestFormat(format!(
                "expected '{}' at byte {}",
                expected as char, self.pos
            ))),
        }
    }

    fn parse_string(&mut self) -> Result<String, BundleError> {
        self.expect_byte(b'"')?;
        let mut out = Vec::new();
        while let Some(b) = self.peek() {
            self.pos += 1;
            match b {
                b'"' => {
                    return String::from_utf8(out).map_err(|_| BundleError::InvalidUtf8);
                }
                b'\\' => {
                    let esc = self.peek().ok_or_else(|| {
                        BundleError::InvalidManifestFormat(String::from("unterminated escape"))
                    })?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push(b'"'),
                        b'\\' => out.push(b'\\'),
                        b'/' => out.push(b'/'),
                        b'b' => out.push(0x08),
                        b'f' => out.push(0x0c),
                        b'n' => out.push(b'\n'),
                        b'r' => out.push(b'\r'),
                        b't' => out.push(b'\t'),
                        b'u' => {
                            let code = self.parse_hex4()?;
                            let ch = if (0xD800..=0xDBFF).contains(&code) {
                                // High surrogate must be followed by \uXXXX low surrogate.
                                if self.peek() != Some(b'\\')
                                    || self.bytes.get(self.pos + 1) != Some(&b'u')
                                {
                                    return Err(BundleError::InvalidManifestFormat(String::from(
                                        "unpaired UTF-16 high surrogate",
                                    )));
                                }
                                self.pos += 2;
                                let low = self.parse_hex4()?;
                                if !(0xDC00..=0xDFFF).contains(&low) {
                                    return Err(BundleError::InvalidManifestFormat(String::from(
                                        "invalid UTF-16 low surrogate",
                                    )));
                                }
                                let scalar = 0x10000
                                    + (((code as u32 - 0xD800) << 10) | (low as u32 - 0xDC00));
                                char::from_u32(scalar).ok_or_else(|| {
                                    BundleError::InvalidManifestFormat(String::from(
                                        "invalid Unicode scalar",
                                    ))
                                })?
                            } else {
                                char::from_u32(code as u32).ok_or_else(|| {
                                    BundleError::InvalidManifestFormat(String::from(
                                        "invalid Unicode escape",
                                    ))
                                })?
                            };
                            let mut utf8_buf = [0u8; 4];
                            out.extend_from_slice(ch.encode_utf8(&mut utf8_buf).as_bytes());
                        }
                        _ => {
                            return Err(BundleError::InvalidManifestFormat(String::from(
                                "invalid JSON string escape",
                            )));
                        }
                    }
                }
                c if c < 0x20 => {
                    return Err(BundleError::InvalidManifestFormat(String::from(
                        "unescaped control character in JSON string",
                    )));
                }
                c => out.push(c),
            }
        }
        Err(BundleError::InvalidManifestFormat(String::from(
            "unterminated JSON string",
        )))
    }

    fn parse_hex4(&mut self) -> Result<u16, BundleError> {
        if self.pos + 4 > self.bytes.len() {
            return Err(BundleError::InvalidManifestFormat(String::from(
                "truncated \\uXXXX escape",
            )));
        }
        let mut val: u16 = 0;
        for i in 0..4 {
            let b = self.bytes[self.pos + i];
            let digit = match b {
                b'0'..=b'9' => (b - b'0') as u16,
                b'a'..=b'f' => (b - b'a' + 10) as u16,
                b'A'..=b'F' => (b - b'A' + 10) as u16,
                _ => {
                    return Err(BundleError::InvalidManifestFormat(String::from(
                        "invalid hex digit in \\uXXXX escape",
                    )));
                }
            };
            val = (val << 4) | digit;
        }
        self.pos += 4;
        Ok(val)
    }

    fn parse_u64(&mut self) -> Result<u64, BundleError> {
        if self.peek() == Some(b'"') {
            let s = self.parse_string()?;
            return s
                .parse::<u64>()
                .map_err(|_| BundleError::InvalidNumber("package_size"));
        }
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_digit() {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(BundleError::InvalidNumber("package_size"));
        }
        let slice = core::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| BundleError::InvalidNumber("package_size"))?;
        slice
            .parse::<u64>()
            .map_err(|_| BundleError::InvalidNumber("package_size"))
    }

    fn skip_value(&mut self, depth: usize) -> Result<(), BundleError> {
        if depth > MAX_JSON_SKIP_DEPTH {
            return Err(BundleError::InvalidManifestFormat(String::from(
                "JSON nesting depth limit exceeded",
            )));
        }
        self.skip_ws();
        match self.peek() {
            Some(b'"') => {
                let _ = self.parse_string()?;
                Ok(())
            }
            Some(b'{') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b'}') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_ws();
                    let _ = self.parse_string()?;
                    self.skip_ws();
                    self.expect_byte(b':')?;
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => {
                            return Err(BundleError::InvalidManifestFormat(String::from(
                                "malformed nested JSON object",
                            )));
                        }
                    }
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.skip_ws();
                if self.peek() == Some(b']') {
                    self.pos += 1;
                    return Ok(());
                }
                loop {
                    self.skip_value(depth + 1)?;
                    self.skip_ws();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            return Ok(());
                        }
                        _ => {
                            return Err(BundleError::InvalidManifestFormat(String::from(
                                "malformed JSON array",
                            )));
                        }
                    }
                }
            }
            Some(b't') => self.expect_literal(b"true"),
            Some(b'f') => self.expect_literal(b"false"),
            Some(b'n') => self.expect_literal(b"null"),
            Some(b'-' | b'0'..=b'9') => {
                if self.peek() == Some(b'-') {
                    self.pos += 1;
                }
                let digits_start = self.pos;
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
                if self.pos == digits_start {
                    return Err(BundleError::InvalidManifestFormat(String::from(
                        "invalid JSON number",
                    )));
                }
                if self.peek() == Some(b'.') {
                    self.pos += 1;
                    let frac_start = self.pos;
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                    if self.pos == frac_start {
                        return Err(BundleError::InvalidManifestFormat(String::from(
                            "invalid JSON fractional number",
                        )));
                    }
                }
                if matches!(self.peek(), Some(b'e' | b'E')) {
                    self.pos += 1;
                    if matches!(self.peek(), Some(b'+' | b'-')) {
                        self.pos += 1;
                    }
                    let exp_start = self.pos;
                    while matches!(self.peek(), Some(b'0'..=b'9')) {
                        self.pos += 1;
                    }
                    if self.pos == exp_start {
                        return Err(BundleError::InvalidManifestFormat(String::from(
                            "invalid JSON exponent number",
                        )));
                    }
                }
                Ok(())
            }
            _ => Err(BundleError::InvalidManifestFormat(String::from(
                "unexpected JSON value token",
            ))),
        }
    }

    fn expect_literal(&mut self, lit: &[u8]) -> Result<(), BundleError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(())
        } else {
            Err(BundleError::InvalidManifestFormat(String::from(
                "invalid JSON literal",
            )))
        }
    }
}

// ============================================================================
// `.aupd` Offline / Online Signed Update Package Format
// ============================================================================

/// Parsed and cryptographically verified `.aupd` v1 update package.
///
/// Header binary layout (160 bytes, little-endian):
/// - `0x00..0x04`: `magic` (`b"AUPD"`)
/// - `0x04..0x06`: `version` (`1u16`)
/// - `0x06..0x08`: `flags` (`bit 0 = has_initrd`)
/// - `0x08..0x0C`: `manifest_len` (`u32`)
/// - `0x0C..0x10`: `reserved` (`0u32`)
/// - `0x10..0x18`: `kernel_len` (`u64`)
/// - `0x18..0x20`: `initrd_len` (`u64`)
/// - `0x20..0x40`: `kernel_sha256` (`[u8; 32]`)
/// - `0x40..0x60`: `initrd_sha256` (`[u8; 32]`, all zeros if no initrd)
/// - `0x60..0xA0`: `signature` (64-byte Ed25519 signature over package preimage)
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AupdPackage<'a> {
    pub version: u16,
    pub flags: u16,
    pub manifest: UpdateManifest,
    pub kernel_sha256: [u8; SHA256_LEN],
    pub initrd_sha256: [u8; SHA256_LEN],
    pub signature: [u8; SIGNATURE_LEN],
    pub kernel: &'a [u8],
    pub initrd: Option<&'a [u8]>,
}

fn build_aupd_signing_preimage(
    version: u16,
    flags: u16,
    kernel_len: u64,
    initrd_len: u64,
    kernel_sha256: &[u8; SHA256_LEN],
    initrd_sha256: &[u8; SHA256_LEN],
    manifest: &UpdateManifest,
) -> Vec<u8> {
    let canonical_manifest = canonical_manifest_signing_bytes(manifest);
    let mut preimage = Vec::with_capacity(17 + 2 + 2 + 8 + 8 + 32 + 32 + canonical_manifest.len());
    preimage.extend_from_slice(b"ASTRALIS-AUPD-V1\0");
    preimage.extend_from_slice(&version.to_le_bytes());
    preimage.extend_from_slice(&flags.to_le_bytes());
    preimage.extend_from_slice(&kernel_len.to_le_bytes());
    preimage.extend_from_slice(&initrd_len.to_le_bytes());
    preimage.extend_from_slice(kernel_sha256);
    preimage.extend_from_slice(initrd_sha256);
    preimage.extend_from_slice(&canonical_manifest);
    preimage
}

impl<'a> AupdPackage<'a> {
    /// Constructs a signed `.aupd` v1 binary package from `manifest`, `kernel`, and optional
    /// `initrd` using Ed25519 secret `seed`.
    ///
    /// Automatically populates and signs the embedded manifest (`sha256_hex`, `package_size`,
    /// `signature_hex`) and computes the outer package Ed25519 signature over the canonical
    /// manifest + kernel SHA-256 + initrd SHA-256.
    pub fn build_signed(
        seed: &[u8; SEED_LEN],
        manifest: &UpdateManifest,
        kernel: &[u8],
        initrd: Option<&[u8]>,
    ) -> Vec<u8> {
        let mut signed_manifest = manifest.clone();
        sign_manifest_for_payload(seed, &mut signed_manifest, kernel, initrd);
        let manifest_json = serialize_manifest_json(&signed_manifest);
        let manifest_bytes = manifest_json.as_bytes();

        let kernel_sha256 = sha256(kernel);
        let (flags, initrd_len, initrd_sha256) = match initrd {
            Some(bytes) => (AUPD_FLAG_HAS_INITRD, bytes.len() as u64, sha256(bytes)),
            None => (0u16, 0u64, [0u8; SHA256_LEN]),
        };
        let kernel_len = kernel.len() as u64;

        let preimage = build_aupd_signing_preimage(
            AUPD_VERSION,
            flags,
            kernel_len,
            initrd_len,
            &kernel_sha256,
            &initrd_sha256,
            &signed_manifest,
        );
        let (_pubkey, signature) = sign(seed, &preimage);

        let total_len = AUPD_HEADER_SIZE
            + manifest_bytes.len()
            + kernel.len()
            + initrd.map_or(0, |b| b.len());
        let mut out = Vec::with_capacity(total_len);

        // Header (160 bytes)
        out.extend_from_slice(&AUPD_MAGIC);
        out.extend_from_slice(&AUPD_VERSION.to_le_bytes());
        out.extend_from_slice(&flags.to_le_bytes());
        out.extend_from_slice(&(manifest_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes()); // reserved
        out.extend_from_slice(&kernel_len.to_le_bytes());
        out.extend_from_slice(&initrd_len.to_le_bytes());
        out.extend_from_slice(&kernel_sha256);
        out.extend_from_slice(&initrd_sha256);
        out.extend_from_slice(&signature);
        debug_assert_eq!(out.len(), AUPD_HEADER_SIZE);

        // Body
        out.extend_from_slice(manifest_bytes);
        out.extend_from_slice(kernel);
        if let Some(initrd_bytes) = initrd {
            out.extend_from_slice(initrd_bytes);
        }

        out
    }

    /// Parses and fully verifies an `.aupd` v1 package against `pubkey`.
    ///
    /// Performs strict bounds checking, Ed25519 package signature verification,
    /// embedded manifest signature verification, and SHA-256 verification of both
    /// `kernel` and optional `initrd`.
    pub fn parse_and_verify(
        bytes: &'a [u8],
        pubkey: &[u8; PUBLIC_KEY_LEN],
    ) -> Result<Self, BundleError> {
        if bytes.len() < AUPD_HEADER_SIZE {
            return Err(BundleError::TruncatedPackage);
        }

        if bytes[0..4] != AUPD_MAGIC {
            return Err(BundleError::InvalidMagic);
        }

        let version = u16::from_le_bytes([bytes[4], bytes[5]]);
        if version != AUPD_VERSION {
            return Err(BundleError::UnsupportedVersion(version));
        }

        let flags = u16::from_le_bytes([bytes[6], bytes[7]]);
        if (flags & !AUPD_FLAG_HAS_INITRD) != 0 {
            return Err(BundleError::InvalidHeader("unknown flags set"));
        }

        let manifest_len = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let reserved = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        if reserved != 0 {
            return Err(BundleError::InvalidHeader("non-zero reserved field"));
        }

        let kernel_len_u64 = u64::from_le_bytes([
            bytes[16], bytes[17], bytes[18], bytes[19], bytes[20], bytes[21], bytes[22], bytes[23],
        ]);
        let initrd_len_u64 = u64::from_le_bytes([
            bytes[24], bytes[25], bytes[26], bytes[27], bytes[28], bytes[29], bytes[30], bytes[31],
        ]);

        if kernel_len_u64 == 0 {
            return Err(BundleError::EmptyKernelPayload);
        }

        let has_initrd = (flags & AUPD_FLAG_HAS_INITRD) != 0;
        if !has_initrd && initrd_len_u64 != 0 {
            return Err(BundleError::InvalidHeader(
                "initrd_len non-zero without HAS_INITRD flag",
            ));
        }

        let kernel_len =
            usize::try_from(kernel_len_u64).map_err(|_| BundleError::TruncatedPackage)?;
        let initrd_len =
            usize::try_from(initrd_len_u64).map_err(|_| BundleError::TruncatedPackage)?;

        let manifest_start = AUPD_HEADER_SIZE;
        let kernel_start = manifest_start
            .checked_add(manifest_len)
            .ok_or(BundleError::TruncatedPackage)?;
        let initrd_start = kernel_start
            .checked_add(kernel_len)
            .ok_or(BundleError::TruncatedPackage)?;
        let total_end = initrd_start
            .checked_add(initrd_len)
            .ok_or(BundleError::TruncatedPackage)?;

        if total_end > bytes.len() {
            return Err(BundleError::TruncatedPackage);
        }
        if total_end < bytes.len() {
            return Err(BundleError::TrailingData);
        }

        let mut kernel_sha256 = [0u8; SHA256_LEN];
        kernel_sha256.copy_from_slice(&bytes[32..64]);

        let mut initrd_sha256 = [0u8; SHA256_LEN];
        initrd_sha256.copy_from_slice(&bytes[64..96]);

        let mut signature = [0u8; SIGNATURE_LEN];
        signature.copy_from_slice(&bytes[96..160]);

        if !has_initrd && !ct_eq(&initrd_sha256, &[0u8; SHA256_LEN]) {
            return Err(BundleError::InvalidHeader(
                "non-zero initrd_sha256 without HAS_INITRD flag",
            ));
        }

        let manifest = parse_manifest_bytes(&bytes[manifest_start..kernel_start])?;

        // 1. Verify outer Ed25519 package signature over canonical manifest + SHA-256 digests.
        let preimage = build_aupd_signing_preimage(
            version,
            flags,
            kernel_len_u64,
            initrd_len_u64,
            &kernel_sha256,
            &initrd_sha256,
            &manifest,
        );
        if !verify(pubkey, &preimage, &signature) {
            return Err(BundleError::InvalidSignature);
        }

        // 2. Verify embedded manifest signature as well.
        verify_manifest_signature(&manifest, pubkey)?;

        // 3. Verify kernel SHA-256 digest.
        let kernel = &bytes[kernel_start..initrd_start];
        let actual_kernel_hash = sha256(kernel);
        if !ct_eq(&actual_kernel_hash, &kernel_sha256) {
            return Err(BundleError::ChecksumMismatch {
                component: "kernel",
            });
        }

        // 4. Verify optional initrd SHA-256 digest.
        let initrd = if has_initrd {
            let initrd_slice = &bytes[initrd_start..total_end];
            let actual_initrd_hash = sha256(initrd_slice);
            if !ct_eq(&actual_initrd_hash, &initrd_sha256) {
                return Err(BundleError::ChecksumMismatch {
                    component: "initrd",
                });
            }
            Some(initrd_slice)
        } else {
            None
        };

        // 5. Verify manifest payload checksum matches the embedded kernel (+ initrd).
        verify_payload_checksum(&manifest, kernel, initrd)?;

        Ok(Self {
            version,
            flags,
            manifest,
            kernel_sha256,
            initrd_sha256,
            signature,
            kernel,
            initrd,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ed25519::{dev_signing::ASTRALIS_DEV_SIGNING_SEED, ASTRALIS_UPDATE_PUBKEY};

    fn sample_manifest() -> UpdateManifest {
        UpdateManifest {
            version: String::from("1.1.0"),
            channel: String::from("stable"),
            release_date: String::from("2026-12-26"),
            release_notes_ko: String::from("보안 업데이트 및 성능 개선\n\"Aero Glass\" 최적화"),
            release_notes_en: String::from("Security update & performance fixes\n\"Aero Glass\" tuning"),
            package_url: String::from("https://updates.astralis.os/releases/1.1.0/astralis-1.1.0.aupd"),
            package_size: 0,
            sha256_hex: String::new(),
            signature_hex: String::new(),
            min_compatible_version: String::from("1.0.0"),
        }
    }

    #[test]
    fn manifest_json_and_kv_roundtrip_and_cross_format_signature() {
        let mut m = sample_manifest();
        let kernel = b"\x7fELF-fake-astralis-kernel-v1.1.0";
        let pk = sign_manifest_for_payload(&ASTRALIS_DEV_SIGNING_SEED, &mut m, kernel, None);
        assert_eq!(pk, ASTRALIS_UPDATE_PUBKEY);

        // JSON roundtrip (including Hangul, newlines, quotes)
        let json = serialize_manifest_json(&m);
        let parsed_json = parse_manifest(&json).expect("JSON manifest should parse");
        assert_eq!(parsed_json, m);
        verify_manifest_signature(&parsed_json, &ASTRALIS_UPDATE_PUBKEY)
            .expect("JSON manifest signature should verify");

        // key=value roundtrip
        let kv = serialize_manifest_kv(&m);
        let parsed_kv = parse_manifest(&kv).expect("key=value manifest should parse");
        assert_eq!(parsed_kv, m);
        verify_manifest_signature(&parsed_kv, &ASTRALIS_UPDATE_PUBKEY)
            .expect("key=value manifest signature should verify");
    }

    #[test]
    fn json_parser_handles_unicode_escapes_and_unknown_fields() {
        let raw = r#"{
            "future_obj": {"nested": [1, true, false, null, -3.14e2]},
            "version": "1.2.0",
            "channel": "beta",
            "release_notes_ko": "\ud55c\uae00 \ud83d\ude80",
            "release_notes_en": "Rocket update",
            "package_size": 4096,
            "sha256_hex": "0000000000000000000000000000000000000000000000000000000000000000",
            "signature_hex": ""
        }"#;
        let m = parse_manifest_json(raw).expect("JSON with unicode escapes and unknown keys should parse");
        assert_eq!(m.version, "1.2.0");
        assert_eq!(m.channel, "beta");
        assert_eq!(m.release_notes_ko, "한글 🚀");
        assert_eq!(m.package_size, 4096);
    }

    #[test]
    fn aupd_package_build_parse_and_tamper_rejection() {
        let m = sample_manifest();
        let kernel = b"\x7fELF-astralis-kernel-image-v1.1.0-payload";
        let initrd = b"INITRD-CPIO-ASTRALIS-v1.1.0";

        let pkg_bytes = AupdPackage::build_signed(
            &ASTRALIS_DEV_SIGNING_SEED,
            &m,
            kernel,
            Some(initrd),
        );

        let parsed = AupdPackage::parse_and_verify(&pkg_bytes, &ASTRALIS_UPDATE_PUBKEY)
            .expect("valid .aupd package should verify");
        assert_eq!(parsed.version, AUPD_VERSION);
        assert_eq!(parsed.manifest.version, "1.1.0");
        assert_eq!(parsed.kernel, kernel);
        assert_eq!(parsed.initrd, Some(&initrd[..]));
        assert_eq!(parsed.kernel_sha256, sha256(kernel));
        assert_eq!(parsed.initrd_sha256, sha256(initrd));

        // Kernel-only package (no initrd)
        let pkg_no_initrd =
            AupdPackage::build_signed(&ASTRALIS_DEV_SIGNING_SEED, &m, kernel, None);
        let parsed_no_initrd =
            AupdPackage::parse_and_verify(&pkg_no_initrd, &ASTRALIS_UPDATE_PUBKEY)
                .expect("kernel-only .aupd package should verify");
        assert_eq!(parsed_no_initrd.kernel, kernel);
        assert!(parsed_no_initrd.initrd.is_none());

        // Tamper 1 byte in kernel payload -> ChecksumMismatch
        let mut bad_kernel = pkg_bytes.clone();
        let manifest_len =
            u32::from_le_bytes([bad_kernel[8], bad_kernel[9], bad_kernel[10], bad_kernel[11]])
                as usize;
        bad_kernel[AUPD_HEADER_SIZE + manifest_len] ^= 0x01;
        assert_eq!(
            AupdPackage::parse_and_verify(&bad_kernel, &ASTRALIS_UPDATE_PUBKEY).unwrap_err(),
            BundleError::ChecksumMismatch {
                component: "kernel"
            }
        );

        // Tamper 1 byte in initrd payload -> ChecksumMismatch
        let mut bad_initrd = pkg_bytes.clone();
        let last_idx = bad_initrd.len() - 1;
        bad_initrd[last_idx] ^= 0x01;
        assert_eq!(
            AupdPackage::parse_and_verify(&bad_initrd, &ASTRALIS_UPDATE_PUBKEY).unwrap_err(),
            BundleError::ChecksumMismatch {
                component: "initrd"
            }
        );

        // Tamper 1 byte in signature -> InvalidSignature
        let mut bad_sig = pkg_bytes.clone();
        bad_sig[96] ^= 0x40;
        assert_eq!(
            AupdPackage::parse_and_verify(&bad_sig, &ASTRALIS_UPDATE_PUBKEY).unwrap_err(),
            BundleError::InvalidSignature
        );

        // Wrong public key -> InvalidSignature
        let mut wrong_pk = ASTRALIS_UPDATE_PUBKEY;
        wrong_pk[31] ^= 0x01;
        assert_eq!(
            AupdPackage::parse_and_verify(&pkg_bytes, &wrong_pk).unwrap_err(),
            BundleError::InvalidSignature
        );

        // Bad magic -> InvalidMagic
        let mut bad_magic = pkg_bytes.clone();
        bad_magic[0] = b'X';
        assert_eq!(
            AupdPackage::parse_and_verify(&bad_magic, &ASTRALIS_UPDATE_PUBKEY).unwrap_err(),
            BundleError::InvalidMagic
        );

        // Trailing bytes -> TrailingData
        let mut trailing = pkg_bytes.clone();
        trailing.push(0x00);
        assert_eq!(
            AupdPackage::parse_and_verify(&trailing, &ASTRALIS_UPDATE_PUBKEY).unwrap_err(),
            BundleError::TrailingData
        );

        // Truncated -> TruncatedPackage
        assert_eq!(
            AupdPackage::parse_and_verify(&pkg_bytes[..pkg_bytes.len() - 1], &ASTRALIS_UPDATE_PUBKEY)
                .unwrap_err(),
            BundleError::TruncatedPackage
        );
    }
}
