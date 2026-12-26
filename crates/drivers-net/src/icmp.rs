//! ICMPv4 (RFC 792) Echo Request / Echo Reply codec for `ping`.

use alloc::vec::Vec;

use crate::error::NetError;
use crate::ipv4::internet_checksum;

/// Minimum ICMP header length in bytes (type, code, checksum, id, sequence).
pub const ICMP_HEADER_LEN: usize = 8;

/// ICMP Message Types.
pub const ICMP_TYPE_ECHO_REPLY: u8 = 0;
pub const ICMP_TYPE_DEST_UNREACHABLE: u8 = 3;
pub const ICMP_TYPE_ECHO_REQUEST: u8 = 8;
pub const ICMP_TYPE_TIME_EXCEEDED: u8 = 11;

/// Parsed ICMP packet header (Echo Request/Reply fields decoded).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IcmpHeader {
    pub msg_type: u8,
    pub code: u8,
    pub checksum: u16,
    pub identifier: u16,
    pub sequence: u16,
}

impl IcmpHeader {
    /// Parses an ICMP message and validates its RFC 1071 checksum.
    pub fn parse(data: &[u8]) -> Result<(Self, &[u8]), NetError> {
        if data.len() < ICMP_HEADER_LEN {
            return Err(NetError::InvalidPacket);
        }
        if internet_checksum(data) != 0 {
            return Err(NetError::ChecksumMismatch);
        }
        let header = Self {
            msg_type: data[0],
            code: data[1],
            checksum: u16::from_be_bytes([data[2], data[3]]),
            identifier: u16::from_be_bytes([data[4], data[5]]),
            sequence: u16::from_be_bytes([data[6], data[7]]),
        };
        Ok((header, &data[ICMP_HEADER_LEN..]))
    }
}

/// Builds an ICMP packet with the given type/code/identifier/sequence and valid checksum.
pub fn build_packet(
    msg_type: u8,
    code: u8,
    identifier: u16,
    sequence: u16,
    payload: &[u8],
) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(ICMP_HEADER_LEN + payload.len());
    pkt.push(msg_type);
    pkt.push(code);
    pkt.extend_from_slice(&[0, 0]); // Checksum placeholder
    pkt.extend_from_slice(&identifier.to_be_bytes());
    pkt.extend_from_slice(&sequence.to_be_bytes());
    pkt.extend_from_slice(payload);

    let csum = internet_checksum(&pkt);
    pkt[2..4].copy_from_slice(&csum.to_be_bytes());
    pkt
}

/// Builds an ICMP Echo Request (`ping`) packet.
pub fn build_echo_request(identifier: u16, sequence: u16, payload: &[u8]) -> Vec<u8> {
    build_packet(ICMP_TYPE_ECHO_REQUEST, 0, identifier, sequence, payload)
}

/// Builds an ICMP Echo Reply (`pong`) packet matching an incoming Echo Request.
pub fn build_echo_reply(identifier: u16, sequence: u16, payload: &[u8]) -> Vec<u8> {
    build_packet(ICMP_TYPE_ECHO_REPLY, 0, identifier, sequence, payload)
}
