//! RFC 826 Address Resolution Protocol (ARP) packet codec and ARP neighbor cache.

use alloc::vec::Vec;

use crate::error::NetError;
use crate::eth::{self, BROADCAST_MAC, ETHERTYPE_ARP, ZERO_MAC};

/// Standard Ethernet + IPv4 ARP packet length in bytes.
pub const ARP_PACKET_LEN: usize = 28;
pub const ARP_HTYPE_ETHERNET: u16 = 1;
pub const ARP_PTYPE_IPV4: u16 = 0x0800;
pub const ARP_HLEN_ETHERNET: u8 = 6;
pub const ARP_PLEN_IPV4: u8 = 4;
pub const ARP_OP_REQUEST: u16 = 1;
pub const ARP_OP_REPLY: u16 = 2;

/// Default ARP cache entry time-to-live (5 minutes).
pub const DEFAULT_ARP_TTL_MS: u64 = 300_000;
/// Maximum number of entries cached in [`ArpTable`].
pub const MAX_ARP_ENTRIES: usize = 64;

/// Parsed IPv4-over-Ethernet ARP packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArpPacket {
    pub operation: u16,
    pub sender_mac: [u8; 6],
    pub sender_ip: [u8; 4],
    pub target_mac: [u8; 6],
    pub target_ip: [u8; 4],
}

impl ArpPacket {
    /// Parses a 28-byte Ethernet/IPv4 ARP payload.
    pub fn parse(data: &[u8]) -> Result<Self, NetError> {
        if data.len() < ARP_PACKET_LEN {
            return Err(NetError::InvalidPacket);
        }
        let htype = u16::from_be_bytes([data[0], data[1]]);
        let ptype = u16::from_be_bytes([data[2], data[3]]);
        let hlen = data[4];
        let plen = data[5];
        if htype != ARP_HTYPE_ETHERNET
            || ptype != ARP_PTYPE_IPV4
            || hlen != ARP_HLEN_ETHERNET
            || plen != ARP_PLEN_IPV4
        {
            return Err(NetError::Unsupported);
        }
        let operation = u16::from_be_bytes([data[6], data[7]]);
        let mut sender_mac = [0u8; 6];
        let mut sender_ip = [0u8; 4];
        let mut target_mac = [0u8; 6];
        let mut target_ip = [0u8; 4];
        sender_mac.copy_from_slice(&data[8..14]);
        sender_ip.copy_from_slice(&data[14..18]);
        target_mac.copy_from_slice(&data[18..24]);
        target_ip.copy_from_slice(&data[24..28]);

        Ok(Self {
            operation,
            sender_mac,
            sender_ip,
            target_mac,
            target_ip,
        })
    }

    /// Encodes this ARP packet into its 28-byte wire representation.
    pub fn encode(&self) -> [u8; ARP_PACKET_LEN] {
        let mut out = [0u8; ARP_PACKET_LEN];
        out[0..2].copy_from_slice(&ARP_HTYPE_ETHERNET.to_be_bytes());
        out[2..4].copy_from_slice(&ARP_PTYPE_IPV4.to_be_bytes());
        out[4] = ARP_HLEN_ETHERNET;
        out[5] = ARP_PLEN_IPV4;
        out[6..8].copy_from_slice(&self.operation.to_be_bytes());
        out[8..14].copy_from_slice(&self.sender_mac);
        out[14..18].copy_from_slice(&self.sender_ip);
        out[18..24].copy_from_slice(&self.target_mac);
        out[24..28].copy_from_slice(&self.target_ip);
        out
    }

    /// Builds an Ethernet-framed broadcast ARP Request asking "who has `target_ip`?".
    pub fn build_request_frame(
        src_mac: [u8; 6],
        src_ip: [u8; 4],
        target_ip: [u8; 4],
    ) -> Result<Vec<u8>, NetError> {
        let pkt = Self {
            operation: ARP_OP_REQUEST,
            sender_mac: src_mac,
            sender_ip: src_ip,
            target_mac: ZERO_MAC,
            target_ip,
        };
        eth::encode_frame(BROADCAST_MAC, src_mac, ETHERTYPE_ARP, &pkt.encode())
    }

    /// Builds an Ethernet-framed unicast ARP Reply telling `target_mac`/`target_ip` our MAC.
    pub fn build_reply_frame(
        src_mac: [u8; 6],
        src_ip: [u8; 4],
        target_mac: [u8; 6],
        target_ip: [u8; 4],
    ) -> Result<Vec<u8>, NetError> {
        let pkt = Self {
            operation: ARP_OP_REPLY,
            sender_mac: src_mac,
            sender_ip: src_ip,
            target_mac,
            target_ip,
        };
        eth::encode_frame(target_mac, src_mac, ETHERTYPE_ARP, &pkt.encode())
    }
}

/// Single entry inside [`ArpTable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ArpEntry {
    pub ip: [u8; 4],
    pub mac: [u8; 6],
    pub updated_ms: u64,
    pub is_static: bool,
}

/// Bounded IPv4 -> MAC ARP cache with TTL expiration and LRU eviction.
#[derive(Debug, Clone)]
pub struct ArpTable {
    entries: Vec<ArpEntry>,
    ttl_ms: u64,
}

impl ArpTable {
    /// Creates an empty ARP cache with the default 5-minute TTL.
    pub fn new() -> Self {
        Self::with_ttl(DEFAULT_ARP_TTL_MS)
    }

    /// Creates an empty ARP cache with a custom TTL in milliseconds.
    pub fn with_ttl(ttl_ms: u64) -> Self {
        Self {
            entries: Vec::new(),
            ttl_ms,
        }
    }

    /// Inserts or refreshes a learned dynamic ARP entry.
    pub fn insert(&mut self, ip: [u8; 4], mac: [u8; 6], now_ms: u64) {
        if ip == [0, 0, 0, 0] || mac == ZERO_MAC || mac == BROADCAST_MAC {
            return;
        }
        if let Some(existing) = self.entries.iter_mut().find(|e| e.ip == ip) {
            existing.mac = mac;
            existing.updated_ms = now_ms;
            return;
        }
        if self.entries.len() >= MAX_ARP_ENTRIES {
            // Evict the oldest non-static entry.
            if let Some((idx, _)) = self
                .entries
                .iter()
                .enumerate()
                .filter(|(_, e)| !e.is_static)
                .min_by_key(|(_, e)| e.updated_ms)
            {
                self.entries.swap_remove(idx);
            } else {
                return;
            }
        }
        self.entries.push(ArpEntry {
            ip,
            mac,
            updated_ms: now_ms,
            is_static: false,
        });
    }

    /// Inserts a permanent static ARP mapping (never expires).
    pub fn insert_static(&mut self, ip: [u8; 4], mac: [u8; 6]) {
        if let Some(existing) = self.entries.iter_mut().find(|e| e.ip == ip) {
            existing.mac = mac;
            existing.is_static = true;
            return;
        }
        if self.entries.len() >= MAX_ARP_ENTRIES {
            if let Some(pos) = self.entries.iter().position(|e| !e.is_static) {
                self.entries.swap_remove(pos);
            } else {
                return;
            }
        }
        self.entries.push(ArpEntry {
            ip,
            mac,
            updated_ms: 0,
            is_static: true,
        });
    }

    /// Looks up the MAC address for `ip`, ignoring expired dynamic entries.
    pub fn lookup(&self, ip: [u8; 4], now_ms: u64) -> Option<[u8; 6]> {
        if ip == [255, 255, 255, 255] {
            return Some(BROADCAST_MAC);
        }
        self.entries
            .iter()
            .find(|e| e.ip == ip && (e.is_static || now_ms.saturating_sub(e.updated_ms) <= self.ttl_ms))
            .map(|e| e.mac)
    }

    /// Removes all expired dynamic entries.
    pub fn purge_expired(&mut self, now_ms: u64) {
        let ttl = self.ttl_ms;
        self.entries
            .retain(|e| e.is_static || now_ms.saturating_sub(e.updated_ms) <= ttl);
    }

    /// Clears all entries from the cache.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Returns the current number of cached entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` if no entries are cached.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Returns a slice of all cached ARP entries.
    pub fn entries(&self) -> &[ArpEntry] {
        &self.entries
    }
}

impl Default for ArpTable {
    fn default() -> Self {
        Self::new()
    }
}
