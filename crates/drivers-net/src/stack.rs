//! Unified Pure-Rust TCP/IPv4 Network Stack Manager (`NetStack`).
//!
//! Wraps any [`NetworkDevice`] (Intel e1000/e1000e, Realtek RTL8168/8111/8125, VMware VMXNET3,
//! or [`crate::LoopbackNetDevice`]) and provides:
//! - Static and DHCPv4 automatic configuration (`configure_static`, `configure_dhcp`)
//! - ARP resolution and automatic ARP reply handling (`resolve_arp`)
//! - ICMP Echo Request/Reply (`ping`) and automatic Echo Reply responder
//! - UDP datagram send/receive and RFC 1035 DNS A-record resolution (`dns_resolve`)
//! - RFC 793 TCP client (`tcp_exchange`)
//! - HTTP/1.1 GET client (`http_get`, `http_get_with_timeout`, `http_get_url`)

use alloc::collections::VecDeque;
use alloc::vec::Vec;

use astralis_abi::{NetDeviceInfo, NetworkDevice};

use crate::arp::{ArpPacket, ArpTable, ARP_OP_REPLY, ARP_OP_REQUEST};
use crate::dhcp::{
    self, DhcpLease, DhcpMessage, BOOTP_OP_REPLY, DHCP_CLIENT_PORT, DHCP_MSG_ACK, DHCP_MSG_NAK,
    DHCP_MSG_OFFER, DHCP_SERVER_PORT,
};
use crate::dns::{self, DNS_PORT};
use crate::error::{NetClock, NetConfig, NetError, SystemClock};
use crate::eth::{
    self, EtherType, EthernetHeader, BROADCAST_MAC, ETHERTYPE_IPV4, ETH_BUFFER_LEN,
};
use crate::http::{self, HttpProgress, HttpResponse};
use crate::icmp::{self, IcmpHeader, ICMP_TYPE_ECHO_REPLY, ICMP_TYPE_ECHO_REQUEST};
use crate::ipv4::{
    self, Ipv4Header, DEFAULT_IPV4_TTL, IPV4_BROADCAST, IPV4_UNSPECIFIED, IP_PROTO_ICMP,
    IP_PROTO_TCP, IP_PROTO_UDP,
};
use crate::tcp::{self, TcpConnection, TcpHeader, TcpState};
use crate::udp::{self, UdpHeader};

/// Default HTTP/1.1 request timeout (10 seconds).
pub const DEFAULT_HTTP_TIMEOUT_MS: u32 = 10_000;
/// Default DHCPv4 lease acquisition timeout (5 seconds).
pub const DEFAULT_DHCP_TIMEOUT_MS: u32 = 5_000;
/// Default ARP resolution timeout (2 seconds).
pub const DEFAULT_ARP_TIMEOUT_MS: u32 = 2_000;
/// Default DNS resolution timeout (3 seconds).
pub const DEFAULT_DNS_TIMEOUT_MS: u32 = 3_000;

const MAX_QUEUED_PACKETS: usize = 64;

/// Buffered incoming ICMP Echo Reply.
#[derive(Debug, Clone)]
struct QueuedIcmpReply {
    src_ip: [u8; 4],
    identifier: u16,
    sequence: u16,
    payload: Vec<u8>,
}

/// Buffered incoming UDP datagram.
#[derive(Debug, Clone)]
pub struct UdpDatagram {
    pub src_ip: [u8; 4],
    pub dst_ip: [u8; 4],
    pub src_port: u16,
    pub dst_port: u16,
    pub payload: Vec<u8>,
}

/// Buffered incoming TCP segment.
#[derive(Debug, Clone)]
struct QueuedTcpSegment {
    src_ip: [u8; 4],
    header: TcpHeader,
    payload: Vec<u8>,
}

/// Pure-Rust TCP/IPv4 + DHCPv4 + DNS + HTTP/1.1 network stack wrapping any [`NetworkDevice`].
pub struct NetStack<D: NetworkDevice, C: NetClock = SystemClock> {
    device: D,
    clock: C,
    config: Option<NetConfig>,
    arp_table: ArpTable,
    ip_ident: u16,
    icmp_seq: u16,
    ephemeral_port: u16,
    dns_tx_id: u16,
    dhcp_xid_counter: u32,
    tcp_isn_seed: u32,
    rx_icmp_replies: VecDeque<QueuedIcmpReply>,
    rx_udp: VecDeque<UdpDatagram>,
    rx_tcp: VecDeque<QueuedTcpSegment>,
}

impl<D: NetworkDevice> NetStack<D, SystemClock> {
    /// Creates a new `NetStack` wrapping `device` with the default [`SystemClock`].
    pub fn new(device: D) -> Self {
        Self::with_clock(device, SystemClock::new())
    }
}

impl<D: NetworkDevice, C: NetClock> NetStack<D, C> {
    /// Creates a new `NetStack` wrapping `device` with a custom [`NetClock`].
    pub fn with_clock(device: D, clock: C) -> Self {
        let mac = device.mac_address();
        let mac_seed = u32::from_be_bytes([mac[2], mac[3], mac[4], mac[5]]);
        Self {
            device,
            clock,
            config: None,
            arp_table: ArpTable::new(),
            ip_ident: 1,
            icmp_seq: 0,
            ephemeral_port: 49_152 + ((mac_seed as u16) % 8192),
            dns_tx_id: 0x1000 ^ (mac_seed as u16),
            dhcp_xid_counter: 0xA57A_0001 ^ mac_seed,
            tcp_isn_seed: 0x1234_5678 ^ mac_seed,
            rx_icmp_replies: VecDeque::new(),
            rx_udp: VecDeque::new(),
            rx_tcp: VecDeque::new(),
        }
    }

    /// Returns combined NIC hardware metadata + active IPv4 stack configuration.
    pub fn info(&self) -> NetDeviceInfo {
        let mut info = self.device.info();
        if let Some(cfg) = self.config {
            info.ipv4_addr = Some(cfg.ip);
            info.subnet_mask = Some(cfg.subnet_mask);
            info.gateway = cfg.gateway;
            info.dns_server = cfg.dns_server;
        }
        info
    }

    #[inline]
    pub fn device(&self) -> &D {
        &self.device
    }

    #[inline]
    pub fn device_mut(&mut self) -> &mut D {
        &mut self.device
    }

    #[inline]
    pub fn into_inner(self) -> D {
        self.device
    }

    #[inline]
    pub fn clock(&self) -> &C {
        &self.clock
    }

    #[inline]
    pub fn clock_mut(&mut self) -> &mut C {
        &mut self.clock
    }

    #[inline]
    pub fn config(&self) -> Option<NetConfig> {
        self.config
    }

    #[inline]
    pub fn arp_table(&self) -> &ArpTable {
        &self.arp_table
    }

    #[inline]
    pub fn arp_table_mut(&mut self) -> &mut ArpTable {
        &mut self.arp_table
    }

    /// Statically configures the IPv4 address, subnet mask, optional default gateway, and DNS server.
    pub fn configure_static(
        &mut self,
        ip: [u8; 4],
        subnet_mask: [u8; 4],
        gateway: Option<[u8; 4]>,
        dns_server: Option<[u8; 4]>,
    ) {
        self.config = Some(NetConfig {
            ip,
            subnet_mask,
            gateway,
            dns_server,
        });
    }

    /// Clears the active IPv4 configuration and dynamic ARP cache.
    pub fn reset_config(&mut self) {
        self.config = None;
        self.arp_table.clear();
    }

    #[inline]
    fn next_ip_id(&mut self) -> u16 {
        let id = self.ip_ident;
        self.ip_ident = self.ip_ident.wrapping_add(1);
        id
    }

    #[inline]
    fn alloc_ephemeral_port(&mut self) -> u16 {
        let port = self.ephemeral_port;
        self.ephemeral_port = if port >= 65_000 { 49_152 } else { port + 1 };
        port
    }

    #[inline]
    fn next_tcp_isn(&mut self) -> u32 {
        let now = self.clock.now_ms() as u32;
        self.tcp_isn_seed = self
            .tcp_isn_seed
            .wrapping_add(64_001)
            .wrapping_add(now.wrapping_mul(17));
        self.tcp_isn_seed
    }

    /// Polls the NIC for a single incoming Ethernet frame and dispatches ARP / IPv4 / ICMP / UDP / TCP.
    ///
    /// Automatically replies to incoming ARP Requests for our configured IP and ICMP Echo Requests.
    /// Returns `Ok(true)` if a frame was received and processed, or `Ok(false)` if RX was empty.
    pub fn poll(&mut self) -> Result<bool, NetError> {
        let mut raw = [0u8; ETH_BUFFER_LEN];
        let Some(len) = self.device.recv_frame(&mut raw)? else {
            return Ok(false);
        };
        let frame = &raw[..len];
        self.process_incoming_frame(frame)?;
        Ok(true)
    }

    fn process_incoming_frame(&mut self, frame: &[u8]) -> Result<(), NetError> {
        let Ok((eth_hdr, eth_payload)) = EthernetHeader::parse(frame) else {
            return Ok(());
        };

        let my_mac = self.device.mac_address();
        let is_broadcast = eth_hdr.dst_mac == BROADCAST_MAC;
        let is_multicast = (eth_hdr.dst_mac[0] & 0x01) != 0;
        if eth_hdr.dst_mac != my_mac && !is_broadcast && !is_multicast {
            return Ok(());
        }

        let now = self.clock.now_ms();

        match eth_hdr.ether_type() {
            EtherType::Arp => {
                let Ok(arp) = ArpPacket::parse(eth_payload) else {
                    return Ok(());
                };
                // Learn sender's IP -> MAC mapping from both ARP requests and replies.
                if arp.sender_ip != IPV4_UNSPECIFIED {
                    self.arp_table.insert(arp.sender_ip, arp.sender_mac, now);
                }
                if arp.operation == ARP_OP_REQUEST {
                    if let Some(cfg) = self.config {
                        if arp.target_ip == cfg.ip && arp.sender_mac != my_mac {
                            if let Ok(reply) = ArpPacket::build_reply_frame(
                                my_mac,
                                cfg.ip,
                                arp.sender_mac,
                                arp.sender_ip,
                            ) {
                                let _ = self.device.send_frame(&reply);
                            }
                        }
                    }
                } else if arp.operation == ARP_OP_REPLY && arp.sender_ip != IPV4_UNSPECIFIED {
                    self.arp_table.insert(arp.sender_ip, arp.sender_mac, now);
                }
            }
            EtherType::Ipv4 => {
                let Ok((ip_hdr, ip_payload)) = Ipv4Header::parse(eth_payload) else {
                    return Ok(());
                };
                if ip_hdr.is_fragmented() {
                    return Ok(());
                }

                // Opportunistically learn on-link sender MAC from valid IPv4 frames.
                if ip_hdr.src_ip != IPV4_UNSPECIFIED {
                    if let Some(cfg) = self.config {
                        if ipv4::same_subnet(cfg.ip, ip_hdr.src_ip, cfg.subnet_mask) {
                            self.arp_table.insert(ip_hdr.src_ip, eth_hdr.src_mac, now);
                        }
                    }
                }

                // Destination IP filtering (allowing DHCP broadcast/unicast before IP config).
                let dst_allowed = match self.config {
                    Some(cfg) => {
                        ip_hdr.dst_ip == cfg.ip
                            || ip_hdr.dst_ip == IPV4_BROADCAST
                            || ip_hdr.dst_ip == ipv4::subnet_broadcast(cfg.ip, cfg.subnet_mask)
                    }
                    None => {
                        // Before IPv4 is configured, accept packets aimed at our MAC or broadcast (DHCP).
                        eth_hdr.dst_mac == my_mac || is_broadcast
                    }
                };
                if !dst_allowed {
                    return Ok(());
                }

                match ip_hdr.protocol {
                    IP_PROTO_ICMP => {
                        let Ok((icmp_hdr, icmp_payload)) = IcmpHeader::parse(ip_payload) else {
                            return Ok(());
                        };
                        match icmp_hdr.msg_type {
                            ICMP_TYPE_ECHO_REQUEST => {
                                if let Some(cfg) = self.config {
                                    if ip_hdr.dst_ip == cfg.ip {
                                        let reply_icmp = icmp::build_echo_reply(
                                            icmp_hdr.identifier,
                                            icmp_hdr.sequence,
                                            icmp_payload,
                                        );
                                        let _ = self.send_ipv4_to_mac(
                                            eth_hdr.src_mac,
                                            cfg.ip,
                                            ip_hdr.src_ip,
                                            IP_PROTO_ICMP,
                                            &reply_icmp,
                                        );
                                    }
                                }
                            }
                            ICMP_TYPE_ECHO_REPLY => {
                                if self.rx_icmp_replies.len() >= MAX_QUEUED_PACKETS {
                                    self.rx_icmp_replies.pop_front();
                                }
                                self.rx_icmp_replies.push_back(QueuedIcmpReply {
                                    src_ip: ip_hdr.src_ip,
                                    identifier: icmp_hdr.identifier,
                                    sequence: icmp_hdr.sequence,
                                    payload: icmp_payload.to_vec(),
                                });
                            }
                            _ => {}
                        }
                    }
                    IP_PROTO_UDP => {
                        let Ok((udp_hdr, udp_payload)) =
                            UdpHeader::parse(ip_hdr.src_ip, ip_hdr.dst_ip, ip_payload)
                        else {
                            return Ok(());
                        };
                        if self.rx_udp.len() >= MAX_QUEUED_PACKETS {
                            self.rx_udp.pop_front();
                        }
                        self.rx_udp.push_back(UdpDatagram {
                            src_ip: ip_hdr.src_ip,
                            dst_ip: ip_hdr.dst_ip,
                            src_port: udp_hdr.src_port,
                            dst_port: udp_hdr.dst_port,
                            payload: udp_payload.to_vec(),
                        });
                    }
                    IP_PROTO_TCP => {
                        let Ok((tcp_hdr, tcp_payload)) =
                            TcpHeader::parse(ip_hdr.src_ip, ip_hdr.dst_ip, ip_payload)
                        else {
                            return Ok(());
                        };
                        if self.rx_tcp.len() >= MAX_QUEUED_PACKETS {
                            self.rx_tcp.pop_front();
                        }
                        self.rx_tcp.push_back(QueuedTcpSegment {
                            src_ip: ip_hdr.src_ip,
                            header: tcp_hdr,
                            payload: tcp_payload.to_vec(),
                        });
                    }
                    _ => {}
                }
            }
            _ => {}
        }

        Ok(())
    }

    fn send_ipv4_to_mac(
        &mut self,
        dst_mac: [u8; 6],
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        protocol: u8,
        payload: &[u8],
    ) -> Result<(), NetError> {
        let ident = self.next_ip_id();
        let ip_pkt =
            ipv4::build_packet(src_ip, dst_ip, protocol, ident, DEFAULT_IPV4_TTL, payload)?;
        let frame = eth::encode_frame(dst_mac, self.device.mac_address(), ETHERTYPE_IPV4, &ip_pkt)?;
        self.device.send_frame(&frame)?;
        Ok(())
    }

    /// Resolves the Ethernet MAC address for `target_ip` via ARP cache lookup and ARP Request/Reply.
    pub fn resolve_arp(
        &mut self,
        target_ip: [u8; 4],
        timeout_ms: u32,
    ) -> Result<[u8; 6], NetError> {
        if !self.device.link_up() {
            return Err(NetError::LinkDown);
        }
        if target_ip == IPV4_BROADCAST {
            return Ok(BROADCAST_MAC);
        }
        let cfg = self.config.ok_or(NetError::NotConfigured)?;
        if target_ip == cfg.ip {
            return Ok(self.device.mac_address());
        }

        let start = self.clock.now_ms();
        if let Some(mac) = self.arp_table.lookup(target_ip, start) {
            return Ok(mac);
        }

        let deadline = start.saturating_add(timeout_ms as u64);
        let mut last_send: Option<u64> = None;

        loop {
            let now = self.clock.now_ms();
            if let Some(mac) = self.arp_table.lookup(target_ip, now) {
                return Ok(mac);
            }
            if now >= deadline {
                return Err(NetError::ArpTimeout);
            }

            let should_send = match last_send {
                None => true,
                Some(prev) => now.saturating_sub(prev) >= 250,
            };
            if should_send {
                let req = ArpPacket::build_request_frame(
                    self.device.mac_address(),
                    cfg.ip,
                    target_ip,
                )?;
                self.device.send_frame(&req)?;
                last_send = Some(now);
            }

            if !self.poll()? {
                self.clock.wait_poll();
            }
        }
    }

    /// Resolves the next-hop MAC for an arbitrary destination IPv4 address using subnet routing.
    fn resolve_route_mac(
        &mut self,
        dst_ip: [u8; 4],
        timeout_ms: u32,
    ) -> Result<[u8; 6], NetError> {
        let cfg = self.config.ok_or(NetError::NotConfigured)?;
        if dst_ip == IPV4_BROADCAST || dst_ip == ipv4::subnet_broadcast(cfg.ip, cfg.subnet_mask) {
            return Ok(BROADCAST_MAC);
        }
        let hop_ip = ipv4::next_hop_ip(cfg.ip, cfg.subnet_mask, cfg.gateway, dst_ip);
        self.resolve_arp(hop_ip, timeout_ms)
    }

    /// Sends a UDP datagram to `(dst_ip, dst_port)` from `src_port`.
    pub fn send_udp(
        &mut self,
        src_port: u16,
        dst_ip: [u8; 4],
        dst_port: u16,
        payload: &[u8],
    ) -> Result<(), NetError> {
        let cfg = self.config.ok_or(NetError::NotConfigured)?;
        let dst_mac = self.resolve_route_mac(dst_ip, DEFAULT_ARP_TIMEOUT_MS)?;
        let udp_pkt = udp::build_datagram(cfg.ip, dst_ip, src_port, dst_port, payload)?;
        self.send_ipv4_to_mac(dst_mac, cfg.ip, dst_ip, IP_PROTO_UDP, &udp_pkt)
    }

    /// Receives a queued UDP datagram matching `dst_port` (if any).
    pub fn recv_udp(&mut self, dst_port: u16) -> Option<UdpDatagram> {
        let pos = self.rx_udp.iter().position(|d| d.dst_port == dst_port)?;
        self.rx_udp.remove(pos)
    }

    /// Executes full 4-way DHCPv4 client handshake (`DISCOVER -> OFFER -> REQUEST -> ACK`)
    /// and auto-configures IPv4 address, subnet mask, gateway, and DNS server.
    pub fn configure_dhcp(&mut self, timeout_ms: u32) -> Result<DhcpLease, NetError> {
        if !self.device.link_up() {
            return Err(NetError::LinkDown);
        }

        let mac = self.device.mac_address();
        let xid = self.dhcp_xid_counter;
        self.dhcp_xid_counter = self.dhcp_xid_counter.wrapping_add(1);

        let start = self.clock.now_ms();
        let deadline = start.saturating_add(timeout_ms as u64);

        // Drain stale DHCP replies.
        self.rx_udp.retain(|d| d.dst_port != DHCP_CLIENT_PORT);

        // Phase 1: DISCOVER -> OFFER
        let mut offered: Option<DhcpLease> = None;
        let mut last_send: Option<u64> = None;

        while offered.is_none() {
            let now = self.clock.now_ms();
            if now >= deadline {
                return Err(NetError::DhcpFailed);
            }

            if last_send.map_or(true, |prev| now.saturating_sub(prev) >= 1_000) {
                let discover = dhcp::build_discover(mac, xid);
                let udp_pkt = udp::build_datagram(
                    IPV4_UNSPECIFIED,
                    IPV4_BROADCAST,
                    DHCP_CLIENT_PORT,
                    DHCP_SERVER_PORT,
                    &discover,
                )?;
                self.send_ipv4_to_mac(
                    BROADCAST_MAC,
                    IPV4_UNSPECIFIED,
                    IPV4_BROADCAST,
                    IP_PROTO_UDP,
                    &udp_pkt,
                )?;
                last_send = Some(now);
            }

            let got_frame = self.poll()?;
            while let Some(dgram) = self.recv_udp(DHCP_CLIENT_PORT) {
                if let Ok(msg) = DhcpMessage::parse(&dgram.payload) {
                    if msg.op == BOOTP_OP_REPLY
                        && msg.xid == xid
                        && msg.chaddr == mac
                        && msg.msg_type == Some(DHCP_MSG_OFFER)
                    {
                        if let Some(lease) = msg.to_lease(dgram.src_ip) {
                            offered = Some(lease);
                            break;
                        }
                    }
                }
            }

            if offered.is_none() && !got_frame {
                self.clock.wait_poll();
            }
        }

        let offer = offered.ok_or(NetError::DhcpFailed)?;

        // Phase 2: REQUEST -> ACK
        let mut last_req_send: Option<u64> = None;
        loop {
            let now = self.clock.now_ms();
            if now >= deadline {
                return Err(NetError::DhcpFailed);
            }

            if last_req_send.map_or(true, |prev| now.saturating_sub(prev) >= 1_000) {
                let request = dhcp::build_request(mac, xid, offer.ip_addr, offer.server_ip);
                let udp_pkt = udp::build_datagram(
                    IPV4_UNSPECIFIED,
                    IPV4_BROADCAST,
                    DHCP_CLIENT_PORT,
                    DHCP_SERVER_PORT,
                    &request,
                )?;
                self.send_ipv4_to_mac(
                    BROADCAST_MAC,
                    IPV4_UNSPECIFIED,
                    IPV4_BROADCAST,
                    IP_PROTO_UDP,
                    &udp_pkt,
                )?;
                last_req_send = Some(now);
            }

            let got_frame = self.poll()?;
            while let Some(dgram) = self.recv_udp(DHCP_CLIENT_PORT) {
                if let Ok(msg) = DhcpMessage::parse(&dgram.payload) {
                    if msg.op == BOOTP_OP_REPLY && msg.xid == xid && msg.chaddr == mac {
                        if msg.msg_type == Some(DHCP_MSG_NAK) {
                            return Err(NetError::DhcpFailed);
                        }
                        if msg.msg_type == Some(DHCP_MSG_ACK) {
                            let final_lease = msg.to_lease(offer.server_ip).unwrap_or(offer);
                            self.configure_static(
                                final_lease.ip_addr,
                                final_lease.subnet_mask,
                                final_lease.gateway,
                                final_lease.dns_server,
                            );
                            return Ok(final_lease);
                        }
                    }
                }
            }

            if !got_frame {
                self.clock.wait_poll();
            }
        }
    }

    /// Sends an ICMPv4 Echo Request to `target_ip` and waits up to `timeout_ms` for a matching
    /// Echo Reply, returning the measured round-trip time in milliseconds.
    pub fn ping(&mut self, target_ip: [u8; 4], timeout_ms: u32) -> Result<u32, NetError> {
        let cfg = self.config.ok_or(NetError::NotConfigured)?;
        if !self.device.link_up() {
            return Err(NetError::LinkDown);
        }

        let dst_mac = self.resolve_route_mac(target_ip, timeout_ms)?;

        self.icmp_seq = self.icmp_seq.wrapping_add(1);
        let seq = self.icmp_seq;
        let ident = 0xA57Au16;
        let payload = b"AstralisOS-ICMP-Echo";

        // Clear any stale reply with the same sequence.
        self.rx_icmp_replies
            .retain(|r| !(r.identifier == ident && r.sequence == seq));

        let icmp_pkt = icmp::build_echo_request(ident, seq, payload);
        let start = self.clock.now_ms();
        let deadline = start.saturating_add(timeout_ms as u64);

        self.send_ipv4_to_mac(dst_mac, cfg.ip, target_ip, IP_PROTO_ICMP, &icmp_pkt)?;

        loop {
            let got_frame = self.poll()?;
            if let Some(pos) = self.rx_icmp_replies.iter().position(|r| {
                r.src_ip == target_ip
                    && r.identifier == ident
                    && r.sequence == seq
                    && r.payload.as_slice() == payload
            }) {
                self.rx_icmp_replies.remove(pos);
                let rtt = self.clock.now_ms().saturating_sub(start);
                return Ok(rtt.min(u32::MAX as u64) as u32);
            }

            if self.clock.now_ms() >= deadline {
                return Err(NetError::Timeout);
            }
            if !got_frame {
                self.clock.wait_poll();
            }
        }
    }

    /// Resolves `hostname` to an IPv4 address via the configured DNS server (RFC 1035 A-record).
    ///
    /// If `hostname` is already a dotted-decimal IPv4 literal (e.g. `"10.0.2.2"`), returns it
    /// directly without issuing any network traffic.
    pub fn dns_resolve(&mut self, hostname: &str, timeout_ms: u32) -> Result<[u8; 4], NetError> {
        if let Some(ip) = ipv4::parse_ipv4(hostname) {
            return Ok(ip);
        }

        let cfg = self.config.ok_or(NetError::NotConfigured)?;
        if !self.device.link_up() {
            return Err(NetError::LinkDown);
        }
        let dns_ip = cfg.dns_server.ok_or(NetError::DnsFailed)?;
        let dst_mac = self.resolve_route_mac(dns_ip, timeout_ms)?;

        self.dns_tx_id = self.dns_tx_id.wrapping_add(1);
        let query_id = self.dns_tx_id;
        let src_port = self.alloc_ephemeral_port();
        let query_bytes = dns::build_a_query(query_id, hostname)?;

        let start = self.clock.now_ms();
        let deadline = start.saturating_add(timeout_ms as u64);
        let mut last_send: Option<u64> = None;

        loop {
            let now = self.clock.now_ms();
            if now >= deadline {
                return Err(NetError::Timeout);
            }

            if last_send.map_or(true, |prev| now.saturating_sub(prev) >= 1_000) {
                let udp_pkt =
                    udp::build_datagram(cfg.ip, dns_ip, src_port, DNS_PORT, &query_bytes)?;
                self.send_ipv4_to_mac(dst_mac, cfg.ip, dns_ip, IP_PROTO_UDP, &udp_pkt)?;
                last_send = Some(now);
            }

            let got_frame = self.poll()?;
            while let Some(dgram) = self.recv_udp(src_port) {
                if dgram.src_port != DNS_PORT {
                    continue;
                }
                match dns::parse_response(&dgram.payload, query_id) {
                    Ok(resp) => {
                        if let Some(&first_ip) = resp.a_records.first() {
                            return Ok(first_ip);
                        }
                        return Err(NetError::DnsFailed);
                    }
                    Err(NetError::DnsFailed) => return Err(NetError::DnsFailed),
                    Err(_) => {}
                }
            }

            if !got_frame {
                self.clock.wait_poll();
            }
        }
    }

    /// Executes a complete TCP client request/response exchange over IPv4:
    /// 3-way handshake -> transmit `request` -> receive until `done_predicate(rx)` or peer FIN -> graceful FIN close.
    pub fn tcp_exchange_until<F>(
        &mut self,
        remote_ip: [u8; 4],
        remote_port: u16,
        request: &[u8],
        timeout_ms: u32,
        mut done_predicate: F,
    ) -> Result<Vec<u8>, NetError>
    where
        F: FnMut(&[u8]) -> bool,
    {
        let cfg = self.config.ok_or(NetError::NotConfigured)?;
        if !self.device.link_up() {
            return Err(NetError::LinkDown);
        }

        let dst_mac = self.resolve_route_mac(remote_ip, timeout_ms)?;
        let local_port = self.alloc_ephemeral_port();
        let isn = self.next_tcp_isn();

        let mut conn = TcpConnection::new_client(cfg.ip, local_port, remote_ip, remote_port, isn);
        let start = self.clock.now_ms();
        let deadline = start.saturating_add(timeout_ms as u64);

        // 1. Send initial SYN.
        let syn = conn.start_connect(start)?;
        self.send_ipv4_to_mac(dst_mac, cfg.ip, remote_ip, IP_PROTO_TCP, &syn)?;

        // Queue outbound request payload (transmitted automatically once Established).
        if !request.is_empty() {
            conn.queue_send(request);
        }

        let mut closing = false;
        let mut close_deadline: u64 = deadline;

        loop {
            let now = self.clock.now_ms();
            if now >= deadline {
                let _ = conn.abort().and_then(|rst| {
                    self.send_ipv4_to_mac(dst_mac, cfg.ip, remote_ip, IP_PROTO_TCP, &rst)
                });
                return Err(NetError::Timeout);
            }

            // 2. Drive retransmit timer and outgoing data segments.
            if let Some(tx_seg) = conn.poll_tx(now)? {
                self.send_ipv4_to_mac(dst_mac, cfg.ip, remote_ip, IP_PROTO_TCP, &tx_seg)?;
            }

            // 3. Poll NIC for incoming frames and process matching TCP segments.
            let got_frame = self.poll()?;
            let mut idx = 0usize;
            while idx < self.rx_tcp.len() {
                let matches_tuple = {
                    let seg = &self.rx_tcp[idx];
                    seg.src_ip == remote_ip
                        && seg.header.src_port == remote_port
                        && seg.header.dst_port == local_port
                };
                if matches_tuple {
                    let seg = self.rx_tcp.remove(idx).unwrap();
                    let seg_now = self.clock.now_ms();
                    if let Some(reply_seg) = conn.on_segment(&seg.header, &seg.payload, seg_now)? {
                        self.send_ipv4_to_mac(
                            dst_mac,
                            cfg.ip,
                            remote_ip,
                            IP_PROTO_TCP,
                            &reply_seg,
                        )?;
                    }
                    // Immediately push queued TX once handshake establishes.
                    if let Some(tx_seg) = conn.poll_tx(seg_now)? {
                        self.send_ipv4_to_mac(dst_mac, cfg.ip, remote_ip, IP_PROTO_TCP, &tx_seg)?;
                    }
                } else {
                    idx += 1;
                }
            }

            // 4. Determine completion (predicate satisfied or peer sent FIN after request flushed).
            let tx_done = !conn.has_pending_tx();
            if !closing
                && (conn.peer_closed() || (conn.is_established() && tx_done && done_predicate(conn.rx_bytes())))
            {
                closing = true;
                let close_now = self.clock.now_ms();
                close_deadline = close_now.saturating_add(150).min(deadline);
                if let Some(fin_seg) = conn.close(close_now)? {
                    self.send_ipv4_to_mac(dst_mac, cfg.ip, remote_ip, IP_PROTO_TCP, &fin_seg)?;
                }
            }

            if closing {
                if conn.is_closed()
                    || conn.state() == TcpState::FinWait2
                    || self.clock.now_ms() >= close_deadline
                {
                    break;
                }
            }

            if !got_frame {
                self.clock.wait_poll();
            }
        }

        Ok(conn.take_rx_data())
    }

    /// Executes a TCP client exchange reading until the remote peer closes (`FIN`) or timeout.
    pub fn tcp_exchange(
        &mut self,
        remote_ip: [u8; 4],
        remote_port: u16,
        request: &[u8],
        timeout_ms: u32,
    ) -> Result<Vec<u8>, NetError> {
        self.tcp_exchange_until(remote_ip, remote_port, request, timeout_ms, |_| false)
    }

    /// Performs an HTTP/1.1 `GET` request to `host_or_ip:port/path` with default timeout (10s).
    ///
    /// Supports IPv4 literals and DNS hostnames, `Content-Length`, `Transfer-Encoding: chunked`,
    /// and EOF-terminated response bodies — used directly by `astralis-updater`.
    pub fn http_get(
        &mut self,
        host_or_ip: &str,
        port: u16,
        path: &str,
    ) -> Result<HttpResponse, NetError> {
        self.http_get_with_timeout(host_or_ip, port, path, DEFAULT_HTTP_TIMEOUT_MS)
    }

    /// Performs an HTTP/1.1 `GET` request with an explicit timeout in milliseconds.
    pub fn http_get_with_timeout(
        &mut self,
        host_or_ip: &str,
        port: u16,
        path: &str,
        timeout_ms: u32,
    ) -> Result<HttpResponse, NetError> {
        let target_ip = self.dns_resolve(host_or_ip, timeout_ms.min(DEFAULT_DNS_TIMEOUT_MS))?;
        let req_bytes = http::build_get_request(host_or_ip, port, path);
        let raw_resp = self.tcp_exchange_until(
            target_ip,
            port,
            &req_bytes,
            timeout_ms,
            |buf| matches!(http::check_response_progress(buf), Ok(HttpProgress::BodyComplete)),
        )?;
        HttpResponse::parse(&raw_resp)
    }

    /// Performs an HTTP/1.1 `GET` request for a full `http://host[:port]/path` URL string.
    pub fn http_get_url(&mut self, url: &str) -> Result<HttpResponse, NetError> {
        let parsed = http::parse_http_url(url)?;
        self.http_get(&parsed.host, parsed.port, &parsed.path)
    }
}

/// Convenience helper for standalone `tcp` checks/imports if callers inspect raw TCP segments.
pub use tcp::TcpState as ConnectionState;
