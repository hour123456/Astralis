//! Ethernet II (IEEE 802.3 DIX) Layer-2 framing, EtherType decoding, and MAC address helpers.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use crate::error::NetError;

/// Standard Ethernet II header length in bytes (6B dst + 6B src + 2B EtherType).
pub const ETH_HEADER_LEN: usize = 14;
/// Minimum Ethernet frame payload size before FCS (excluding 14B header -> 46B payload, 60B frame).
pub const ETH_MIN_FRAME_LEN: usize = 60;
/// Standard Ethernet Maximum Transmission Unit (MTU) payload bytes.
pub const ETH_MTU: usize = 1500;
/// Maximum standard Ethernet II frame length without 4-byte FCS (14B header + 1500B payload).
pub const ETH_MAX_FRAME_LEN: usize = ETH_HEADER_LEN + ETH_MTU;
/// Maximum Ethernet frame buffer size allowing optional VLAN tag + FCS.
pub const ETH_BUFFER_LEN: usize = 2048;

/// Broadcast Ethernet MAC address (`FF:FF:FF:FF:FF:FF`).
pub const BROADCAST_MAC: [u8; 6] = [0xFF; 6];
/// All-zero invalid/unspecified MAC address (`00:00:00:00:00:00`).
pub const ZERO_MAC: [u8; 6] = [0x00; 6];

/// EtherType constants (big-endian wire values).
pub const ETHERTYPE_IPV4: u16 = 0x0800;
pub const ETHERTYPE_ARP: u16 = 0x0806;
pub const ETHERTYPE_VLAN: u16 = 0x8100;
pub const ETHERTYPE_IPV6: u16 = 0x86DD;

/// Decoded Ethernet II EtherType.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EtherType {
    Ipv4,
    Arp,
    Vlan,
    Ipv6,
    Unknown(u16),
}

impl EtherType {
    #[inline]
    pub const fn from_u16(val: u16) -> Self {
        match val {
            ETHERTYPE_IPV4 => Self::Ipv4,
            ETHERTYPE_ARP => Self::Arp,
            ETHERTYPE_VLAN => Self::Vlan,
            ETHERTYPE_IPV6 => Self::Ipv6,
            other => Self::Unknown(other),
        }
    }

    #[inline]
    pub const fn to_u16(self) -> u16 {
        match self {
            Self::Ipv4 => ETHERTYPE_IPV4,
            Self::Arp => ETHERTYPE_ARP,
            Self::Vlan => ETHERTYPE_VLAN,
            Self::Ipv6 => ETHERTYPE_IPV6,
            Self::Unknown(v) => v,
        }
    }
}

/// Parsed Ethernet II frame header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EthernetHeader {
    pub dst_mac: [u8; 6],
    pub src_mac: [u8; 6],
    pub ethertype: u16,
}

impl EthernetHeader {
    /// Parses an Ethernet II header (and strips a single 802.1Q VLAN tag if present).
    pub fn parse(frame: &[u8]) -> Result<(Self, &[u8]), NetError> {
        if frame.len() < ETH_HEADER_LEN {
            return Err(NetError::InvalidPacket);
        }
        let mut dst_mac = [0u8; 6];
        let mut src_mac = [0u8; 6];
        dst_mac.copy_from_slice(&frame[0..6]);
        src_mac.copy_from_slice(&frame[6..12]);
        let mut ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        let mut payload_offset = ETH_HEADER_LEN;

        // Gracefully unwrap a single 802.1Q VLAN header (4 bytes: 2B TCI + 2B inner EtherType).
        if ethertype == ETHERTYPE_VLAN {
            if frame.len() < ETH_HEADER_LEN + 4 {
                return Err(NetError::InvalidPacket);
            }
            ethertype = u16::from_be_bytes([frame[16], frame[17]]);
            payload_offset = ETH_HEADER_LEN + 4;
        }

        Ok((
            Self {
                dst_mac,
                src_mac,
                ethertype,
            },
            &frame[payload_offset..],
        ))
    }

    /// Returns the decoded [`EtherType`].
    #[inline]
    pub const fn ether_type(&self) -> EtherType {
        EtherType::from_u16(self.ethertype)
    }

    /// Writes this 14-byte header into `out[..14]`.
    pub fn write_to(&self, out: &mut [u8]) -> Result<(), NetError> {
        if out.len() < ETH_HEADER_LEN {
            return Err(NetError::BufferTooSmall);
        }
        out[0..6].copy_from_slice(&self.dst_mac);
        out[6..12].copy_from_slice(&self.src_mac);
        out[12..14].copy_from_slice(&self.ethertype.to_be_bytes());
        Ok(())
    }
}

/// Encodes a complete Ethernet II frame (padded to at least 60 bytes so every NIC transmits validly).
pub fn encode_frame(
    dst_mac: [u8; 6],
    src_mac: [u8; 6],
    ethertype: u16,
    payload: &[u8],
) -> Result<Vec<u8>, NetError> {
    if payload.len() > ETH_MTU {
        return Err(NetError::BufferTooSmall);
    }
    let raw_len = ETH_HEADER_LEN + payload.len();
    let frame_len = raw_len.max(ETH_MIN_FRAME_LEN);
    let mut frame = Vec::with_capacity(frame_len);
    frame.extend_from_slice(&dst_mac);
    frame.extend_from_slice(&src_mac);
    frame.extend_from_slice(&ethertype.to_be_bytes());
    frame.extend_from_slice(payload);
    if frame.len() < ETH_MIN_FRAME_LEN {
        frame.resize(ETH_MIN_FRAME_LEN, 0);
    }
    Ok(frame)
}

/// Returns `true` if `mac` is a valid non-zero, non-broadcast unicast MAC address.
#[inline]
pub const fn is_valid_unicast_mac(mac: [u8; 6]) -> bool {
    let all_zero = mac[0] == 0
        && mac[1] == 0
        && mac[2] == 0
        && mac[3] == 0
        && mac[4] == 0
        && mac[5] == 0;
    let all_ff = mac[0] == 0xFF
        && mac[1] == 0xFF
        && mac[2] == 0xFF
        && mac[3] == 0xFF
        && mac[4] == 0xFF
        && mac[5] == 0xFF;
    let is_multicast = (mac[0] & 0x01) != 0;
    !all_zero && !all_ff && !is_multicast
}

/// Formats a 6-byte MAC address as lowercase colon-separated hex (`52:54:00:12:34:56`).
pub fn format_mac(mac: [u8; 6]) -> String {
    format!(
        "{:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]
    )
}
