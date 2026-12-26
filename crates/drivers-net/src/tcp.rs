//! Pure Rust RFC 793 TCP client segment codec and connection state machine.
//!
//! Supports 3-way handshake (`SYN -> SYN+ACK -> ACK`), wrap-around sequence/acknowledgment
//! tracking, peer receive window enforcement, MSS option negotiation, exponential backoff
//! retransmission, partial/duplicate segment trimming, graceful `FIN` close, and `RST` handling.

use alloc::vec::Vec;

use crate::error::NetError;
use crate::ipv4::{
    internet_checksum_add, internet_checksum_finalize, pseudo_header_checksum, IP_PROTO_TCP,
};

/// Minimum TCP header length without options (20 bytes).
pub const TCP_MIN_HEADER_LEN: usize = 20;
/// Standard Ethernet TCP Maximum Segment Size (1500 MTU - 20 IPv4 - 20 TCP).
pub const TCP_DEFAULT_MSS: u16 = 1460;
/// Default advertised receive window (32 KiB).
pub const TCP_DEFAULT_WINDOW: u16 = 32_768;
/// Initial retransmission timeout in milliseconds.
pub const TCP_INITIAL_RTO_MS: u64 = 250;
/// Maximum retransmission timeout in milliseconds.
pub const TCP_MAX_RTO_MS: u64 = 4_000;
/// Maximum retransmission attempts before timing out.
pub const TCP_MAX_RETRANSMITS: u8 = 5;

/// TCP control flag bits.
pub const TCP_FLAG_FIN: u8 = 0x01;
pub const TCP_FLAG_SYN: u8 = 0x02;
pub const TCP_FLAG_RST: u8 = 0x04;
pub const TCP_FLAG_PSH: u8 = 0x08;
pub const TCP_FLAG_ACK: u8 = 0x10;
pub const TCP_FLAG_URG: u8 = 0x20;

/// Modular 32-bit TCP sequence comparison (`a < b` in RFC 793 wrap-around arithmetic).
#[inline]
pub const fn seq_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

/// Modular 32-bit TCP sequence comparison (`a <= b`).
#[inline]
pub const fn seq_le(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) <= 0
}

/// Modular 32-bit TCP sequence comparison (`a > b`).
#[inline]
pub const fn seq_gt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}

/// Modular 32-bit TCP sequence comparison (`a >= b`).
#[inline]
pub const fn seq_ge(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) >= 0
}

/// Parsed TCP segment header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TcpHeader {
    pub src_port: u16,
    pub dst_port: u16,
    pub seq_num: u32,
    pub ack_num: u32,
    pub header_len: usize,
    pub flags: u8,
    pub window_size: u16,
    pub checksum: u16,
    pub urgent_ptr: u16,
    pub mss: Option<u16>,
}

impl TcpHeader {
    /// Parses a TCP segment from an IPv4 payload and verifies its RFC 1071 pseudo-header checksum.
    pub fn parse(
        src_ip: [u8; 4],
        dst_ip: [u8; 4],
        data: &[u8],
    ) -> Result<(Self, &[u8]), NetError> {
        if data.len() < TCP_MIN_HEADER_LEN || data.len() > u16::MAX as usize {
            return Err(NetError::InvalidPacket);
        }
        let data_offset_words = (data[12] >> 4) as usize;
        let header_len = data_offset_words * 4;
        if header_len < TCP_MIN_HEADER_LEN || header_len > data.len() {
            return Err(NetError::InvalidPacket);
        }

        // Validate TCP checksum over IPv4 pseudo-header + full TCP segment.
        let sum = pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_TCP, data.len() as u16);
        let sum = internet_checksum_add(sum, data);
        if internet_checksum_finalize(sum) != 0 {
            return Err(NetError::ChecksumMismatch);
        }

        // Parse optional MSS option (Kind = 2, Length = 4).
        let mut mss = None;
        let opts = &data[TCP_MIN_HEADER_LEN..header_len];
        let mut i = 0usize;
        while i < opts.len() {
            match opts[i] {
                0 => break, // End of Option List
                1 => i += 1, // NOP
                kind => {
                    if i + 1 >= opts.len() {
                        break;
                    }
                    let opt_len = opts[i + 1] as usize;
                    if opt_len < 2 || i + opt_len > opts.len() {
                        break;
                    }
                    if kind == 2 && opt_len == 4 {
                        mss = Some(u16::from_be_bytes([opts[i + 2], opts[i + 3]]));
                    }
                    i += opt_len;
                }
            }
        }

        let header = Self {
            src_port: u16::from_be_bytes([data[0], data[1]]),
            dst_port: u16::from_be_bytes([data[2], data[3]]),
            seq_num: u32::from_be_bytes([data[4], data[5], data[6], data[7]]),
            ack_num: u32::from_be_bytes([data[8], data[9], data[10], data[11]]),
            header_len,
            flags: data[13],
            window_size: u16::from_be_bytes([data[14], data[15]]),
            checksum: u16::from_be_bytes([data[16], data[17]]),
            urgent_ptr: u16::from_be_bytes([data[18], data[19]]),
            mss,
        };

        Ok((header, &data[header_len..]))
    }

    #[inline]
    pub const fn has_flag(&self, flag: u8) -> bool {
        (self.flags & flag) != 0
    }
}

/// Builds a complete TCP segment with optional MSS option and valid IPv4 pseudo-header checksum.
#[allow(clippy::too_many_arguments)]
pub fn build_segment(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    seq_num: u32,
    ack_num: u32,
    flags: u8,
    window_size: u16,
    mss: Option<u16>,
    payload: &[u8],
) -> Result<Vec<u8>, NetError> {
    let header_len = if mss.is_some() { 24 } else { TCP_MIN_HEADER_LEN };
    let total_len = header_len
        .checked_add(payload.len())
        .ok_or(NetError::BufferTooSmall)?;
    if total_len > u16::MAX as usize {
        return Err(NetError::BufferTooSmall);
    }

    let mut seg = Vec::with_capacity(total_len);
    seg.extend_from_slice(&src_port.to_be_bytes());
    seg.extend_from_slice(&dst_port.to_be_bytes());
    seg.extend_from_slice(&seq_num.to_be_bytes());
    seg.extend_from_slice(&ack_num.to_be_bytes());
    seg.push(((header_len / 4) as u8) << 4);
    seg.push(flags);
    seg.extend_from_slice(&window_size.to_be_bytes());
    seg.extend_from_slice(&[0, 0]); // Checksum placeholder
    seg.extend_from_slice(&[0, 0]); // Urgent pointer

    if let Some(mss_val) = mss {
        seg.push(2); // Option Kind: MSS
        seg.push(4); // Option Length: 4
        seg.extend_from_slice(&mss_val.to_be_bytes());
    }

    seg.extend_from_slice(payload);

    let sum = pseudo_header_checksum(src_ip, dst_ip, IP_PROTO_TCP, total_len as u16);
    let sum = internet_checksum_add(sum, &seg);
    let csum = internet_checksum_finalize(sum);
    seg[16..18].copy_from_slice(&csum.to_be_bytes());

    Ok(seg)
}

/// RFC 793 TCP connection lifecycle states for an active client connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TcpState {
    Closed,
    SynSent,
    Established,
    FinWait1,
    FinWait2,
    CloseWait,
    Closing,
    LastAck,
    TimeWait,
}

/// Unacknowledged in-flight segment tracked for timeout retransmission.
#[derive(Debug, Clone)]
struct InFlightSegment {
    seq_end: u32,
    segment_bytes: Vec<u8>,
    deadline_ms: u64,
}

/// Pure-Rust TCP client state machine decoupled from hardware I/O.
#[derive(Debug, Clone)]
pub struct TcpConnection {
    pub local_ip: [u8; 4],
    pub local_port: u16,
    pub remote_ip: [u8; 4],
    pub remote_port: u16,
    state: TcpState,
    /// Oldest unacknowledged sequence number (`SND.UNA`).
    snd_una: u32,
    /// Next sequence number to send (`SND.NXT`).
    snd_nxt: u32,
    /// Next expected incoming sequence number (`RCV.NXT`).
    rcv_nxt: u32,
    /// Peer's last advertised receive window (`SND.WND`).
    snd_wnd: u16,
    /// Our advertised receive window (`RCV.WND`).
    rcv_wnd: u16,
    /// Negotiated peer MSS (clamped to safe bounds `536..=1460`).
    peer_mss: u16,
    /// Pending application bytes waiting to be segmented and transmitted.
    tx_queue: Vec<u8>,
    /// Delivered in-order payload bytes received from the remote peer.
    rx_buffer: Vec<u8>,
    /// Currently in-flight segment awaiting ACK (SYN, data, or FIN).
    in_flight: Option<InFlightSegment>,
    /// Current retransmission timeout (doubles on each retransmit).
    rto_ms: u64,
    /// Retransmission attempts made for the current in-flight segment.
    retransmits: u8,
    /// Whether the remote peer has already sent FIN.
    peer_closed: bool,
}

impl TcpConnection {
    /// Creates a new client TCP connection in [`TcpState::Closed`] ready for [`Self::start_connect`].
    pub fn new_client(
        local_ip: [u8; 4],
        local_port: u16,
        remote_ip: [u8; 4],
        remote_port: u16,
        initial_seq: u32,
    ) -> Self {
        Self {
            local_ip,
            local_port,
            remote_ip,
            remote_port,
            state: TcpState::Closed,
            snd_una: initial_seq,
            snd_nxt: initial_seq,
            rcv_nxt: 0,
            snd_wnd: TCP_DEFAULT_WINDOW,
            rcv_wnd: TCP_DEFAULT_WINDOW,
            peer_mss: TCP_DEFAULT_MSS,
            tx_queue: Vec::new(),
            rx_buffer: Vec::new(),
            in_flight: None,
            rto_ms: TCP_INITIAL_RTO_MS,
            retransmits: 0,
            peer_closed: false,
        }
    }

    #[inline]
    pub const fn state(&self) -> TcpState {
        self.state
    }

    #[inline]
    pub const fn is_established(&self) -> bool {
        matches!(self.state, TcpState::Established | TcpState::CloseWait)
    }

    #[inline]
    pub const fn is_closed(&self) -> bool {
        matches!(self.state, TcpState::Closed | TcpState::TimeWait)
    }

    #[inline]
    pub const fn peer_closed(&self) -> bool {
        self.peer_closed
    }

    #[inline]
    pub const fn snd_una(&self) -> u32 {
        self.snd_una
    }

    #[inline]
    pub const fn snd_nxt(&self) -> u32 {
        self.snd_nxt
    }

    #[inline]
    pub const fn rcv_nxt(&self) -> u32 {
        self.rcv_nxt
    }

    #[inline]
    pub const fn snd_wnd(&self) -> u16 {
        self.snd_wnd
    }

    #[inline]
    pub const fn peer_mss(&self) -> u16 {
        self.peer_mss
    }

    #[inline]
    pub fn rx_len(&self) -> usize {
        self.rx_buffer.len()
    }

    #[inline]
    pub fn rx_bytes(&self) -> &[u8] {
        &self.rx_buffer
    }

    #[inline]
    pub fn has_pending_tx(&self) -> bool {
        !self.tx_queue.is_empty() || self.in_flight.is_some()
    }

    /// Takes all received in-order bytes accumulated so far.
    pub fn take_rx_data(&mut self) -> Vec<u8> {
        let mut out = Vec::new();
        core::mem::swap(&mut out, &mut self.rx_buffer);
        self.rcv_wnd = TCP_DEFAULT_WINDOW;
        out
    }

    /// Initiates the TCP 3-way handshake by transitioning to `SynSent` and returning the `SYN` segment.
    pub fn start_connect(&mut self, now_ms: u64) -> Result<Vec<u8>, NetError> {
        if self.state != TcpState::Closed {
            return Err(NetError::Unsupported);
        }
        let seg = build_segment(
            self.local_ip,
            self.remote_ip,
            self.local_port,
            self.remote_port,
            self.snd_nxt,
            0,
            TCP_FLAG_SYN,
            self.rcv_wnd,
            Some(TCP_DEFAULT_MSS),
            &[],
        )?;
        self.snd_nxt = self.snd_nxt.wrapping_add(1);
        self.state = TcpState::SynSent;
        self.rto_ms = TCP_INITIAL_RTO_MS;
        self.retransmits = 0;
        self.in_flight = Some(InFlightSegment {
            seq_end: self.snd_nxt,
            segment_bytes: seg.clone(),
            deadline_ms: now_ms.saturating_add(self.rto_ms),
        });
        Ok(seg)
    }

    /// Enqueues application payload bytes to be sent once the connection is established.
    pub fn queue_send(&mut self, data: &[u8]) {
        self.tx_queue.extend_from_slice(data);
    }

    /// Processes an incoming TCP segment matching this 4-tuple.
    ///
    /// Returns an optional immediate response segment (such as the handshake `ACK`, data `ACK`,
    /// or `FIN` acknowledgment).
    pub fn on_segment(
        &mut self,
        header: &TcpHeader,
        payload: &[u8],
        now_ms: u64,
    ) -> Result<Option<Vec<u8>>, NetError> {
        if header.src_port != self.remote_port || header.dst_port != self.local_port {
            return Ok(None);
        }

        // Immediate RST handling per RFC 793.
        if header.has_flag(TCP_FLAG_RST) {
            let was_syn_sent = self.state == TcpState::SynSent;
            self.state = TcpState::Closed;
            self.in_flight = None;
            return if was_syn_sent {
                Err(NetError::ConnectionRefused)
            } else {
                Err(NetError::ConnectionReset)
            };
        }

        // 1. Handshake phase (`SynSent`)
        if self.state == TcpState::SynSent {
            if header.has_flag(TCP_FLAG_SYN) && header.has_flag(TCP_FLAG_ACK) {
                if header.ack_num != self.snd_nxt {
                    // Stale/wrong ACK: ignore (or RST in full stack).
                    return Ok(None);
                }
                self.snd_una = header.ack_num;
                self.rcv_nxt = header.seq_num.wrapping_add(1);
                self.snd_wnd = header.window_size;
                if let Some(mss) = header.mss {
                    self.peer_mss = mss.clamp(536, TCP_DEFAULT_MSS);
                }
                self.in_flight = None;
                self.rto_ms = TCP_INITIAL_RTO_MS;
                self.retransmits = 0;
                self.state = TcpState::Established;

                // Emit final 3-way handshake ACK.
                let ack = build_segment(
                    self.local_ip,
                    self.remote_ip,
                    self.local_port,
                    self.remote_port,
                    self.snd_nxt,
                    self.rcv_nxt,
                    TCP_FLAG_ACK,
                    self.rcv_wnd,
                    None,
                    &[],
                )?;
                return Ok(Some(ack));
            }
            return Ok(None);
        }

        if self.state == TcpState::Closed {
            return Ok(None);
        }

        // 2. Process ACK in synchronized states.
        if header.has_flag(TCP_FLAG_ACK) {
            self.snd_wnd = header.window_size;
            if seq_gt(header.ack_num, self.snd_una) && seq_le(header.ack_num, self.snd_nxt) {
                self.snd_una = header.ack_num;
                if let Some(ref flight) = self.in_flight {
                    if seq_ge(self.snd_una, flight.seq_end) {
                        self.in_flight = None;
                        self.rto_ms = TCP_INITIAL_RTO_MS;
                        self.retransmits = 0;
                    }
                }
                // Advance active-close states when our FIN gets acknowledged.
                if self.snd_una == self.snd_nxt {
                    match self.state {
                        TcpState::FinWait1 => self.state = TcpState::FinWait2,
                        TcpState::Closing => self.state = TcpState::TimeWait,
                        TcpState::LastAck => self.state = TcpState::Closed,
                        _ => {}
                    }
                }
            }
        }

        let mut need_ack = false;

        // 3. Process incoming payload bytes (trimming any already-received overlap).
        if !payload.is_empty() {
            let seg_start = header.seq_num;
            let seg_end = seg_start.wrapping_add(payload.len() as u32);
            if seq_le(seg_start, self.rcv_nxt) && seq_gt(seg_end, self.rcv_nxt) {
                let overlap = self.rcv_nxt.wrapping_sub(seg_start) as usize;
                let fresh = &payload[overlap..];
                self.rx_buffer.extend_from_slice(fresh);
                self.rcv_nxt = self.rcv_nxt.wrapping_add(fresh.len() as u32);
                need_ack = true;
            } else if seq_le(seg_end, self.rcv_nxt) {
                // Pure duplicate segment: acknowledge current rcv_nxt so peer stops retransmitting.
                need_ack = true;
            } else {
                // Out-of-order future segment: send duplicate ACK for current rcv_nxt.
                need_ack = true;
            }
        }

        // 4. Process FIN when its sequence number aligns with rcv_nxt.
        if header.has_flag(TCP_FLAG_FIN) {
            let fin_seq = header.seq_num.wrapping_add(payload.len() as u32);
            if fin_seq == self.rcv_nxt {
                self.rcv_nxt = self.rcv_nxt.wrapping_add(1);
                self.peer_closed = true;
                need_ack = true;
                self.state = match self.state {
                    TcpState::Established => TcpState::CloseWait,
                    TcpState::FinWait1 => {
                        if self.snd_una == self.snd_nxt {
                            TcpState::TimeWait
                        } else {
                            TcpState::Closing
                        }
                    }
                    TcpState::FinWait2 => TcpState::TimeWait,
                    other => other,
                };
            }
        }

        let _ = now_ms;
        if need_ack && self.state != TcpState::Closed {
            let ack = build_segment(
                self.local_ip,
                self.remote_ip,
                self.local_port,
                self.remote_port,
                self.snd_nxt,
                self.rcv_nxt,
                TCP_FLAG_ACK,
                self.rcv_wnd,
                None,
                &[],
            )?;
            return Ok(Some(ack));
        }

        Ok(None)
    }

    /// Drives retransmission timers and transmits the next queued application segment if allowed
    /// by the peer's advertised window and MSS.
    pub fn poll_tx(&mut self, now_ms: u64) -> Result<Option<Vec<u8>>, NetError> {
        // 1. Check in-flight retransmission timer.
        if let Some(ref mut flight) = self.in_flight {
            if now_ms >= flight.deadline_ms {
                if self.retransmits >= TCP_MAX_RETRANSMITS {
                    self.state = TcpState::Closed;
                    self.in_flight = None;
                    return Err(NetError::Timeout);
                }
                self.retransmits += 1;
                self.rto_ms = (self.rto_ms.saturating_mul(2)).min(TCP_MAX_RTO_MS);
                flight.deadline_ms = now_ms.saturating_add(self.rto_ms);
                return Ok(Some(flight.segment_bytes.clone()));
            }
            return Ok(None);
        }

        // 2. Transmit next chunk from `tx_queue` when in Established or CloseWait.
        if matches!(self.state, TcpState::Established | TcpState::CloseWait)
            && !self.tx_queue.is_empty()
        {
            let max_chunk = (self.peer_mss as usize)
                .min(self.snd_wnd.max(1) as usize)
                .min(self.tx_queue.len());
            let chunk: Vec<u8> = self.tx_queue.drain(..max_chunk).collect();
            let seg = build_segment(
                self.local_ip,
                self.remote_ip,
                self.local_port,
                self.remote_port,
                self.snd_nxt,
                self.rcv_nxt,
                TCP_FLAG_ACK | TCP_FLAG_PSH,
                self.rcv_wnd,
                None,
                &chunk,
            )?;
            self.snd_nxt = self.snd_nxt.wrapping_add(chunk.len() as u32);
            self.rto_ms = TCP_INITIAL_RTO_MS;
            self.retransmits = 0;
            self.in_flight = Some(InFlightSegment {
                seq_end: self.snd_nxt,
                segment_bytes: seg.clone(),
                deadline_ms: now_ms.saturating_add(self.rto_ms),
            });
            return Ok(Some(seg));
        }

        Ok(None)
    }

    /// Initiates a graceful half/full TCP close by sending `FIN | ACK`.
    pub fn close(&mut self, now_ms: u64) -> Result<Option<Vec<u8>>, NetError> {
        let next_state = match self.state {
            TcpState::Established => TcpState::FinWait1,
            TcpState::CloseWait => TcpState::LastAck,
            _ => return Ok(None),
        };
        let seg = build_segment(
            self.local_ip,
            self.remote_ip,
            self.local_port,
            self.remote_port,
            self.snd_nxt,
            self.rcv_nxt,
            TCP_FLAG_FIN | TCP_FLAG_ACK,
            self.rcv_wnd,
            None,
            &[],
        )?;
        self.snd_nxt = self.snd_nxt.wrapping_add(1);
        self.state = next_state;
        self.rto_ms = TCP_INITIAL_RTO_MS;
        self.retransmits = 0;
        self.in_flight = Some(InFlightSegment {
            seq_end: self.snd_nxt,
            segment_bytes: seg.clone(),
            deadline_ms: now_ms.saturating_add(self.rto_ms),
        });
        Ok(Some(seg))
    }

    /// Emits a `RST` segment and immediately transitions to `Closed`.
    pub fn abort(&mut self) -> Result<Vec<u8>, NetError> {
        self.state = TcpState::Closed;
        self.in_flight = None;
        build_segment(
            self.local_ip,
            self.remote_ip,
            self.local_port,
            self.remote_port,
            self.snd_nxt,
            self.rcv_nxt,
            TCP_FLAG_RST | TCP_FLAG_ACK,
            0,
            None,
            &[],
        )
    }
}
