//! Pure Rust HTTP/1.1 GET request builder, URL parser, and response parser.
//!
//! Supports `Content-Length`, `Transfer-Encoding: chunked`, and EOF-terminated response bodies
//! so `astralis-updater` and shell utilities can fetch release manifests and `.aupd` packages.

use alloc::format;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use crate::error::NetError;

/// Default HTTP port.
pub const HTTP_DEFAULT_PORT: u16 = 80;

/// Parsed HTTP URL components (`http://host[:port][/path]`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedHttpUrl {
    pub host: String,
    pub port: u16,
    pub path: String,
}

/// Parses an HTTP URL such as `"http://10.0.2.2:8080/astralis/manifest.json"` or
/// `"updates.astralis.os/latest.json"`.
pub fn parse_http_url(url: &str) -> Result<ParsedHttpUrl, NetError> {
    let trimmed = url.trim();
    if trimmed.is_empty() {
        return Err(NetError::InvalidUrl);
    }

    let rest = if let Some(after_scheme) = trimmed.strip_prefix("http://") {
        after_scheme
    } else if trimmed.contains("://") {
        // Unsupported scheme (e.g. https:// without TLS or ftp://).
        return Err(NetError::InvalidUrl);
    } else {
        trimmed
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };

    if authority.is_empty() {
        return Err(NetError::InvalidUrl);
    }

    let (host, port) = match authority.rsplit_once(':') {
        Some((h, p_str)) if !p_str.is_empty() && p_str.bytes().all(|b| b.is_ascii_digit()) => {
            let port = p_str.parse::<u16>().map_err(|_| NetError::InvalidUrl)?;
            if port == 0 {
                return Err(NetError::InvalidUrl);
            }
            (h, port)
        }
        Some(_) => return Err(NetError::InvalidUrl),
        None => (authority, HTTP_DEFAULT_PORT),
    };

    if host.is_empty() {
        return Err(NetError::InvalidUrl);
    }

    Ok(ParsedHttpUrl {
        host: host.to_string(),
        port,
        path: path.to_string(),
    })
}

/// Formats an HTTP/1.1 `GET` request with `Host`, `User-Agent`, `Accept`, and `Connection: close`.
pub fn build_get_request(host: &str, port: u16, path: &str) -> Vec<u8> {
    let normalized_path = if path.is_empty() {
        "/"
    } else {
        path
    };
    let host_header = if port == HTTP_DEFAULT_PORT {
        host.to_string()
    } else {
        format!("{host}:{port}")
    };
    let req = if normalized_path.starts_with('/') {
        format!(
            "GET {normalized_path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             User-Agent: AstralisOS/1.0\r\n\
             Accept: */*\r\n\
             Connection: close\r\n\r\n"
        )
    } else {
        format!(
            "GET /{normalized_path} HTTP/1.1\r\n\
             Host: {host_header}\r\n\
             User-Agent: AstralisOS/1.0\r\n\
             Accept: */*\r\n\
             Connection: close\r\n\r\n"
        )
    };
    req.into_bytes()
}

/// Parsed HTTP/1.1 response returned by `NetStack::http_get`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpResponse {
    pub status_code: u16,
    pub status_text: String,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    /// Parses a complete raw HTTP/1.1 response byte stream (supporting `Content-Length`,
    /// `Transfer-Encoding: chunked`, and EOF-terminated bodies).
    pub fn parse(raw: &[u8]) -> Result<Self, NetError> {
        let (header_end, body_start) = find_header_end(raw).ok_or(NetError::HttpError)?;
        let header_str = core::str::from_utf8(&raw[..header_end]).map_err(|_| NetError::HttpError)?;
        let mut lines = header_str.split('\n');

        let status_line = lines.next().ok_or(NetError::HttpError)?.trim_end_matches('\r');
        let (status_code, status_text) = parse_status_line(status_line)?;

        let mut headers = Vec::new();
        for line in lines {
            let line = line.trim_end_matches('\r');
            if line.is_empty() {
                continue;
            }
            if let Some((name, val)) = line.split_once(':') {
                headers.push((name.trim().to_string(), val.trim().to_string()));
            }
        }

        let raw_body = &raw[body_start..];
        let is_chunked = headers.iter().any(|(k, v)| {
            k.eq_ignore_ascii_case("transfer-encoding")
                && v.to_ascii_lowercase().contains("chunked")
        });

        let body = if status_code == 204 || status_code == 304 || (100..200).contains(&status_code) {
            Vec::new()
        } else if is_chunked {
            decode_chunked_body(raw_body)?
        } else if let Some(cl) = find_content_length(&headers) {
            if raw_body.len() < cl {
                return Err(NetError::HttpError);
            }
            raw_body[..cl].to_vec()
        } else {
            // EOF-terminated body
            raw_body.to_vec()
        };

        Ok(Self {
            status_code,
            status_text,
            headers,
            body,
        })
    }

    /// Case-insensitive header lookup.
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Parses the `Content-Length` header if present.
    pub fn content_length(&self) -> Option<usize> {
        find_content_length(&self.headers)
    }

    /// Returns `true` if status code is `2xx` (`200..300`).
    #[inline]
    pub const fn is_success(&self) -> bool {
        self.status_code >= 200 && self.status_code < 300
    }

    /// Returns the response body as UTF-8 text if valid UTF-8.
    pub fn body_as_str(&self) -> Option<&str> {
        core::str::from_utf8(&self.body).ok()
    }
}

/// Progress indicator used by the TCP receive loop to detect completion before server EOF.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HttpProgress {
    /// Still waiting for the end of HTTP response headers (`\r\n\r\n`).
    NeedHeaders,
    /// Headers parsed; complete body has been received (Content-Length or final chunk reached).
    BodyComplete,
    /// Headers parsed; continue reading until expected length or peer TCP FIN.
    NeedMoreBody,
}

/// Inspects a growing raw HTTP response buffer to determine if all bytes have arrived.
pub fn check_response_progress(raw: &[u8]) -> Result<HttpProgress, NetError> {
    let Some((header_end, body_start)) = find_header_end(raw) else {
        return Ok(HttpProgress::NeedHeaders);
    };
    let header_str = core::str::from_utf8(&raw[..header_end]).map_err(|_| NetError::HttpError)?;
    let mut lines = header_str.split('\n');
    let status_line = lines.next().ok_or(NetError::HttpError)?.trim_end_matches('\r');
    let (status_code, _) = parse_status_line(status_line)?;

    if status_code == 204 || status_code == 304 || (100..200).contains(&status_code) {
        return Ok(HttpProgress::BodyComplete);
    }

    let mut content_length = None;
    let mut is_chunked = false;

    for line in lines {
        let line = line.trim_end_matches('\r');
        if let Some((name, val)) = line.split_once(':') {
            let name = name.trim();
            let val = val.trim();
            if name.eq_ignore_ascii_case("content-length") {
                if let Ok(n) = val.parse::<usize>() {
                    content_length = Some(n);
                }
            } else if name.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
        }
    }

    let raw_body = &raw[body_start..];
    if is_chunked {
        return match decode_chunked_body(raw_body) {
            Ok(_) => Ok(HttpProgress::BodyComplete),
            Err(_) => Ok(HttpProgress::NeedMoreBody),
        };
    }

    if let Some(cl) = content_length {
        if raw_body.len() >= cl {
            return Ok(HttpProgress::BodyComplete);
        }
    }

    Ok(HttpProgress::NeedMoreBody)
}

fn find_header_end(raw: &[u8]) -> Option<(usize, usize)> {
    for i in 0..raw.len() {
        if i + 4 <= raw.len() && &raw[i..i + 4] == b"\r\n\r\n" {
            return Some((i, i + 4));
        }
        if i + 2 <= raw.len() && &raw[i..i + 2] == b"\n\n" {
            return Some((i, i + 2));
        }
    }
    None
}

fn parse_status_line(line: &str) -> Result<(u16, String), NetError> {
    let mut parts = line.splitn(3, ' ');
    let version = parts.next().ok_or(NetError::HttpError)?;
    if !version.starts_with("HTTP/1.") {
        return Err(NetError::HttpError);
    }
    let code_str = parts.next().ok_or(NetError::HttpError)?;
    let code = code_str.parse::<u16>().map_err(|_| NetError::HttpError)?;
    let reason = parts.next().unwrap_or("").trim().to_string();
    Ok((code, reason))
}

fn find_content_length(headers: &[(String, String)]) -> Option<usize> {
    headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.parse::<usize>().ok())
}

/// Decodes an HTTP/1.1 `Transfer-Encoding: chunked` body.
pub fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, NetError> {
    let mut out = Vec::new();
    let mut pos = 0usize;

    loop {
        // Find end of chunk-size line (`\r\n`).
        let mut line_end = None;
        for i in pos..raw.len().saturating_sub(1) {
            if raw[i] == b'\r' && raw[i + 1] == b'\n' {
                line_end = Some(i);
                break;
            }
        }
        let line_end = line_end.ok_or(NetError::HttpError)?;
        let size_line =
            core::str::from_utf8(&raw[pos..line_end]).map_err(|_| NetError::HttpError)?;
        // Strip optional chunk extensions (`;ext=val`).
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16).map_err(|_| NetError::HttpError)?;

        pos = line_end + 2;
        if chunk_size == 0 {
            // Final CRLF (or optional trailing headers ending with CRLF).
            if pos + 2 <= raw.len() {
                return Ok(out);
            }
            return Err(NetError::HttpError);
        }

        if pos + chunk_size + 2 > raw.len() {
            return Err(NetError::HttpError);
        }
        out.extend_from_slice(&raw[pos..pos + chunk_size]);
        pos += chunk_size;
        if &raw[pos..pos + 2] != b"\r\n" {
            return Err(NetError::HttpError);
        }
        pos += 2;
    }
}
