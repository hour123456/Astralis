//! Common networking errors, IPv4 configuration, and monotonic clock abstraction.

use core::fmt;
use core::sync::atomic::{AtomicU64, Ordering};

use astralis_abi::HalError;

/// Unified error type for Astralis OS NIC drivers and pure-Rust TCP/IP/HTTP stack.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NetError {
    /// Underlying HAL / NIC hardware error.
    Hal(HalError),
    /// Malformed or truncated network packet/frame.
    InvalidPacket,
    /// Caller-supplied buffer is too small for the frame or payload.
    BufferTooSmall,
    /// IPv4, ICMP, UDP, or TCP checksum validation failed.
    ChecksumMismatch,
    /// Network interface link is down.
    LinkDown,
    /// Network stack has no IPv4 address configured yet.
    NotConfigured,
    /// ARP resolution failed to receive a reply before timeout.
    ArpTimeout,
    /// Network operation timed out waiting for a reply.
    Timeout,
    /// DHCPv4 lease negotiation failed or received NAK.
    DhcpFailed,
    /// DNS query failed, returned NXDOMAIN/error, or had no A records.
    DnsFailed,
    /// Remote peer refused the TCP connection (RST received during SYN).
    ConnectionRefused,
    /// Active TCP connection was reset by the remote peer.
    ConnectionReset,
    /// TCP connection closed unexpectedly before completing the transfer.
    ConnectionClosed,
    /// HTTP/1.1 response status/header parsing error.
    HttpError,
    /// Malformed URL or unsupported scheme.
    InvalidUrl,
    /// Invalid IPv4 address or hostname.
    InvalidAddress,
    /// Operation not supported.
    Unsupported,
}

impl From<HalError> for NetError {
    #[inline]
    fn from(err: HalError) -> Self {
        Self::Hal(err)
    }
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Hal(e) => write!(f, "NIC hardware error: {e}"),
            Self::InvalidPacket => write!(f, "invalid or truncated network packet"),
            Self::BufferTooSmall => write!(f, "network buffer too small"),
            Self::ChecksumMismatch => write!(f, "packet checksum mismatch"),
            Self::LinkDown => write!(f, "network link is down"),
            Self::NotConfigured => write!(f, "IPv4 stack not configured"),
            Self::ArpTimeout => write!(f, "ARP resolution timed out"),
            Self::Timeout => write!(f, "network operation timed out"),
            Self::DhcpFailed => write!(f, "DHCPv4 configuration failed"),
            Self::DnsFailed => write!(f, "DNS resolution failed"),
            Self::ConnectionRefused => write!(f, "TCP connection refused"),
            Self::ConnectionReset => write!(f, "TCP connection reset by peer"),
            Self::ConnectionClosed => write!(f, "TCP connection closed"),
            Self::HttpError => write!(f, "HTTP/1.1 protocol error"),
            Self::InvalidUrl => write!(f, "invalid HTTP URL"),
            Self::InvalidAddress => write!(f, "invalid IPv4 address or hostname"),
            Self::Unsupported => write!(f, "unsupported network operation"),
        }
    }
}

/// Active IPv4 interface configuration (assigned via DHCPv4 or static configuration).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NetConfig {
    pub ip: [u8; 4],
    pub subnet_mask: [u8; 4],
    pub gateway: Option<[u8; 4]>,
    pub dns_server: Option<[u8; 4]>,
}

impl NetConfig {
    /// Creates a new IPv4 configuration.
    pub const fn new(
        ip: [u8; 4],
        subnet_mask: [u8; 4],
        gateway: Option<[u8; 4]>,
        dns_server: Option<[u8; 4]>,
    ) -> Self {
        Self {
            ip,
            subnet_mask,
            gateway,
            dns_server,
        }
    }

    /// Standard QEMU user-mode networking (`-netdev user`) default configuration.
    pub const fn qemu_user_default() -> Self {
        Self {
            ip: [10, 0, 2, 15],
            subnet_mask: [255, 255, 255, 0],
            gateway: Some([10, 0, 2, 2]),
            dns_server: Some([10, 0, 2, 3]),
        }
    }
}

/// Monotonic millisecond clock used by ARP, ICMP, DHCP, DNS, and TCP timers.
///
/// Defaults to [`SystemClock`], which queries `kernel_arch::apic::uptime_ms()` on bare metal
/// and falls back cleanly in host unit tests. Custom virtual clocks can be plugged in for
/// zero-delay deterministic testing of timeouts and TCP retransmissions.
pub trait NetClock: Send {
    /// Returns the current monotonic time in milliseconds.
    fn now_ms(&mut self) -> u64;

    /// Brief idle yield/pause between polling iterations (~100 µs on bare metal).
    fn wait_poll(&mut self);
}

/// Default monotonic clock backed by `kernel_arch::apic` on bare metal and a safe
/// monotonic fallback counter when timers have not been calibrated yet.
#[derive(Debug)]
pub struct SystemClock {
    fallback_ticks: AtomicU64,
}

impl SystemClock {
    pub const fn new() -> Self {
        Self {
            fallback_ticks: AtomicU64::new(0),
        }
    }
}

impl Default for SystemClock {
    fn default() -> Self {
        Self::new()
    }
}

impl NetClock for SystemClock {
    fn now_ms(&mut self) -> u64 {
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        {
            let ms = kernel_arch::apic::uptime_ms();
            if ms > 0 {
                return ms;
            }
            // If APIC/HPET/TSC has not yet been calibrated, advance a bounded fallback clock.
            self.fallback_ticks.load(Ordering::Relaxed)
        }
        #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
        {
            self.fallback_ticks.load(Ordering::Relaxed)
        }
    }

    fn wait_poll(&mut self) {
        #[cfg(all(target_arch = "x86_64", target_os = "none"))]
        {
            let ms = kernel_arch::apic::uptime_ms();
            if ms > 0 {
                kernel_arch::apic::busy_wait_us(100);
            } else {
                for _ in 0..256 {
                    core::hint::spin_loop();
                }
                self.fallback_ticks.fetch_add(1, Ordering::Relaxed);
            }
        }
        #[cfg(not(all(target_arch = "x86_64", target_os = "none")))]
        {
            core::hint::spin_loop();
            self.fallback_ticks.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// Deterministic virtual clock advancing by `step_ms` on every idle poll iteration.
/// Ideal for fast, reproducible timeout and retransmission unit tests.
#[derive(Debug, Clone)]
pub struct VirtualClock {
    now_ms: u64,
    step_ms: u64,
}

impl VirtualClock {
    pub const fn new(initial_ms: u64, step_ms: u64) -> Self {
        Self {
            now_ms: initial_ms,
            step_ms: if step_ms == 0 { 1 } else { step_ms },
        }
    }

    pub const fn current_ms(&self) -> u64 {
        self.now_ms
    }

    pub fn advance(&mut self, delta_ms: u64) {
        self.now_ms = self.now_ms.saturating_add(delta_ms);
    }
}

impl NetClock for VirtualClock {
    fn now_ms(&mut self) -> u64 {
        self.now_ms
    }

    fn wait_poll(&mut self) {
        self.now_ms = self.now_ms.saturating_add(self.step_ms);
    }
}
