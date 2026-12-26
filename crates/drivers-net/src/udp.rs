//! UDP (RFC 768) header codec and IPv4 pseudo-header checksum verification.

use alloc::vec::Vec;

use crate::error::NetError;
use crate::ipv4::{
    internet_checksum_add, internet_checksum_finalize, pseudo_header_checksum, IP_PROTO_UDP,
};

/// Standard UDP header length in bytes.
pub const UDP_HEADER_LEN: usize = 8;

/// Parsed UDP header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UdpHeader {
    pub src_port: u16,
    pub dst_port: u16,
    pub length: u16,
    pub checksum: u16,
}

impl UdpHeader {
    /// Parses a UDP datagram from an IPv4 payload and validates its length and checksum.
    ///
    /// Per RFC 768, a transmitted checksum of `0x0000` over IPv4 means "checksum disabled".
    pub fn parse(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        data: &[u8],
    ) -> Result<(Self, &[u8]), NetError> {
        if data.len() < UDP_HEADER_LEN {
            return Err(NetError::InvalidPacket);
        }
        let src_port = u16::from_be_bytes([data[0], data[1]]);
        let dst_port = u16::from_be_bytes([data[2], data[3]]);
        let length = u16::from_be_bytes([data[4], data[5]]);
        let checksum = u16::from_be_bytes([data[6], data[7]]);

        let len_usize = length as usize;
        if len_usize < UDP_HEADER_LEN || len_usize > data.len() {
            return Err(NetError::InvalidPacket);
        }

        if checksum != 0 {
            let sum = pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_UDP, length);
            let sum = internet_checksum_add(sum, &data[..len_usize]);
            if internet_checksum_finalize(sum) != 0 {
                return Err(NetError::ChecksumMismatch);
            }
        }

        Ok((
            Self {
                src_port,
                dst_port,
                length,
                checksum,
            },
            &data[UDP_HEADER_LEN..len_usize],
        ))
    }
}

/// Computes the RFC 768 UDP checksum over IPv4 pseudo-header, UDP header, and payload.
/// Maps computed `0x0000` to `0xFFFF` as required by RFC 768.
pub fn compute_udp_checksum(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<u16, NetError> {
    let total_len = UDP_HEADER_LEN
        .checked_add(payload.len())
        .ok_or(NetError::BufferTooSmall)?;
    if total_len > u16::MAX as usize {
        return Err(NetError::BufferTooSmall);
    }
    let len_u16 = total_len as u16;
    let mut header = [0u8; UDP_HEADER_LEN];
    header[0..2].copy_from_slice(&src_port.to_be_bytes());
    header[2..4].copy_from_slice(&dst_port.to_be_bytes());
    header[4..6].copy_from_slice(&len_u16.to_be_bytes());
    header[6..8].copy_from_slice(&[0, 0]);

    let sum = pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_UDP, len_u16);
    let sum = internet_checksum_add(sum, &header);
    let sum = internet_checksum_add(sum, payload);
    let csum = internet_checksum_finalize(sum);
    Ok(if csum == 0 { 0xFFFF } else { csum })
}

/// Builds a complete UDP datagram with a valid RFC 768 IPv4 pseudo-header checksum.
pub fn build_datagram(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    payload: &[u8],
) -> Result<Vec<u8>, NetError> {
    let total_len = UDP_HEADER_LEN
        .checked_add(payload.len())
        .ok_or(NetError::BufferTooSmall)?;
    if total_len > u16::MAX as usize {
        return Err(NetError::BufferTooSmall);
    }
    let csum = compute_udp_checksum(src_ip, dst_ip, src_port, dst_port, payload)?;
    let mut out = Vec::with_capacity(total_len);
    out.extend_from_slice(&src_port.to_be_bytes());
    out.extend_from_slice(&dst_port.to_be_bytes());
    out.extend_from_slice(&(total_len as u16).to_be_bytes());
    out.extend_from_slice(&csum.to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}
