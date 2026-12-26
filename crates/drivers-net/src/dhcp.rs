//! RFC 2131 / RFC 2132 DHCPv4 Client packet encoder and decoder.
//!
//! Supports full 4-way negotiation (`DISCOVER -> OFFER -> REQUEST -> ACK`)
//! including Subnet Mask (Option 1), Router/Gateway (Option 3), DNS Server (Option 6),
//! Requested IP (Option 50), Lease Time (Option 51), Message Type (Option 53),
//! Server Identifier (Option 54), and Parameter Request List (Option 55).

use alloc::vec;
use alloc::vec::Vec;

use crate::error::NetError;

/// Standard DHCPv4 UDP ports.
pub const DHCP_SERVER_PORT: u16 = 67;
pub const DHCP_CLIENT_PORT: u16 = 68;

/// BOOTP fixed header size before the 4-byte DHCP magic cookie.
pub const BOOTP_HEADER_LEN: usize = 236;
/// Minimum total DHCP payload size (padded to 300 bytes for compatibility with strict servers).
pub const DHCP_MIN_PACKET_LEN: usize = 300;
/// RFC 2131 DHCP magic cookie (`99.130.83.99`).
pub const DHCP_MAGIC_COOKIE: [u8; 4] = [99, 130, 83, 99];

/// BOOTP operation codes.
pub const BOOTP_OP_REQUEST: u8 = 1;
pub const BOOTP_OP_REPLY: u8 = 2;

/// BOOTP hardware type / length for Ethernet.
pub const BOOTP_HTYPE_ETH: u8 = 1;
pub const BOOTP_HLEN_ETH: u8 = 6;
/// Broadcast flag in BOOTP `flags` field (`0x8000`).
pub const BOOTP_FLAG_BROADCAST: u16 = 0x8000;

/// DHCP Message Types (Option 53).
pub const DHCP_MSG_DISCOVER: u8 = 1;
pub const DHCP_MSG_OFFER: u8 = 2;
pub const DHCP_MSG_REQUEST: u8 = 3;
pub const DHCP_MSG_DECLINE: u8 = 4;
pub const DHCP_MSG_ACK: u8 = 5;
pub const DHCP_MSG_NAK: u8 = 6;
pub const DHCP_MSG_RELEASE: u8 = 7;

/// DHCP Option codes (RFC 2132).
pub const OPT_PAD: u8 = 0;
pub const OPT_SUBNET_MASK: u8 = 1;
pub const OPT_ROUTER: u8 = 3;
pub const OPT_DNS: u8 = 6;
pub const OPT_HOSTNAME: u8 = 12;
pub const OPT_DOMAIN_NAME: u8 = 15;
pub const OPT_REQUESTED_IP: u8 = 50;
pub const OPT_LEASE_TIME: u8 = 51;
pub const OPT_MESSAGE_TYPE: u8 = 53;
pub const OPT_SERVER_ID: u8 = 54;
pub const OPT_PARAM_REQUEST_LIST: u8 = 55;
pub const OPT_CLIENT_ID: u8 = 61;
pub const OPT_END: u8 = 255;

/// Active DHCPv4 lease obtained from a DHCP server (e.g. QEMU SLIRP or VMware NAT).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DhcpLease {
    pub ip_addr: [u8; 4],
    pub subnet_mask: [u8; 4],
    pub gateway: Option<[u8; 4]>,
    pub dns_server: Option<[u8; 4]>,
    pub server_ip: [u8; 4],
    pub lease_time_secs: u32,
}

/// Decoded DHCPv4 message (used for both client reception and mock server testing).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DhcpMessage {
    pub op: u8,
    pub xid: u32,
    pub flags: u16,
    pub ciaddr: [u8; 4],
    pub yiaddr: [u8; 4],
    pub siaddr: [u8; 4],
    pub chaddr: [u8; 6],
    pub msg_type: Option<u8>,
    pub subnet_mask: Option<[u8; 4]>,
    pub gateway: Option<[u8; 4]>,
    pub dns_servers: Vec<[u8; 4]>,
    pub server_id: Option<[u8; 4]>,
    pub requested_ip: Option<[u8; 4]>,
    pub lease_time_secs: Option<u32>,
}

impl DhcpMessage {
    /// Parses a raw DHCPv4 UDP payload.
    pub fn parse(data: &[u8]) -> Result<Self, NetError> {
        if data.len() < BOOTP_HEADER_LEN + 4 {
            return Err(NetError::InvalidPacket);
        }
        if data[BOOTP_HEADER_LEN..BOOTP_HEADER_LEN + 4] != DHCP_MAGIC_COOKIE {
            return Err(NetError::InvalidPacket);
        }

        let op = data[0];
        let xid = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
        let flags = u16::from_be_bytes([data[10], data[11]]);
        let ciaddr = [data[12], data[13], data[14], data[15]];
        let yiaddr = [data[16], data[17], data[18], data[19]];
        let siaddr = [data[20], data[21], data[22], data[23]];
        let chaddr = [data[28], data[29], data[30], data[31], data[32], data[33]];

        let mut msg = Self {
            op,
            xid,
            flags,
            ciaddr,
            yiaddr,
            siaddr,
            chaddr,
            msg_type: None,
            subnet_mask: None,
            gateway: None,
            dns_servers: Vec::new(),
            server_id: None,
            requested_ip: None,
            lease_time_secs: None,
        };

        let mut idx = BOOTP_HEADER_LEN + 4;
        while idx < data.len() {
            let code = data[idx];
            idx += 1;
            if code == OPT_PAD {
                continue;
            }
            if code == OPT_END {
                break;
            }
            if idx >= data.len() {
                break;
            }
            let opt_len = data[idx] as usize;
            idx += 1;
            if idx + opt_len > data.len() {
                return Err(NetError::InvalidPacket);
            }
            let val = &data[idx..idx + opt_len];
            idx += opt_len;

            match code {
                OPT_MESSAGE_TYPE if opt_len == 1 => {
                    msg.msg_type = Some(val[0]);
                }
                OPT_SUBNET_MASK if opt_len >= 4 => {
                    msg.subnet_mask = Some([val[0], val[1], val[2], val[3]]);
                }
                OPT_ROUTER if opt_len >= 4 => {
                    msg.gateway = Some([val[0], val[1], val[2], val[3]]);
                }
                OPT_DNS if opt_len >= 4 => {
                    for chunk in val.chunks_exact(4) {
                        msg.dns_servers
                            .push([chunk[0], chunk[1], chunk[2], chunk[3]]);
                    }
                }
                OPT_SERVER_ID if opt_len >= 4 => {
                    msg.server_id = Some([val[0], val[1], val[2], val[3]]);
                }
                OPT_REQUESTED_IP if opt_len >= 4 => {
                    msg.requested_ip = Some([val[0], val[1], val[2], val[3]]);
                }
                OPT_LEASE_TIME if opt_len >= 4 => {
                    msg.lease_time_secs =
                        Some(u32::from_be_bytes([val[0], val[1], val[2], val[3]]));
                }
                _ => {}
            }
        }

        Ok(msg)
    }

    /// Extracts a [`DhcpLease`] from an OFFER or ACK message, using `fallback_server_ip`
    /// if Option 54 (Server Identifier) and `siaddr` are both omitted.
    pub fn to_lease(&self, fallback_server_ip: [u8; 4]) -> Option<DhcpLease> {
        if self.yiaddr == [0, 0, 0, 0] {
            return None;
        }
        let server_ip = self
            .server_id
            .or_else(|| {
                if self.siaddr != [0, 0, 0, 0] {
                    Some(self.siaddr)
                } else {
                    None
                }
            })
            .unwrap_or(fallback_server_ip);

        Some(DhcpLease {
            ip_addr: self.yiaddr,
            subnet_mask: self.subnet_mask.unwrap_or([255, 255, 255, 0]),
            gateway: self.gateway,
            dns_server: self.dns_servers.first().copied(),
            server_ip,
            lease_time_secs: self.lease_time_secs.unwrap_or(86_400),
        })
    }
}

/// Initializes a 240-byte BOOTP header + DHCP magic cookie buffer.
fn init_bootp_header(
    op: u8,
    xid: u32,
    flags: u16,
    yiaddr: [u8; 4],
    siaddr: [u8; 4],
    mac: [u8; 6],
) -> Vec<u8> {
    let mut pkt = vec![0u8; DHCP_MIN_PACKET_LEN];
    pkt[0] = op;
    pkt[1] = BOOTP_HTYPE_ETH;
    pkt[2] = BOOTP_HLEN_ETH;
    pkt[3] = 0; // hops
    pkt[4..8].copy_from_slice(&xid.to_be_bytes());
    // secs = 0
    pkt[10..12].copy_from_slice(&flags.to_be_bytes());
    pkt[16..20].copy_from_slice(&yiaddr);
    pkt[20..24].copy_from_slice(&siaddr);
    pkt[28..34].copy_from_slice(&mac);
    pkt[BOOTP_HEADER_LEN..BOOTP_HEADER_LEN + 4].copy_from_slice(&DHCP_MAGIC_COOKIE);
    pkt.truncate(BOOTP_HEADER_LEN + 4);
    pkt
}

#[inline]
fn push_option(pkt: &mut Vec<u8>, code: u8, payload: &[u8]) {
    pkt.push(code);
    pkt.push(payload.len() as u8);
    pkt.extend_from_slice(payload);
}

#[inline]
fn finalize_options(pkt: &mut Vec<u8>) {
    pkt.push(OPT_END);
    if pkt.len() < DHCP_MIN_PACKET_LEN {
        pkt.resize(DHCP_MIN_PACKET_LEN, 0);
    }
}

/// Builds a DHCPv4 `DISCOVER` payload ready to send from `0.0.0.0:68` to `255.255.255.255:67`.
pub fn build_discover(mac: [u8; 6], xid: u32) -> Vec<u8> {
    let mut pkt = init_bootp_header(
        BOOTP_OP_REQUEST,
        xid,
        BOOTP_FLAG_BROADCAST,
        [0, 0, 0, 0],
        [0, 0, 0, 0],
        mac,
    );
    push_option(&mut pkt, OPT_MESSAGE_TYPE, &[DHCP_MSG_DISCOVER]);
    let client_id = [BOOTP_HTYPE_ETH, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]];
    push_option(&mut pkt, OPT_CLIENT_ID, &client_id);
    push_option(&mut pkt, OPT_HOSTNAME, b"astralis");
    push_option(
        &mut pkt,
        OPT_PARAM_REQUEST_LIST,
        &[OPT_SUBNET_MASK, OPT_ROUTER, OPT_DNS, OPT_DOMAIN_NAME, OPT_LEASE_TIME],
    );
    finalize_options(&mut pkt);
    pkt
}

/// Builds a DHCPv4 `REQUEST` payload accepting `requested_ip` from `server_ip`.
pub fn build_request(
    mac: [u8; 6],
    xid: u32,
    requested_ip: [u8; 4],
    server_ip: [u8; 4],
) -> Vec<u8> {
    let mut pkt = init_bootp_header(
        BOOTP_OP_REQUEST,
        xid,
        BOOTP_FLAG_BROADCAST,
        [0, 0, 0, 0],
        [0, 0, 0, 0],
        mac,
    );
    push_option(&mut pkt, OPT_MESSAGE_TYPE, &[DHCP_MSG_REQUEST]);
    let client_id = [BOOTP_HTYPE_ETH, mac[0], mac[1], mac[2], mac[3], mac[4], mac[5]];
    push_option(&mut pkt, OPT_CLIENT_ID, &client_id);
    push_option(&mut pkt, OPT_REQUESTED_IP, &requested_ip);
    push_option(&mut pkt, OPT_SERVER_ID, &server_ip);
    push_option(&mut pkt, OPT_HOSTNAME, b"astralis");
    push_option(
        &mut pkt,
        OPT_PARAM_REQUEST_LIST,
        &[OPT_SUBNET_MASK, OPT_ROUTER, OPT_DNS, OPT_DOMAIN_NAME, OPT_LEASE_TIME],
    );
    finalize_options(&mut pkt);
    pkt
}

/// Builds a DHCPv4 server reply (`OFFER`, `ACK`, or `NAK`) for testing and loopback servers.
pub fn build_server_reply(
    msg_type: u8,
    mac: [u8; 6],
    xid: u32,
    lease: &DhcpLease,
) -> Vec<u8> {
    let yiaddr = if msg_type == DHCP_MSG_NAK {
        [0, 0, 0, 0]
    } else {
        lease.ip_addr
    };
    let mut pkt = init_bootp_header(
        BOOTP_OP_REPLY,
        xid,
        BOOTP_FLAG_BROADCAST,
        yiaddr,
        lease.server_ip,
        mac,
    );
    push_option(&mut pkt, OPT_MESSAGE_TYPE, &[msg_type]);
    push_option(&mut pkt, OPT_SERVER_ID, &lease.server_ip);
    if msg_type != DHCP_MSG_NAK {
        push_option(&mut pkt, OPT_SUBNET_MASK, &lease.subnet_mask);
        if let Some(gw) = lease.gateway {
            push_option(&mut pkt, OPT_ROUTER, &gw);
        }
        if let Some(dns) = lease.dns_server {
            push_option(&mut pkt, OPT_DNS, &dns);
        }
        push_option(&mut pkt, OPT_LEASE_TIME, &lease.lease_time_secs.to_be_bytes());
    }
    finalize_options(&mut pkt);
    pkt
}
