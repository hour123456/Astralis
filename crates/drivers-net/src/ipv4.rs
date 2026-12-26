//! IPv4 (RFC 791) header parsing/serialization, RFC 1071 Internet Checksum,
//! and subnet routing helpers.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::NetError;

/// Standard IPv4 header length with no options (20 bytes).
pub const IPV4_MIN_HEADER_LEN: usize = 20;
/// Default IPv4 Time-To-Live for outbound packets.
pub const DEFAULT_IPV4_TTL: u8 = 64;

/// IPv4 Protocol numbers.
pub const IP_PROTO_ICMP: u8 = 1;
pub const IP_PROTO_TCP: u8 = 6;
pub const IP_PROTO_UDP: u8 = 17;

/// IPv4 Flags: Don't Fragment (DF).
pub const IPV4_FLAG_DF: u16 = 0x4000;

/// Special IPv4 addresses.
pub const IPV4_UNSPECIFIED: [u8; 4] = [0, 0, 0, 0];
pub const IPV4_BROADCAST: [u8; 4] = [255, 255, 255, 255];

/// Accumulates big-endian 16-bit words of `data` into a running 32-bit one's-complement sum
/// per RFC 1071. Odd trailing byte is zero-padded on the right (`(byte as u32) << 8`).
#[inline]
pub fn internet_checksum_add(mut sum: u32, data: &[u8]) -> u32 {
    let mut chunks = data.chunks_exact(2);
    for chunk in &mut chunks {
        sum += u16::from_be_bytes([chunk[0], chunk[1]]) as u32;
    }
    if let Some(&last) = chunks.remainder().first() {
        sum += (last as u32) << 8;
    }
    sum
}

/// Folds carries of an accumulated RFC 1071 sum into 16 bits and takes the one's complement.
#[inline]
pub const fn internet_checksum_finalize(mut sum: u32) -> u16 {
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    !(sum as u16)
}

/// Computes the standard RFC 1071 16-bit one's-complement Internet Checksum over `data`.
#[inline]
pub fn internet_checksum(data: &[u8]) -> u16 {
    internet_checksum_finalize(internet_checksum_add(0, data))
}

/// Computes the partial RFC 1071 sum of an IPv4 pseudo-header for UDP/TCP checksums.
#[inline]
pub fn pseudo_header_checksum(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    protocol: u8,
    transport_len: u16,
) -> u32 {
    let mut sum = 0u32;
    sum += u16::from_be_bytes([src_ip[0], src_ip[1]]) as u32;
    sum += u16::from_be_bytes([src_ip[2], src_ip[3]]) as u32;
    sum += u16::from_be_bytes([dst_ip[0], dst_ip[1]]) as u32;
    sum += u16::from_be_bytes([dst_ip[2], dst_ip[3]]) as u32;
    sum += protocol as u32;
    sum += transport_len as u32;
    sum
}

/// Parsed IPv4 packet header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ipv4Header {
    pub version: u8,
    pub ihl_bytes: usize,
    pub dscp_ecn: u8,
    pub total_len: u16,
    pub identification: u16,
    pub flags_fragment: u16,
    pub ttl: u8,
    pub protocol: u8,
    pub header_checksum: u16,
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
}

impl Ipv4Header {
    /// Parses an IPv4 packet from raw bytes, verifying version, length, and RFC 1071 checksum.
    pub fn parse(data: &[u8]) -> Result<(Self, &[u8]), NetError> {
        if data.len() < IPV4_MIN_HEADER_LEN {
            return Err(NetError::InvalidPacket);
        }
        let ver_ihl = data[0];
        let version = ver_ihl >> 4;
        let ihl_words = (ver_ihl & 0x0F) as usize;
        let ihl_bytes = ihl_words * 4;

        if version != 4 || ihl_bytes < IPV4_MIN_HEADER_LEN || data.len() < ihl_bytes {
            return Err(NetError::InvalidPacket);
        }

        let total_len = u16::from_be_bytes([data[2], data[3]]);
        if (total_len as usize) < ihl_bytes || (total_len as usize) > data.len() {
            return Err(NetError::InvalidPacket);
        }

        // Verify RFC 1071 header checksum (must evaluate to 0 over header including checksum field).
        if internet_checksum(&data[..ihl_bytes]) != 0 {
            return Err(NetError::ChecksumMismatch);
        }

        let header = Self {
            version,
            ihl_bytes,
            dscp_ecn: data[1],
            total_len,
            identification: u16::from_be_bytes([data[4], data[5]]),
            flags_fragment: u16::from_be_bytes([data[6], data[7]]),
            ttl: data[8],
            protocol: data[9],
            header_checksum: u16::from_be_bytes([data[10], data[11]]),
            src_ip: [data[12], data[13], data[14], data[15]],
            dst_ip: [data[16], data[17], data[18], data[19]],
        };

        let payload = &data[ihl_bytes..(total_len as usize)];
        Ok((header, payload))
    }

    /// Returns `true` if this packet is fragmented (MF flag set or non-zero fragment offset).
    #[inline]
    pub const fn is_fragmented(&self) -> bool {
        (self.flags_fragment & 0x3FFF) != 0
    }
}

/// Builds a complete IPv4 packet (20-byte header with valid RFC 1071 checksum + `payload`).
pub fn build_packet(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    protocol: u8,
    identification: u16,
    ttl: u8,
    payload: &[u8],
) -> Result<Vec<u8>, NetError> {
    let total_len = IPV4_MIN_HEADER_LEN
        .checked_add(payload.len())
        .ok_or(NetError::BufferTooSmall)?;
    if total_len > u16::MAX as usize {
        return Err(NetError::BufferTooSmall);
    }

    let mut pkt = Vec::with_capacity(total_len);
    pkt.resize(IPV4_MIN_HEADER_LEN, 0);
    pkt[0] = 0x45; // Version 4, IHL 5 (20 bytes)
    pkt[1] = 0x00;
    pkt[2..4].copy_from_slice(&(total_len as u16).to_be_bytes());
    pkt[4..6].copy_from_slice(&identification.to_be_bytes());
    pkt[6..8].copy_from_slice(&IPV4_FLAG_DF.to_be_bytes());
    pkt[8] = ttl;
    pkt[9] = protocol;
    pkt[10..12].copy_from_slice(&[0, 0]);
    pkt[12..16].copy_from_slice(&src_ip);
    pkt[16..20].copy_from_slice(&dst_ip);

    let csum = internet_checksum(&pkt[..IPV4_MIN_HEADER_LEN]);
    pkt[10..12].copy_from_slice(&csum.to_be_bytes());
    pkt.extend_from_slice(payload);
    Ok(pkt)
}

/// Returns `true` if IPv4 addresses `a` and `b` reside on the same subnet under `mask`.
#[inline]
pub const fn same_subnet(a: [u8; 4], b: [u8; 4], mask: [u8; 4]) -> bool {
    (a[0] & mask[0]) == (b[0] & mask[0])
        && (a[1] & mask[1]) == (b[1] & mask[1])
        && (a[2] & mask[2]) == (b[2] & mask[2])
        && (a[3] & mask[3]) == (b[3] & mask[3])
}

/// Computes the directed subnet broadcast address for `(ip, mask)`.
#[inline]
pub const fn subnet_broadcast(ip: [u8; 4], mask: [u8; 4]) -> [u8; 4] {
    [
        ip[0] | !mask[0],
        ip[1] | !mask[1],
        ip[2] | !mask[2],
        ip[3] | !mask[3],
    ]
}

/// Resolves the next-hop IPv4 address for ARP lookup (either `dst_ip` directly if on-link,
/// or `gateway` for off-subnet traffic).
pub const fn next_hop_ip(
    local_ip: [u8; 4],
    subnet_mask: [u8; 4],
    gateway: Option<[u8; 4]>,
    dst_ip: [u8; 4],
) -> [u8; 4] {
    if dst_ip[0] == 255 && dst_ip[1] == 255 && dst_ip[2] == 255 && dst_ip[3] == 255 {
        return IPV4_BROADCAST;
    }
    if same_subnet(local_ip, dst_ip, subnet_mask) {
        dst_ip
    } else if let Some(gw) = gateway {
        gw
    } else {
        dst_ip
    }
}

/// Parses a dotted-decimal IPv4 address literal (e.g. `"10.0.2.15"`).
pub fn parse_ipv4(s: &str) -> Option<[u8; 4]> {
    let trimmed = s.trim();
    let mut parts = trimmed.split('.');
    let mut out = [0u8; 4];
    for slot in &mut out {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        // Reject ambiguous octal-style leading zeros like "010" while allowing "0".
        if part.len() > 1 && part.starts_with('0') {
            return None;
        }
        *slot = part.parse::<u8>().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(out)
}

/// Formats an IPv4 address as dotted-decimal (`"10.0.2.15"`).
pub fn format_ipv4(ip: [u8; 4]) -> String {
    format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3])
}
