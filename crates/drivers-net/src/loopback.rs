//! Software [`LoopbackNetDevice`] for testing/loopback networking, plus [`NicDriver`] enum
//! and PCI auto-prober across Intel e1000/e1000e, Realtek RTL8168/8111/8125, and VMware VMXNET3.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use astralis_abi::{HalError, NetDeviceInfo, NetworkDevice};
use drivers_platform::pci::PciDevice;

use crate::e1000::{self, E1000Driver};
use crate::rtl8168::{self, Rtl8168Driver};
use crate::vmxnet3::{self, Vmxnet3Driver};

/// Default locally-administered MAC address for [`LoopbackNetDevice`].
pub const DEFAULT_LOOPBACK_MAC: [u8; 6] = [0x02, 0xA5, 0x7A, 0x11, 0x50, 0x01];

/// Optional frame responder hook for in-memory protocol simulation (DHCP/DNS/TCP/HTTP servers).
pub type FrameResponder = Box<dyn FnMut(&[u8], &mut VecDeque<Vec<u8>>) + Send>;

/// Software [`NetworkDevice`] implementation supporting direct loopback, manual queue injection,
/// and pluggable frame responders for full-stack host unit tests.
pub struct LoopbackNetDevice {
    name: String,
    mac: [u8; 6],
    link_up: bool,
    speed_mbps: u32,
    echo_loopback: bool,
    rx_queue: VecDeque<Vec<u8>>,
    tx_log: VecDeque<Vec<u8>>,
    responder: Option<FrameResponder>,
    tx_packets: u64,
    rx_packets: u64,
}

impl LoopbackNetDevice {
    /// Creates a loopback NIC where every transmitted frame immediately loops back to RX.
    pub fn new() -> Self {
        Self::with_mac(DEFAULT_LOOPBACK_MAC)
    }

    /// Creates a loopback NIC with a specific MAC address.
    pub fn with_mac(mac: [u8; 6]) -> Self {
        Self {
            name: "Astralis Loopback NIC".to_string(),
            mac,
            link_up: true,
            speed_mbps: 10_000,
            echo_loopback: true,
            rx_queue: VecDeque::new(),
            tx_log: VecDeque::new(),
            responder: None,
            tx_packets: 0,
            rx_packets: 0,
        }
    }

    /// Creates a detached software NIC with separate TX capture log and manual RX injection.
    pub fn new_detached(mac: [u8; 6]) -> Self {
        Self {
            name: "Astralis Virtual NIC".to_string(),
            mac,
            link_up: true,
            speed_mbps: 1_000,
            echo_loopback: false,
            rx_queue: VecDeque::new(),
            tx_log: VecDeque::new(),
            responder: None,
            tx_packets: 0,
            rx_packets: 0,
        }
    }

    /// Creates a virtual NIC backed by a simulated peer responder callback invoked on every `send_frame`.
    pub fn with_responder<F>(mac: [u8; 6], responder: F) -> Self
    where
        F: FnMut(&[u8], &mut VecDeque<Vec<u8>>) + Send + 'static,
    {
        Self {
            name: "Astralis Mock Peer NIC".to_string(),
            mac,
            link_up: true,
            speed_mbps: 1_000,
            echo_loopback: false,
            rx_queue: VecDeque::new(),
            tx_log: VecDeque::new(),
            responder: Some(Box::new(responder)),
            tx_packets: 0,
            rx_packets: 0,
        }
    }

    /// Sets the simulated link state (`true` = up, `false` = down).
    pub fn set_link_up(&mut self, up: bool) {
        self.link_up = up;
    }

    /// Injects a raw Ethernet frame into the receive queue.
    pub fn inject_rx_frame(&mut self, frame: Vec<u8>) {
        self.rx_queue.push_back(frame);
    }

    /// Pops the oldest transmitted frame captured when not in echo-only mode.
    pub fn pop_tx_frame(&mut self) -> Option<Vec<u8>> {
        self.tx_log.pop_front()
    }

    /// Returns the number of queued RX frames waiting to be received.
    pub fn pending_rx_count(&self) -> usize {
        self.rx_queue.len()
    }

    /// Returns the number of captured TX frames.
    pub fn captured_tx_count(&self) -> usize {
        self.tx_log.len()
    }
}

impl Default for LoopbackNetDevice {
    fn default() -> Self {
        Self::new()
    }
}

impl NetworkDevice for LoopbackNetDevice {
    fn info(&self) -> NetDeviceInfo {
        NetDeviceInfo {
            name: self.name.clone(),
            driver_name: "loopback".to_string(),
            vendor_id: 0x0000,
            device_id: 0x0000,
            mac: self.mac,
            link_up: self.link_up,
            speed_mbps: if self.link_up { self.speed_mbps } else { 0 },
            ipv4_addr: None,
            subnet_mask: None,
            gateway: None,
            dns_server: None,
            tx_packets: self.tx_packets,
            rx_packets: self.rx_packets,
        }
    }

    fn mac_address(&self) -> [u8; 6] {
        self.mac
    }

    fn link_up(&self) -> bool {
        self.link_up
    }

    fn send_frame(&mut self, frame: &[u8]) -> Result<(), HalError> {
        if !self.link_up {
            return Err(HalError::IoError);
        }
        if frame.is_empty() {
            return Err(HalError::InvalidParam);
        }
        self.tx_packets = self.tx_packets.saturating_add(1);
        if self.echo_loopback {
            self.rx_queue.push_back(frame.to_vec());
        } else {
            self.tx_log.push_back(frame.to_vec());
            if let Some(ref mut responder) = self.responder {
                responder(frame, &mut self.rx_queue);
            }
        }
        Ok(())
    }

    fn recv_frame(&mut self, buf: &mut [u8]) -> Result<Option<usize>, HalError> {
        if !self.link_up {
            return Ok(None);
        }
        let Some(front) = self.rx_queue.front() else {
            return Ok(None);
        };
        if buf.len() < front.len() {
            return Err(HalError::BufferTooSmall);
        }
        let frame = self.rx_queue.pop_front().unwrap();
        let len = frame.len();
        buf[..len].copy_from_slice(&frame);
        self.rx_packets = self.rx_packets.saturating_add(1);
        Ok(Some(len))
    }
}

/// Polymorphic NIC driver wrapper unifying all Astralis native hardware and software NICs.
pub enum NicDriver {
    E1000(E1000Driver),
    Rtl8168(Rtl8168Driver),
    Vmxnet3(Vmxnet3Driver),
    Loopback(LoopbackNetDevice),
}

impl NetworkDevice for NicDriver {
    fn info(&self) -> NetDeviceInfo {
        match self {
            Self::E1000(d) => d.info(),
            Self::Rtl8168(d) => d.info(),
            Self::Vmxnet3(d) => d.info(),
            Self::Loopback(d) => d.info(),
        }
    }

    fn mac_address(&self) -> [u8; 6] {
        match self {
            Self::E1000(d) => d.mac_address(),
            Self::Rtl8168(d) => d.mac_address(),
            Self::Vmxnet3(d) => d.mac_address(),
            Self::Loopback(d) => d.mac_address(),
        }
    }

    fn link_up(&self) -> bool {
        match self {
            Self::E1000(d) => d.link_up(),
            Self::Rtl8168(d) => d.link_up(),
            Self::Vmxnet3(d) => d.link_up(),
            Self::Loopback(d) => d.link_up(),
        }
    }

    fn send_frame(&mut self, frame: &[u8]) -> Result<(), HalError> {
        match self {
            Self::E1000(d) => d.send_frame(frame),
            Self::Rtl8168(d) => d.send_frame(frame),
            Self::Vmxnet3(d) => d.send_frame(frame),
            Self::Loopback(d) => d.send_frame(frame),
        }
    }

    fn recv_frame(&mut self, buf: &mut [u8]) -> Result<Option<usize>, HalError> {
        match self {
            Self::E1000(d) => d.recv_frame(buf),
            Self::Rtl8168(d) => d.recv_frame(buf),
            Self::Vmxnet3(d) => d.recv_frame(buf),
            Self::Loopback(d) => d.recv_frame(buf),
        }
    }
}

/// Probes all discovered PCI devices and initializes every supported native Astralis NIC
/// (Intel e1000/e1000e, Realtek RTL8168/8111/8136/8169/8125, VMware VMXNET3).
pub fn probe_pci_nics(devices: &[PciDevice]) -> Vec<NicDriver> {
    let mut found = Vec::new();
    for dev in devices {
        if e1000::is_supported_pci(dev.vendor_id, dev.device_id) {
            if let Ok(drv) = E1000Driver::probe_pci(dev) {
                found.push(NicDriver::E1000(drv));
            }
        } else if rtl8168::is_supported_pci(dev.vendor_id, dev.device_id) {
            if let Ok(drv) = Rtl8168Driver::probe_pci(dev) {
                found.push(NicDriver::Rtl8168(drv));
            }
        } else if vmxnet3::is_supported_pci(dev.vendor_id, dev.device_id) {
            if let Ok(drv) = Vmxnet3Driver::probe_pci(dev) {
                found.push(NicDriver::Vmxnet3(drv));
            }
        }
    }
    found
}
