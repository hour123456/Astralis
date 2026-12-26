//! RFC 1035 DNS A-record query builder and response parser with full label compression support.

use alloc::string::String;
use alloc::vec::Vec;

use crate::error::NetError;

/// Standard DNS UDP port.
pub const DNS_PORT: u16 = 53;
/// Fixed DNS header size in bytes.
pub const DNS_HEADER_LEN: usize = 12;

/// DNS Resource Record types.
pub const DNS_TYPE_A: u16 = 1;
pub const DNS_TYPE_CNAME: u16 = 5;
pub const DNS_TYPE_AAAA: u16 = 28;

/// DNS Class IN (Internet).
pub const DNS_CLASS_IN: u16 = 1;

/// DNS header flags.
pub const DNS_FLAG_QR_RESPONSE: u16 = 0x8000;
pub const DNS_FLAG_RD: u16 = 0x0100;
pub const DNS_FLAG_RA: u16 = 0x0080;

/// Single parsed DNS answer resource record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsRecord {
    pub name: String,
    pub rtype: u16,
    pub rclass: u16,
    pub ttl: u32,
    pub rdata: Vec<u8>,
}

/// Decoded DNS response containing all answer records and extracted IPv4 `A` addresses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DnsResponse {
    pub id: u16,
    pub flags: u16,
    pub rcode: u8,
    pub answers: Vec<DnsRecord>,
    pub a_records: Vec<[u8; 4]>,
}

/// Encodes a domain name (e.g. `"updates.astralis.os"`) into RFC 1035 length-prefixed labels.
pub fn encode_domain_name(hostname: &str, out: &mut Vec<u8>) -> Result<(), NetError> {
    let trimmed = hostname.trim().trim_end_matches('.');
    if trimmed.is_empty() || trimmed.len() > 253 {
        return Err(NetError::InvalidAddress);
    }
    let start_len = out.len();
    for label in trimmed.split('.') {
        let bytes = label.as_bytes();
        if bytes.is_empty() || bytes.len() > 63 {
            return Err(NetError::InvalidAddress);
        }
        // Validate standard DNS label characters (ASCII letters, digits, hyphen, underscore).
        if !bytes
            .iter()
            .all(|&b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return Err(NetError::InvalidAddress);
        }
        out.push(bytes.len() as u8);
        out.extend_from_slice(bytes);
    }
    out.push(0); // Root label terminator
    if out.len() - start_len > 255 {
        return Err(NetError::InvalidAddress);
    }
    Ok(())
}

/// Decodes an RFC 1035 domain name at `offset` in `packet`, safely following compression pointers
/// (`0xC0 | offset`) with loop/depth protection.
///
/// Returns `(decoded_name, next_offset)` where `next_offset` points immediately after the name
/// field in the original sequential stream.
pub fn decode_domain_name(packet: &[u8], offset: usize) -> Result<(String, usize), NetError> {
    let mut name = String::new();
    let mut pos = offset;
    let mut next_offset = offset;
    let mut jumped = false;
    let mut steps = 0usize;

    loop {
        if pos >= packet.len() || steps > 64 {
            return Err(NetError::InvalidPacket);
        }
        steps += 1;

        let len_byte = packet[pos];
        if len_byte == 0 {
            if !jumped {
                next_offset = pos + 1;
            }
            break;
        }

        let tag = len_byte & 0xC0;
        if tag == 0xC0 {
            if pos + 1 >= packet.len() {
                return Err(NetError::InvalidPacket);
            }
            let ptr = (((len_byte & 0x3F) as usize) << 8) | (packet[pos + 1] as usize);
            if ptr >= packet.len() {
                return Err(NetError::InvalidPacket);
            }
            if !jumped {
                next_offset = pos + 2;
                jumped = true;
            }
            pos = ptr;
        } else if tag == 0x00 {
            let label_len = len_byte as usize;
            let start = pos + 1;
            let end = start + label_len;
            if end > packet.len() {
                return Err(NetError::InvalidPacket);
            }
            if !name.is_empty() {
                name.push('.');
            }
            for &b in &packet[start..end] {
                if b.is_ascii_graphic() {
                    name.push(b as char);
                } else {
                    return Err(NetError::InvalidPacket);
                }
            }
            pos = end;
            if !jumped {
                next_offset = pos;
            }
        } else {
            // Reserved 0x40 / 0x80 label types are invalid in standard DNS.
            return Err(NetError::InvalidPacket);
        }
    }

    Ok((name, next_offset))
}

/// Builds an RFC 1035 DNS Standard Query asking for an `A` (IPv4) record for `hostname`.
pub fn build_a_query(id: u16, hostname: &str) -> Result<Vec<u8>, NetError> {
    let mut pkt = Vec::with_capacity(64);
    pkt.extend_from_slice(&id.to_be_bytes());
    pkt.extend_from_slice(&DNS_FLAG_RD.to_be_bytes()); // Recursion Desired
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ANCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0

    encode_domain_name(hostname, &mut pkt)?;
    pkt.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
    pkt.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    Ok(pkt)
}

/// Parses a DNS response packet, verifying `expected_id`, QR flag, RCODE == 0,
/// and extracting all IPv4 `A` records from the Answer section.
pub fn parse_response(packet: &[u8], expected_id: u16) -> Result<DnsResponse, NetError> {
    if packet.len() < DNS_HEADER_LEN {
        return Err(NetError::InvalidPacket);
    }
    let id = u16::from_be_bytes([packet[0], packet[1]]);
    if id != expected_id {
        return Err(NetError::InvalidPacket);
    }
    let flags = u16::from_be_bytes([packet[2], packet[3]]);
    if (flags & DNS_FLAG_QR_RESPONSE) == 0 {
        return Err(NetError::InvalidPacket);
    }
    let rcode = (flags & 0x000F) as u8;
    if rcode != 0 {
        return Err(NetError::DnsFailed);
    }

    let qdcount = u16::from_be_bytes([packet[4], packet[5]]) as usize;
    let ancount = u16::from_be_bytes([packet[6], packet[7]]) as usize;

    let mut offset = DNS_HEADER_LEN;

    // Skip Question section.
    for _ in 0..qdcount {
        let (_, next) = decode_domain_name(packet, offset)?;
        if next + 4 > packet.len() {
            return Err(NetError::InvalidPacket);
        }
        offset = next + 4; // QTYPE (2) + QCLASS (2)
    }

    // Parse Answer records.
    let mut answers = Vec::with_capacity(ancount.min(32));
    let mut a_records = Vec::new();

    for _ in 0..ancount {
        let (name, next) = decode_domain_name(packet, offset)?;
        if next + 10 > packet.len() {
            return Err(NetError::InvalidPacket);
        }
        let rtype = u16::from_be_bytes([packet[next], packet[next + 1]]);
        let rclass = u16::from_be_bytes([packet[next + 2], packet[next + 3]]);
        let ttl = u32::from_be_bytes([
            packet[next + 4],
            packet[next + 5],
            packet[next + 6],
            packet[next + 7],
        ]);
        let rdlength = u16::from_be_bytes([packet[next + 8], packet[next + 9]]) as usize;
        let rdata_start = next + 10;
        let rdata_end = rdata_start + rdlength;
        if rdata_end > packet.len() {
            return Err(NetError::InvalidPacket);
        }
        let rdata = packet[rdata_start..rdata_end].to_vec();
        if rtype == DNS_TYPE_A && rclass == DNS_CLASS_IN && rdlength == 4 {
            a_records.push([rdata[0], rdata[1], rdata[2], rdata[3]]);
        }
        answers.push(DnsRecord {
            name,
            rtype,
            rclass,
            ttl,
            rdata,
        });
        offset = rdata_end;
    }

    Ok(DnsResponse {
        id,
        flags,
        rcode,
        answers,
        a_records,
    })
}

/// Builds a valid RFC 1035 DNS `A`-record response packet (useful for mock DNS servers and tests).
///
/// When `use_compression` is `true`, the Answer NAME uses a `0xC00C` compression pointer pointing
/// back to the Question QNAME at byte offset 12.
pub fn build_a_response(
    id: u16,
    hostname: &str,
    ipv4: [u8; 4],
    ttl: u32,
    use_compression: bool,
) -> Result<Vec<u8>, NetError> {
    let mut pkt = Vec::with_capacity(96);
    pkt.extend_from_slice(&id.to_be_bytes());
    let flags = DNS_FLAG_QR_RESPONSE | DNS_FLAG_RD | DNS_FLAG_RA;
    pkt.extend_from_slice(&flags.to_be_bytes());
    pkt.extend_from_slice(&1u16.to_be_bytes()); // QDCOUNT = 1
    pkt.extend_from_slice(&1u16.to_be_bytes()); // ANCOUNT = 1
    pkt.extend_from_slice(&0u16.to_be_bytes()); // NSCOUNT = 0
    pkt.extend_from_slice(&0u16.to_be_bytes()); // ARCOUNT = 0

    // Question (starts at offset 12 = 0x0C)
    encode_domain_name(hostname, &mut pkt)?;
    pkt.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
    pkt.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());

    // Answer
    if use_compression {
        pkt.push(0xC0);
        pkt.push(0x0C);
    } else {
        encode_domain_name(hostname, &mut pkt)?;
    }
    pkt.extend_from_slice(&DNS_TYPE_A.to_be_bytes());
    pkt.extend_from_slice(&DNS_CLASS_IN.to_be_bytes());
    pkt.extend_from_slice(&ttl.to_be_bytes());
    pkt.extend_from_slice(&4u16.to_be_bytes());
    pkt.extend_from_slice(&ipv4);
    Ok(pkt)
}
