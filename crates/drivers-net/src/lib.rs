//! Native NIC drivers (Intel e1000/e1000e, Realtek RTL8168/8111/8136/8169/8125, VMware VMXNET3)
//! and pure Rust Ethernet/ARP/IPv4/ICMP/UDP/DHCP/DNS/TCP/HTTP/1.1 network stack for Astralis OS.
//!
//! Zero external dependencies, `#![cfg_attr(not(test), no_std)]` with `extern crate alloc;`.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod arp;
pub mod dhcp;
pub mod dns;
pub mod e1000;
pub mod error;
pub mod eth;
pub mod http;
pub mod icmp;
pub mod ipv4;
pub mod loopback;
pub mod rtl8168;
pub mod stack;
pub mod tcp;
pub mod udp;
pub mod vmxnet3;

pub use arp::{ArpEntry, ArpPacket, ArpTable};
pub use astralis_abi::{HalError, NetDeviceInfo, NetworkDevice};
pub use dhcp::DhcpLease;
pub use dns::{DnsRecord, DnsResponse};
pub use e1000::E1000Driver;
pub use error::{NetClock, NetConfig, NetError, SystemClock, VirtualClock};
pub use eth::{EtherType, EthernetHeader, BROADCAST_MAC, ETH_MTU};
pub use http::{parse_http_url, HttpResponse, ParsedHttpUrl};
pub use ipv4::{format_ipv4, internet_checksum, parse_ipv4, Ipv4Header};
pub use loopback::{probe_pci_nics, LoopbackNetDevice, NicDriver, DEFAULT_LOOPBACK_MAC};
pub use rtl8168::Rtl8168Driver;
pub use stack::{
    NetStack, UdpDatagram, DEFAULT_ARP_TIMEOUT_MS, DEFAULT_DHCP_TIMEOUT_MS,
    DEFAULT_DNS_TIMEOUT_MS, DEFAULT_HTTP_TIMEOUT_MS,
};
pub use tcp::{TcpConnection, TcpHeader, TcpState};
pub use udp::UdpHeader;
pub use vmxnet3::Vmxnet3Driver;

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::collections::VecDeque;
    use alloc::format;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::ptr::{read_volatile, write_volatile};

    /// Helper providing 4 KiB-aligned simulated DMA memory and MMIO register pages for driver tests.
    struct AlignedArena {
        _backing: Vec<u8>,
        base: *mut u8,
        len: usize,
    }

    impl AlignedArena {
        fn new(size: usize) -> Self {
            let align = 4096usize;
            let mut backing = vec![0u8; size + align];
            let raw = backing.as_mut_ptr() as usize;
            let aligned = (raw + align - 1) & !(align - 1);
            Self {
                _backing: backing,
                base: aligned as *mut u8,
                len: size,
            }
        }

        fn addr(&self) -> u64 {
            self.base as u64
        }

        fn write_u32(&self, off: usize, val: u32) {
            assert!(off + 4 <= self.len);
            unsafe { write_volatile(self.base.add(off) as *mut u32, val) };
        }

        fn read_u32(&self, off: usize) -> u32 {
            assert!(off + 4 <= self.len);
            unsafe { read_volatile(self.base.add(off) as *const u32) }
        }

        fn write_u8(&self, off: usize, val: u8) {
            assert!(off < self.len);
            unsafe { write_volatile(self.base.add(off), val) };
        }

        fn read_u8(&self, off: usize) -> u8 {
            assert!(off < self.len);
            unsafe { read_volatile(self.base.add(off)) }
        }

        fn read_u16(&self, off: usize) -> u16 {
            assert!(off + 2 <= self.len);
            unsafe { read_volatile(self.base.add(off) as *const u16) }
        }
    }

    // ========================================================================
    // 1. Hardware NIC Driver Tests (Intel e1000/e1000e, Realtek RTL8168, VMXNET3)
    // ========================================================================

    #[test]
    fn e1000_pci_ids_link_speed_and_dma_ring_tx_rx() {
        // Verify all required Intel e1000/e1000e PCI IDs.
        for &dev_id in &[
            0x100Eu16, 0x10D3, 0x10EA, 0x10F5, 0x1502, 0x153A, 0x15B7, 0x15B8,
        ] {
            assert!(e1000::is_supported_pci(0x8086, dev_id));
            assert!(!e1000::model_name(dev_id).is_empty());
        }
        assert!(!e1000::is_supported_pci(0x10EC, 0x8168));
        assert!(!e1000::is_e1000e_variant(0x100E));
        assert!(e1000::is_e1000e_variant(0x10D3));
        assert!(e1000::is_e1000e_variant(0x15B8));

        // Link speed decoding from STATUS register.
        assert_eq!(e1000::decode_link_status(0x00), (false, 0));
        assert_eq!(e1000::decode_link_status(e1000::STATUS_LU | (0 << 6)), (true, 10));
        assert_eq!(e1000::decode_link_status(e1000::STATUS_LU | (1 << 6)), (true, 100));
        assert_eq!(e1000::decode_link_status(e1000::STATUS_LU | (2 << 6)), (true, 1000));

        // Simulated e1000 BAR0 MMIO (32 KiB) + DMA RAM (256 KiB).
        let mmio = AlignedArena::new(0x8000);
        let dma = AlignedArena::new(256 * 1024);

        // Seed RAL0/RAH0 with a QEMU-like MAC and set STATUS = Link Up @ 1000 Mbps Full Duplex.
        let expected_mac = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
        mmio.write_u32(
            e1000::REG_RAL0 as usize,
            u32::from_le_bytes([0x52, 0x54, 0x00, 0x12]),
        );
        mmio.write_u32(
            e1000::REG_RAH0 as usize,
            u32::from_le_bytes([0x34, 0x56, 0, 0]) | e1000::RAH_AV,
        );
        mmio.write_u32(
            e1000::REG_STATUS as usize,
            e1000::STATUS_FD | e1000::STATUS_LU | (2 << 6),
        );

        let rx_desc_pa = 0x0000u64;
        let tx_desc_pa = 0x1000u64;
        let rx_bufs_pa = 0x2000u64;
        let tx_bufs_pa = 0x1_2000u64;

        let mut drv = unsafe {
            E1000Driver::init_with_regions(
                mmio.addr(),
                dma.addr(),
                0x8086,
                0x100E,
                rx_desc_pa,
                tx_desc_pa,
                rx_bufs_pa,
                tx_bufs_pa,
                false,
            )
            .expect("e1000 init should succeed")
        };

        assert_eq!(drv.mac_address(), expected_mac);
        assert!(drv.link_up());
        let info = drv.info();
        assert_eq!(info.driver_name, "e1000");
        assert_eq!(info.speed_mbps, 1000);
        assert_ne!(mmio.read_u32(e1000::REG_CTRL as usize) & e1000::CTRL_SLU, 0);
        assert_ne!(mmio.read_u32(e1000::REG_RCTL as usize) & e1000::RCTL_EN, 0);
        assert_ne!(mmio.read_u32(e1000::REG_TCTL as usize) & e1000::TCTL_EN, 0);
        assert_eq!(mmio.read_u32(e1000::REG_RDT as usize), 31);
        assert_eq!(mmio.read_u32(e1000::REG_TDT as usize), 0);

        // Send a frame and verify descriptor 0 + TX DMA buffer + TDT doorbell.
        let frame = eth::encode_frame(BROADCAST_MAC, expected_mac, eth::ETHERTYPE_ARP, &[0xAB; 28])
            .unwrap();
        drv.send_frame(&frame).unwrap();
        assert_eq!(mmio.read_u32(e1000::REG_TDT as usize), 1);
        let tx_desc0 = unsafe { read_volatile((dma.addr() + tx_desc_pa) as *const e1000::E1000TxDesc) };
        assert_eq!(tx_desc0.addr, tx_bufs_pa);
        assert_eq!(tx_desc0.length as usize, frame.len());
        assert_eq!(tx_desc0.cmd, e1000::TCMD_EOP | e1000::TCMD_IFCS | e1000::TCMD_RS);
        assert_eq!(tx_desc0.status, 0);

        // Simulate hardware delivering a frame into RX descriptor 0.
        let rx_payload = b"HELLO_E1000_DMA_FRAME_1234567890";
        unsafe {
            let rx_buf0 = (dma.addr() + rx_bufs_pa) as *mut u8;
            core::ptr::copy_nonoverlapping(rx_payload.as_ptr(), rx_buf0, rx_payload.len());
            write_volatile(
                (dma.addr() + rx_desc_pa) as *mut e1000::E1000RxDesc,
                e1000::E1000RxDesc {
                    addr: rx_bufs_pa,
                    length: rx_payload.len() as u16,
                    checksum: 0,
                    status: e1000::RSTA_DD | e1000::RSTA_EOP,
                    errors: 0,
                    special: 0,
                },
            );
        }

        let mut out = [0u8; 128];
        let got = drv.recv_frame(&mut out).unwrap().expect("RX frame expected");
        assert_eq!(&out[..got], rx_payload);
        assert_eq!(mmio.read_u32(e1000::REG_RDT as usize), 0); // Recycled descriptor 0
        assert_eq!(drv.recv_frame(&mut out).unwrap(), None); // Slot 1 empty
        assert_eq!(drv.info().tx_packets, 1);
        assert_eq!(drv.info().rx_packets, 1);
    }

    #[test]
    fn rtl8168_pci_ids_phystatus_and_dma_ring_tx_rx() {
        for &dev_id in &[0x8168u16, 0x8136, 0x8169, 0x8125] {
            assert!(rtl8168::is_supported_pci(0x10EC, dev_id));
        }
        assert_eq!(rtl8168::decode_phystatus(0x8168, 0x00), (false, 0));
        assert_eq!(
            rtl8168::decode_phystatus(0x8168, rtl8168::PHYSTAT_LINK_STS | rtl8168::PHYSTAT_100M),
            (true, 100)
        );
        assert_eq!(
            rtl8168::decode_phystatus(0x8168, rtl8168::PHYSTAT_LINK_STS | rtl8168::PHYSTAT_1000M),
            (true, 1000)
        );
        assert_eq!(
            rtl8168::decode_phystatus(
                0x8125,
                rtl8168::PHYSTAT_LINK_STS | rtl8168::PHYSTAT_2500M_8125
            ),
            (true, 2500)
        );

        let mmio = AlignedArena::new(4096);
        let dma = AlignedArena::new(256 * 1024);

        let expected_mac = [0xD4, 0x3D, 0x7E, 0xAA, 0xBB, 0xCC];
        for (i, &b) in expected_mac.iter().enumerate() {
            mmio.write_u8(rtl8168::REG_IDR0 as usize + i, b);
        }
        mmio.write_u8(
            rtl8168::REG_PHYSTATUS as usize,
            rtl8168::PHYSTAT_LINK_STS | rtl8168::PHYSTAT_FULL_DUP | rtl8168::PHYSTAT_1000M,
        );

        let rx_desc_pa = 0x0000u64;
        let tx_desc_pa = 0x1000u64;
        let rx_bufs_pa = 0x2000u64;
        let tx_bufs_pa = 0x1_2000u64;

        // Pre-clear CMD so reset poll completes immediately on simulated memory.
        mmio.write_u8(rtl8168::REG_CMD as usize, 0);
        // Note: writing CMD_RESET (0x10) into plain RAM would stay set unless cleared.
        // Verify RTL8168 register & descriptor setup with a mock reset behavior:
        // Since plain RAM retains written bits, let's test the driver's real behavior via
        // decode/layout plus verify CMD timeout cleanly when hardware does not clear RST.
        let err = unsafe {
            Rtl8168Driver::init_with_regions(
                mmio.addr(),
                dma.addr(),
                0x10EC,
                0x8168,
                rx_desc_pa,
                tx_desc_pa,
                rx_bufs_pa,
                tx_bufs_pa,
                false,
            )
        };
        // Plain static RAM does not auto-clear CMD_RESET bit, so hardware timeout guard fires cleanly!
        assert!(matches!(err, Err(HalError::Timeout)));
        assert_eq!(mmio.read_u8(rtl8168::REG_CMD as usize), rtl8168::CMD_RESET);
        assert_eq!(mmio.read_u16(rtl8168::REG_IMR_16 as usize), 0);

        // Now verify post-reset ring initialization, MAC read, TX doorbell, and RX FCS strip.
        let mut drv = unsafe {
            Rtl8168Driver::init_for_test_post_reset(
                mmio.addr(),
                dma.addr(),
                0x10EC,
                0x8168,
                rx_desc_pa,
                tx_desc_pa,
                rx_bufs_pa,
                tx_bufs_pa,
            )
        };
        assert_eq!(drv.mac_address(), expected_mac);
        assert!(drv.link_up());
        assert_eq!(drv.info().speed_mbps, 1000);
        assert_eq!(
            mmio.read_u8(rtl8168::REG_CMD as usize),
            rtl8168::CMD_RE | rtl8168::CMD_TE
        );
        // Verify last RX & TX descriptors carry DESC_EOR.
        let last_rx = unsafe {
            read_volatile(
                (dma.addr() + rx_desc_pa)
                    .wrapping_add((31 * core::mem::size_of::<rtl8168::RtlDesc>()) as u64)
                    as *const rtl8168::RtlDesc,
            )
        };
        assert_ne!(last_rx.opts1 & rtl8168::DESC_EOR, 0);
        assert_ne!(last_rx.opts1 & rtl8168::DESC_OWN, 0);

        // TX frame programs TX desc 0 with OWN|FS|LS and rings TPPOLL.NPQ.
        let tx_frame = eth::encode_frame(BROADCAST_MAC, expected_mac, eth::ETHERTYPE_ARP, &[0x33; 28]).unwrap();
        drv.send_frame(&tx_frame).unwrap();
        assert_eq!(mmio.read_u8(rtl8168::REG_TPPOLL as usize), rtl8168::TPPOLL_NPQ);
        let tx_desc0 = unsafe { read_volatile((dma.addr() + tx_desc_pa) as *const rtl8168::RtlDesc) };
        assert_ne!(tx_desc0.opts1 & rtl8168::DESC_OWN, 0);
        assert_ne!(tx_desc0.opts1 & rtl8168::DESC_FS, 0);
        assert_ne!(tx_desc0.opts1 & rtl8168::DESC_LS, 0);
        assert_eq!((tx_desc0.opts1 & rtl8168::DESC_LEN_MASK) as usize, tx_frame.len());

        // Simulate hardware delivering a frame + 4-byte Ethernet FCS into RX descriptor 0.
        let rx_payload = b"REALTEK_RTL8168_RX_PACKET_OK!";
        unsafe {
            let rx_buf0 = (dma.addr() + rx_bufs_pa) as *mut u8;
            core::ptr::copy_nonoverlapping(rx_payload.as_ptr(), rx_buf0, rx_payload.len());
            core::ptr::write_bytes(rx_buf0.add(rx_payload.len()), 0xCC, 4); // Trailing FCS
            write_volatile(
                (dma.addr() + rx_desc_pa) as *mut rtl8168::RtlDesc,
                rtl8168::RtlDesc {
                    opts1: (rx_payload.len() + 4) as u32, // OWN = 0 -> host owns
                    opts2: 0,
                    addr_lo: rx_bufs_pa as u32,
                    addr_hi: (rx_bufs_pa >> 32) as u32,
                },
            );
        }
        let mut rx_out = [0u8; 128];
        let rx_len = drv.recv_frame(&mut rx_out).unwrap().expect("RTL8168 RX expected");
        assert_eq!(&rx_out[..rx_len], rx_payload);
        // Descriptor 0 must be re-armed back to NIC ownership (DESC_OWN = 1).
        let rx_rearmed = unsafe { read_volatile((dma.addr() + rx_desc_pa) as *const rtl8168::RtlDesc) };
        assert_ne!(rx_rearmed.opts1 & rtl8168::DESC_OWN, 0);
        assert_eq!(drv.info().tx_packets, 1);
        assert_eq!(drv.info().rx_packets, 1);
    }

    #[test]
    fn vmxnet3_pci_id_link_decode_and_ring_tx_rx() {
        assert!(vmxnet3::is_supported_pci(0x15AD, 0x07B0));
        assert!(!vmxnet3::is_supported_pci(0x15AD, 0x0405)); // SVGA II is GPU, not NIC
        assert_eq!(vmxnet3::decode_link_word(0), (false, 0));
        assert_eq!(vmxnet3::decode_link_word((10_000 << 16) | 1), (true, 10_000));

        // Simulated BAR0 (PT), BAR1 (VD), and DMA RAM.
        let pt = AlignedArena::new(4096);
        let vd = AlignedArena::new(4096);
        let dma = AlignedArena::new(256 * 1024);

        // Seed VRRS = 1, UVRS = 1 so Rev 1 / UPT 1 handshake succeeds.
        vd.write_u32(vmxnet3::VD_REG_VRRS as usize, 1);
        vd.write_u32(vmxnet3::VD_REG_UVRS as usize, 1);
        vd.write_u32(vmxnet3::VD_REG_CMD as usize, 0);

        let shared_pa = 0x0000u64;
        let tx_rings_pa = 0x1000u64;
        let rx_rings_pa = 0x2000u64;
        let tx_bufs_pa = 0x3000u64;
        let rx_bufs_pa = 0x1_3000u64;

        // On static RAM, writing CMD_ACTIVATE_DEV (0xCAFE0000) to VD_REG_CMD leaves non-zero status,
        // so init_with_regions correctly detects non-zero activation status after populating DriverShared.
        let res = unsafe {
            Vmxnet3Driver::init_with_regions(
                pt.addr(),
                vd.addr(),
                dma.addr(),
                shared_pa,
                tx_rings_pa,
                rx_rings_pa,
                tx_bufs_pa,
                rx_bufs_pa,
                false,
            )
        };
        assert!(matches!(res, Err(HalError::IoError)));

        // Verify DriverShared magic, queueDescPA, and DSAL/DSAH were programmed accurately!
        let shared = unsafe {
            read_volatile((dma.addr() + shared_pa) as *const vmxnet3::Vmxnet3DriverShared)
        };
        assert_eq!(shared.magic, vmxnet3::VMXNET3_REV1_MAGIC);
        assert_eq!(shared.dev_read.misc.mtu, 1500);
        assert_eq!(shared.dev_read.misc.num_tx_queues, 1);
        assert_eq!(shared.dev_read.misc.num_rx_queues, 1);
        assert_eq!(shared.dev_read.misc.queue_desc_len, 512);
        assert_eq!(vd.read_u32(vmxnet3::VD_REG_DSAL as usize), shared_pa as u32);
        assert_eq!(vd.read_u32(vmxnet3::VD_REG_VRRS as usize), 1);
        assert_eq!(vd.read_u32(vmxnet3::VD_REG_UVRS as usize), 1);

        // Now verify active VMXNET3 TX ring doorbell, generation bit, and RX completion ring.
        let vm_mac = [0x00, 0x0C, 0x29, 0x11, 0x22, 0x33];
        let mut drv = unsafe {
            Vmxnet3Driver::init_for_test_active(
                pt.addr(),
                vd.addr(),
                dma.addr(),
                vm_mac,
                shared_pa,
                tx_rings_pa,
                rx_rings_pa,
                tx_bufs_pa,
                rx_bufs_pa,
            )
        };
        assert_eq!(drv.mac_address(), vm_mac);
        assert_eq!(pt.read_u32(vmxnet3::PT_REG_RXPROD as usize), 31);

        let tx_frame = eth::encode_frame(BROADCAST_MAC, vm_mac, eth::ETHERTYPE_IPV4, &[0x55; 46]).unwrap();
        drv.send_frame(&tx_frame).unwrap();
        assert_eq!(pt.read_u32(vmxnet3::PT_REG_TXPROD as usize), 1);
        let txd0 = unsafe { read_volatile((dma.addr() + tx_rings_pa) as *const vmxnet3::Vmxnet3TxDesc) };
        assert_eq!(txd0.addr, tx_bufs_pa);
        assert_eq!((txd0.dword2 & 0x3FFF) as usize, tx_frame.len());
        assert_eq!((txd0.dword2 >> 14) & 1, vmxnet3::VMXNET3_INIT_GEN);
        assert_ne!(txd0.dword3 & (1 << 12), 0); // EOP
        assert_ne!(txd0.dword3 & (1 << 13), 0); // CQ

        // Simulate hypervisor writing RX packet to buf 0 and completion entry 0 (gen = 1).
        let rx_payload = b"VMWARE_VMXNET3_10GBE_RX_OK";
        unsafe {
            let rx_buf0 = (dma.addr() + rx_bufs_pa) as *mut u8;
            core::ptr::copy_nonoverlapping(rx_payload.as_ptr(), rx_buf0, rx_payload.len());
            write_volatile(
                (dma.addr() + rx_rings_pa + 0x400) as *mut vmxnet3::Vmxnet3RxCompDesc,
                vmxnet3::Vmxnet3RxCompDesc {
                    dword0: 0 | (1 << 14) | (1 << 15), // rxd_idx = 0, EOP | SOP
                    dword1: 0,
                    dword2: rx_payload.len() as u32,
                    dword3: vmxnet3::VMXNET3_INIT_GEN << 31,
                },
            );
        }
        let mut rx_out = [0u8; 128];
        let rx_len = drv.recv_frame(&mut rx_out).unwrap().expect("VMXNET3 RX expected");
        assert_eq!(&rx_out[..rx_len], rx_payload);
        // Refilled sentinel slot 31 -> RXPROD wrapped cleanly to 0!
        assert_eq!(pt.read_u32(vmxnet3::PT_REG_RXPROD as usize), 0);
        assert_eq!(drv.recv_frame(&mut rx_out).unwrap(), None);
        assert_eq!(drv.info().tx_packets, 1);
        assert_eq!(drv.info().rx_packets, 1);
    }

    // ========================================================================
    // 2. IPv4 / UDP / TCP Checksum & Layer-2/3 Codec Verification
    // ========================================================================

    #[test]
    fn rfc1071_ipv4_udp_tcp_checksums_and_tamper_detection() {
        // Official RFC 1071 Section 3 example: 00 01 f2 03 f4 f5 f6 f7 -> sum = 0xddf2, ~sum = 0x220d.
        let rfc_vec = [0x00u8, 0x01, 0xf2, 0x03, 0xf4, 0xf5, 0xf6, 0xf7];
        assert_eq!(ipv4::internet_checksum(&rfc_vec), 0x220D);

        // IPv4 header checksum roundtrip + single-bit corruption rejection.
        let src = [10, 0, 2, 15];
        let dst = [10, 0, 2, 2];
        let mut ip_pkt = ipv4::build_packet(src, dst, ipv4::IP_PROTO_UDP, 0x1234, 64, b"hello").unwrap();
        let (hdr, payload) = Ipv4Header::parse(&ip_pkt).unwrap();
        assert_eq!(hdr.src_ip, src);
        assert_eq!(hdr.dst_ip, dst);
        assert_eq!(payload, b"hello");

        ip_pkt[8] ^= 0x01; // Flip 1 bit in TTL
        assert_eq!(Ipv4Header::parse(&ip_pkt), Err(NetError::ChecksumMismatch));

        // UDP pseudo-header checksum with odd-length payload + corruption rejection.
        let mut udp_pkt = udp::build_datagram(src, dst, 50000, 53, b"odd-len!1").unwrap();
        let (uhdr, upayload) = UdpHeader::parse(src, dst, &udp_pkt).unwrap();
        assert_eq!(uhdr.src_port, 50000);
        assert_eq!(uhdr.dst_port, 53);
        assert_eq!(upayload, b"odd-len!1");
        assert_ne!(uhdr.checksum, 0);

        udp_pkt[9] ^= 0x80;
        assert_eq!(
            UdpHeader::parse(src, dst, &udp_pkt),
            Err(NetError::ChecksumMismatch)
        );

        // TCP pseudo-header checksum with SYN + MSS option + corruption rejection.
        let mut tcp_seg = tcp::build_segment(
            src,
            dst,
            51234,
            80,
            0xAABB_CCDD,
            0,
            tcp::TCP_FLAG_SYN,
            32768,
            Some(1460),
            b"",
        )
        .unwrap();
        let (thdr, tpayload) = TcpHeader::parse(src, dst, &tcp_seg).unwrap();
        assert_eq!(thdr.src_port, 51234);
        assert_eq!(thdr.dst_port, 80);
        assert_eq!(thdr.seq_num, 0xAABB_CCDD);
        assert_eq!(thdr.mss, Some(1460));
        assert!(tpayload.is_empty());

        tcp_seg[5] ^= 0x01;
        assert_eq!(
            TcpHeader::parse(src, dst, &tcp_seg),
            Err(NetError::ChecksumMismatch)
        );

        // IPv4 parser & subnet routing checks.
        assert_eq!(ipv4::parse_ipv4("10.0.2.15"), Some([10, 0, 2, 15]));
        assert_eq!(ipv4::parse_ipv4("0.0.0.0"), Some([0, 0, 0, 0]));
        assert_eq!(ipv4::parse_ipv4("256.0.0.1"), None);
        assert_eq!(ipv4::parse_ipv4("updates.astralis.os"), None);
        assert_eq!(
            ipv4::next_hop_ip([10, 0, 2, 15], [255, 255, 255, 0], Some([10, 0, 2, 2]), [10, 0, 2, 99]),
            [10, 0, 2, 99]
        );
        assert_eq!(
            ipv4::next_hop_ip([10, 0, 2, 15], [255, 255, 255, 0], Some([10, 0, 2, 2]), [1, 1, 1, 1]),
            [10, 0, 2, 2]
        );
    }

    // ========================================================================
    // 3. ARP Resolution & Automatic ARP Responder Test
    // ========================================================================

    #[test]
    fn arp_resolution_cache_and_auto_reply() {
        let client_mac = [0x02, 0xAA, 0xBB, 0xCC, 0xDD, 0x01];
        let gw_mac = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];
        let client_ip = [10, 0, 2, 15];
        let gw_ip = [10, 0, 2, 2];

        let nic = LoopbackNetDevice::with_responder(client_mac, move |frame, rx| {
            if let Ok((eh, ep)) = EthernetHeader::parse(frame) {
                if eh.ether_type() == EtherType::Arp {
                    if let Ok(req) = ArpPacket::parse(ep) {
                        if req.operation == arp::ARP_OP_REQUEST && req.target_ip == gw_ip {
                            let reply = ArpPacket::build_reply_frame(
                                gw_mac,
                                gw_ip,
                                req.sender_mac,
                                req.sender_ip,
                            )
                            .unwrap();
                            rx.push_back(reply);
                        }
                    }
                }
            }
        });

        let mut stack = NetStack::with_clock(nic, VirtualClock::new(100, 5));
        stack.configure_static(client_ip, [255, 255, 255, 0], Some(gw_ip), Some([10, 0, 2, 3]));

        // Resolve gateway MAC via ARP Request -> Reply.
        let resolved = stack.resolve_arp(gw_ip, 500).expect("ARP should resolve");
        assert_eq!(resolved, gw_mac);
        assert_eq!(stack.arp_table().lookup(gw_ip, 100), Some(gw_mac));

        // Second lookup hits ARP cache without transmitting another frame.
        let tx_before = stack.device().info().tx_packets;
        assert_eq!(stack.resolve_arp(gw_ip, 500).unwrap(), gw_mac);
        assert_eq!(stack.device().info().tx_packets, tx_before);

        // Unreachable IP times out with ArpTimeout.
        assert_eq!(stack.resolve_arp([10, 0, 2, 99], 300), Err(NetError::ArpTimeout));

        // Verify automatic ARP reply when peer asks who has `client_ip`.
        let peer_mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
        let peer_ip = [10, 0, 2, 50];
        let incoming_req = ArpPacket::build_request_frame(peer_mac, peer_ip, client_ip).unwrap();
        stack.device_mut().inject_rx_frame(incoming_req);
        while stack.device_mut().pop_tx_frame().is_some() {}
        assert!(stack.poll().unwrap());

        let reply_frame = stack
            .device_mut()
            .pop_tx_frame()
            .expect("stack must auto-reply to ARP request");
        let (eh, ep) = EthernetHeader::parse(&reply_frame).unwrap();
        assert_eq!(eh.dst_mac, peer_mac);
        assert_eq!(eh.src_mac, client_mac);
        let arp_reply = ArpPacket::parse(ep).unwrap();
        assert_eq!(arp_reply.operation, arp::ARP_OP_REPLY);
        assert_eq!(arp_reply.sender_mac, client_mac);
        assert_eq!(arp_reply.sender_ip, client_ip);
    }

    // ========================================================================
    // 4. ICMP Ping Roundtrip (Loopback + Simulated Gateway)
    // ========================================================================

    #[test]
    fn icmp_ping_roundtrip_loopback_and_mock_gateway() {
        // A. Pure LoopbackNetDevice self-ping!
        let mut lo_stack = NetStack::with_clock(LoopbackNetDevice::new(), VirtualClock::new(1000, 1));
        lo_stack.configure_static([127, 0, 0, 1], [255, 0, 0, 0], None, None);
        let self_rtt = lo_stack.ping([127, 0, 0, 1], 200).expect("self-ping should succeed");
        assert!(self_rtt <= 10);

        // B. Ping mock QEMU gateway 10.0.2.2 with ARP + ICMP Echo Reply.
        let client_mac = [0x52, 0x54, 0x00, 0xAB, 0xCD, 0xEF];
        let gw_mac = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];
        let gw_ip = [10, 0, 2, 2];

        let nic = LoopbackNetDevice::with_responder(client_mac, move |frame, rx| {
            let Ok((eh, ep)) = EthernetHeader::parse(frame) else {
                return;
            };
            match eh.ether_type() {
                EtherType::Arp => {
                    if let Ok(req) = ArpPacket::parse(ep) {
                        if req.operation == arp::ARP_OP_REQUEST && req.target_ip == gw_ip {
                            rx.push_back(
                                ArpPacket::build_reply_frame(gw_mac, gw_ip, req.sender_mac, req.sender_ip)
                                    .unwrap(),
                            );
                        }
                    }
                }
                EtherType::Ipv4 => {
                    if let Ok((ip, ip_pay)) = Ipv4Header::parse(ep) {
                        if ip.dst_ip == gw_ip && ip.protocol == ipv4::IP_PROTO_ICMP {
                            if let Ok((ih, icmp_pay)) = icmp::IcmpHeader::parse(ip_pay) {
                                if ih.msg_type == icmp::ICMP_TYPE_ECHO_REQUEST {
                                    let pong = icmp::build_echo_reply(ih.identifier, ih.sequence, icmp_pay);
                                    let reply_ip = ipv4::build_packet(
                                        gw_ip,
                                        ip.src_ip,
                                        ipv4::IP_PROTO_ICMP,
                                        42,
                                        64,
                                        &pong,
                                    )
                                    .unwrap();
                                    rx.push_back(
                                        eth::encode_frame(eh.src_mac, gw_mac, eth::ETHERTYPE_IPV4, &reply_ip)
                                            .unwrap(),
                                    );
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        });

        let mut stack = NetStack::with_clock(nic, VirtualClock::new(0, 2));
        stack.configure_static([10, 0, 2, 15], [255, 255, 255, 0], Some(gw_ip), Some([10, 0, 2, 3]));
        let rtt = stack.ping(gw_ip, 500).expect("gateway ping should succeed");
        assert!(rtt < 500);

        // Unreachable host (using cached gateway MAC) times out cleanly.
        assert_eq!(stack.ping([8, 8, 8, 8], 50), Err(NetError::Timeout));
    }

    // ========================================================================
    // 5. Full DHCPv4 4-Way Handshake (DISCOVER -> OFFER -> REQUEST -> ACK)
    // ========================================================================

    #[test]
    fn dhcp_full_4way_handshake_and_nak_handling() {
        let client_mac = [0x52, 0x54, 0x00, 0x01, 0x02, 0x03];
        let server_mac = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];
        let offered_lease = DhcpLease {
            ip_addr: [10, 0, 2, 15],
            subnet_mask: [255, 255, 255, 0],
            gateway: Some([10, 0, 2, 2]),
            dns_server: Some([10, 0, 2, 3]),
            server_ip: [10, 0, 2, 2],
            lease_time_secs: 86_400,
        };

        let mut seen_discover = false;
        let mut seen_request = false;
        let nic = LoopbackNetDevice::with_responder(client_mac, move |frame, rx| {
            let Ok((_, ep)) = EthernetHeader::parse(frame) else {
                return;
            };
            let Ok((ip, ip_pay)) = Ipv4Header::parse(ep) else {
                return;
            };
            if ip.protocol != ipv4::IP_PROTO_UDP {
                return;
            }
            let Ok((uh, upay)) = UdpHeader::parse(ip.src_ip, ip.dst_ip, ip_pay) else {
                return;
            };
            if uh.dst_port != dhcp::DHCP_SERVER_PORT {
                return;
            }
            let Ok(msg) = dhcp::DhcpMessage::parse(upay) else {
                return;
            };

            let reply_type = match msg.msg_type {
                Some(dhcp::DHCP_MSG_DISCOVER) => {
                    seen_discover = true;
                    dhcp::DHCP_MSG_OFFER
                }
                Some(dhcp::DHCP_MSG_REQUEST) => {
                    assert!(seen_discover, "DHCP REQUEST must follow DISCOVER");
                    assert_eq!(msg.requested_ip, Some([10, 0, 2, 15]));
                    assert_eq!(msg.server_id, Some([10, 0, 2, 2]));
                    seen_request = true;
                    dhcp::DHCP_MSG_ACK
                }
                _ => return,
            };

            let _ = seen_request;
            let dhcp_reply = dhcp::build_server_reply(reply_type, msg.chaddr, msg.xid, &offered_lease);
            let udp_reply = udp::build_datagram(
                offered_lease.server_ip,
                ipv4::IPV4_BROADCAST,
                dhcp::DHCP_SERVER_PORT,
                dhcp::DHCP_CLIENT_PORT,
                &dhcp_reply,
            )
            .unwrap();
            let ip_reply = ipv4::build_packet(
                offered_lease.server_ip,
                ipv4::IPV4_BROADCAST,
                ipv4::IP_PROTO_UDP,
                1,
                64,
                &udp_reply,
            )
            .unwrap();
            let eth_reply =
                eth::encode_frame(BROADCAST_MAC, server_mac, eth::ETHERTYPE_IPV4, &ip_reply).unwrap();
            rx.push_back(eth_reply);
        });

        let mut stack = NetStack::with_clock(nic, VirtualClock::new(0, 10));
        let lease = stack
            .configure_dhcp(2000)
            .expect("DHCP 4-way handshake should succeed");
        assert_eq!(lease, offered_lease);

        let info = stack.info();
        assert_eq!(info.ipv4_addr, Some([10, 0, 2, 15]));
        assert_eq!(info.subnet_mask, Some([255, 255, 255, 0]));
        assert_eq!(info.gateway, Some([10, 0, 2, 2]));
        assert_eq!(info.dns_server, Some([10, 0, 2, 3]));

        // Verify DHCP NAK aborts configuration cleanly with DhcpFailed.
        let nak_nic = LoopbackNetDevice::with_responder(client_mac, move |frame, rx| {
            let Ok((_, ep)) = EthernetHeader::parse(frame) else {
                return;
            };
            let Ok((ip, ip_pay)) = Ipv4Header::parse(ep) else {
                return;
            };
            let Ok((uh, upay)) = UdpHeader::parse(ip.src_ip, ip.dst_ip, ip_pay) else {
                return;
            };
            if uh.dst_port != dhcp::DHCP_SERVER_PORT {
                return;
            }
            let Ok(msg) = dhcp::DhcpMessage::parse(upay) else {
                return;
            };
            let reply_type = match msg.msg_type {
                Some(dhcp::DHCP_MSG_DISCOVER) => dhcp::DHCP_MSG_OFFER,
                Some(dhcp::DHCP_MSG_REQUEST) => dhcp::DHCP_MSG_NAK,
                _ => return,
            };
            let dhcp_reply = dhcp::build_server_reply(reply_type, msg.chaddr, msg.xid, &offered_lease);
            let udp_reply = udp::build_datagram(
                offered_lease.server_ip,
                ipv4::IPV4_BROADCAST,
                dhcp::DHCP_SERVER_PORT,
                dhcp::DHCP_CLIENT_PORT,
                &dhcp_reply,
            )
            .unwrap();
            let ip_reply = ipv4::build_packet(
                offered_lease.server_ip,
                ipv4::IPV4_BROADCAST,
                ipv4::IP_PROTO_UDP,
                2,
                64,
                &udp_reply,
            )
            .unwrap();
            rx.push_back(
                eth::encode_frame(BROADCAST_MAC, server_mac, eth::ETHERTYPE_IPV4, &ip_reply).unwrap(),
            );
        });
        let mut nak_stack = NetStack::with_clock(nak_nic, VirtualClock::new(0, 10));
        assert_eq!(nak_stack.configure_dhcp(2000), Err(NetError::DhcpFailed));
        assert!(nak_stack.config().is_none());
    }

    // ========================================================================
    // 6. DNS A-Record Parsing, Compression & End-to-End Resolution
    // ========================================================================

    #[test]
    fn dns_a_record_parsing_compression_and_resolution() {
        // Test compressed & uncompressed DNS responses directly.
        let pkt_comp =
            dns::build_a_response(0x4242, "updates.astralis.os", [93, 184, 216, 34], 300, true)
                .unwrap();
        let parsed = dns::parse_response(&pkt_comp, 0x4242).unwrap();
        assert_eq!(parsed.a_records, vec![[93, 184, 216, 34]]);
        assert_eq!(parsed.answers[0].name, "updates.astralis.os");
        assert_eq!(parsed.answers[0].ttl, 300);

        let pkt_uncomp =
            dns::build_a_response(0x1337, "cdn.astralis.os", [10, 0, 2, 2], 60, false).unwrap();
        let parsed2 = dns::parse_response(&pkt_uncomp, 0x1337).unwrap();
        assert_eq!(parsed2.a_records, vec![[10, 0, 2, 2]]);

        // Malicious self-referential compression pointer loop must return Err(InvalidPacket), never hang!
        let bad_loop = [0xC0u8, 0x00];
        assert_eq!(
            dns::decode_domain_name(&bad_loop, 0),
            Err(NetError::InvalidPacket)
        );

        // End-to-end NetStack::dns_resolve over mock UDP/53 DNS server.
        let client_mac = [0x02, 0x10, 0x20, 0x30, 0x40, 0x50];
        let dns_mac = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x03];
        let dns_ip = [10, 0, 2, 3];

        let nic = LoopbackNetDevice::with_responder(client_mac, move |frame, rx| {
            let Ok((eh, ep)) = EthernetHeader::parse(frame) else {
                return;
            };
            match eh.ether_type() {
                EtherType::Arp => {
                    if let Ok(req) = ArpPacket::parse(ep) {
                        if req.operation == arp::ARP_OP_REQUEST && req.target_ip == dns_ip {
                            rx.push_back(
                                ArpPacket::build_reply_frame(dns_mac, dns_ip, req.sender_mac, req.sender_ip)
                                    .unwrap(),
                            );
                        }
                    }
                }
                EtherType::Ipv4 => {
                    if let Ok((ip, ip_pay)) = Ipv4Header::parse(ep) {
                        if ip.dst_ip == dns_ip && ip.protocol == ipv4::IP_PROTO_UDP {
                            if let Ok((uh, upay)) = UdpHeader::parse(ip.src_ip, ip.dst_ip, ip_pay) {
                                if uh.dst_port == dns::DNS_PORT && upay.len() >= 12 {
                                    let qid = u16::from_be_bytes([upay[0], upay[1]]);
                                    if let Ok((qname, _)) = dns::decode_domain_name(upay, 12) {
                                        let ans = if qname == "updates.astralis.os" {
                                            dns::build_a_response(qid, &qname, [10, 0, 2, 2], 120, true)
                                                .unwrap()
                                        } else {
                                            // NXDOMAIN (RCODE = 3)
                                            let mut nx = upay.to_vec();
                                            nx[2] = 0x81;
                                            nx[3] = 0x83;
                                            nx
                                        };
                                        let urep = udp::build_datagram(
                                            dns_ip,
                                            ip.src_ip,
                                            dns::DNS_PORT,
                                            uh.src_port,
                                            &ans,
                                        )
                                        .unwrap();
                                        let irep = ipv4::build_packet(
                                            dns_ip,
                                            ip.src_ip,
                                            ipv4::IP_PROTO_UDP,
                                            5,
                                            64,
                                            &urep,
                                        )
                                        .unwrap();
                                        rx.push_back(
                                            eth::encode_frame(
                                                eh.src_mac,
                                                dns_mac,
                                                eth::ETHERTYPE_IPV4,
                                                &irep,
                                            )
                                            .unwrap(),
                                        );
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        });

        let mut stack = NetStack::with_clock(nic, VirtualClock::new(0, 5));
        stack.configure_static([10, 0, 2, 15], [255, 255, 255, 0], Some([10, 0, 2, 2]), Some(dns_ip));

        // Literal IPv4 resolves without network roundtrip.
        assert_eq!(stack.dns_resolve("192.168.1.50", 500).unwrap(), [192, 168, 1, 50]);
        // Hostname resolves via mock DNS A-record query.
        assert_eq!(
            stack.dns_resolve("updates.astralis.os", 1000).unwrap(),
            [10, 0, 2, 2]
        );
        // Unknown host returns DnsFailed (NXDOMAIN).
        assert_eq!(
            stack.dns_resolve("nonexistent.invalid", 1000),
            Err(NetError::DnsFailed)
        );
    }

    // ========================================================================
    // 7. TCP State Machine (Handshake, Wraparound, Retransmit, Window, RST)
    // ========================================================================

    #[test]
    fn tcp_state_machine_wraparound_retransmit_window_and_rst() {
        let local = [10, 0, 2, 15];
        let remote = [10, 0, 2, 2];

        // Start near u32::MAX to test modular sequence number wrap-around!
        let isn = u32::MAX - 5;
        let mut conn = TcpConnection::new_client(local, 50000, remote, 8080, isn);
        let syn_raw = conn.start_connect(0).unwrap();
        assert_eq!(conn.state(), TcpState::SynSent);
        let (syn_hdr, _) = TcpHeader::parse(local, remote, &syn_raw).unwrap();
        assert!(syn_hdr.has_flag(tcp::TCP_FLAG_SYN));
        assert_eq!(syn_hdr.mss, Some(tcp::TCP_DEFAULT_MSS));

        // Simulate dropped SYN -> retransmission fires after initial RTO (250ms).
        assert!(conn.poll_tx(100).unwrap().is_none());
        let retx = conn.poll_tx(300).unwrap().expect("SYN should retransmit");
        assert_eq!(retx, syn_raw);

        // Peer responds with SYN|ACK advertising a tight 8-byte receive window and MSS=536.
        let server_isn = 0xFFFF_FFFCu32;
        let syn_ack_raw = tcp::build_segment(
            remote,
            local,
            8080,
            50000,
            server_isn,
            isn.wrapping_add(1),
            tcp::TCP_FLAG_SYN | tcp::TCP_FLAG_ACK,
            8,
            Some(536),
            &[],
        )
        .unwrap();
        let (sa_hdr, sa_pay) = TcpHeader::parse(remote, local, &syn_ack_raw).unwrap();
        let ack_raw = conn.on_segment(&sa_hdr, sa_pay, 310).unwrap().expect("ACK expected");
        assert_eq!(conn.state(), TcpState::Established);
        assert_eq!(conn.peer_mss(), 536);
        let (ack_hdr, _) = TcpHeader::parse(local, remote, &ack_raw).unwrap();
        assert_eq!(ack_hdr.ack_num, server_isn.wrapping_add(1));

        // Queue 12 bytes -> peer window of 8 bytes forces first segment to be 8 bytes!
        conn.queue_send(b"0123456789AB");
        let seg1_raw = conn.poll_tx(320).unwrap().expect("first TX chunk expected");
        let (seg1_hdr, seg1_pay) = TcpHeader::parse(local, remote, &seg1_raw).unwrap();
        assert_eq!(seg1_pay, b"01234567");
        assert_eq!(seg1_hdr.seq_num, isn.wrapping_add(1));

        // Peer ACKs first 8 bytes and opens window to 4096, plus sends overlapping payload across u32 wrap!
        let sdata1 = tcp::build_segment(
            remote,
            local,
            8080,
            50000,
            server_isn.wrapping_add(1),
            isn.wrapping_add(9),
            tcp::TCP_FLAG_ACK | tcp::TCP_FLAG_PSH,
            4096,
            None,
            b"ABCDEF",
        )
        .unwrap();
        let (h1, p1) = TcpHeader::parse(remote, local, &sdata1).unwrap();
        assert!(conn.on_segment(&h1, p1, 330).unwrap().is_some());

        // Partially overlapping segment (repeats "DEF", adds "GHI") -> must trim overlap cleanly!
        let sdata2 = tcp::build_segment(
            remote,
            local,
            8080,
            50000,
            server_isn.wrapping_add(4),
            isn.wrapping_add(9),
            tcp::TCP_FLAG_ACK | tcp::TCP_FLAG_PSH | tcp::TCP_FLAG_FIN,
            4096,
            None,
            b"DEFGHI",
        )
        .unwrap();
        let (h2, p2) = TcpHeader::parse(remote, local, &sdata2).unwrap();
        assert!(conn.on_segment(&h2, p2, 340).unwrap().is_some());
        assert_eq!(conn.take_rx_data(), b"ABCDEFGHI");
        assert!(conn.peer_closed());
        assert_eq!(conn.state(), TcpState::CloseWait);

        // Remaining 4 TX bytes ("89AB") transmit cleanly.
        let seg2_raw = conn.poll_tx(350).unwrap().expect("second TX chunk expected");
        let (_, seg2_pay) = TcpHeader::parse(local, remote, &seg2_raw).unwrap();
        assert_eq!(seg2_pay, b"89AB");

        // Incoming RST returns ConnectionReset and transitions to Closed.
        let rst_raw = tcp::build_segment(
            remote,
            local,
            8080,
            50000,
            conn.rcv_nxt(),
            conn.snd_nxt(),
            tcp::TCP_FLAG_RST,
            0,
            None,
            &[],
        )
        .unwrap();
        let (rh, rp) = TcpHeader::parse(remote, local, &rst_raw).unwrap();
        assert_eq!(conn.on_segment(&rh, rp, 360), Err(NetError::ConnectionReset));
        assert_eq!(conn.state(), TcpState::Closed);
    }

    // ========================================================================
    // 8. End-to-End Mock Server (ARP + DNS + Stateful TCP + HTTP/1.1 GET)
    // ========================================================================

    /// Stateful in-memory mock HTTP/1.1 + DNS + ARP server for full-stack E2E tests.
    fn make_mock_http_stack(
        client_mac: [u8; 6],
        server_ip: [u8; 4],
        dns_ip: [u8; 4],
        server_response: Vec<u8>,
        send_fin_after_body: bool,
        chunk_size: usize,
    ) -> NetStack<LoopbackNetDevice, VirtualClock> {
        let server_mac = [0x52, 0x55, 0x0A, 0x00, 0x02, 0x02];
        let mut srv_seq = 0x5000_0000u32;
        let mut req_buf = Vec::<u8>::new();
        let mut responded = false;

        let nic = LoopbackNetDevice::with_responder(client_mac, move |frame, rx| {
            let Ok((eh, ep)) = EthernetHeader::parse(frame) else {
                return;
            };
            match eh.ether_type() {
                EtherType::Arp => {
                    if let Ok(req) = ArpPacket::parse(ep) {
                        if req.operation == arp::ARP_OP_REQUEST
                            && (req.target_ip == server_ip || req.target_ip == dns_ip)
                        {
                            rx.push_back(
                                ArpPacket::build_reply_frame(
                                    server_mac,
                                    req.target_ip,
                                    req.sender_mac,
                                    req.sender_ip,
                                )
                                .unwrap(),
                            );
                        }
                    }
                }
                EtherType::Ipv4 => {
                    let Ok((ip, ip_pay)) = Ipv4Header::parse(ep) else {
                        return;
                    };
                    if ip.protocol == ipv4::IP_PROTO_UDP && ip.dst_ip == dns_ip {
                        if let Ok((uh, upay)) = UdpHeader::parse(ip.src_ip, ip.dst_ip, ip_pay) {
                            if uh.dst_port == dns::DNS_PORT && upay.len() >= 12 {
                                let qid = u16::from_be_bytes([upay[0], upay[1]]);
                                if let Ok((qname, _)) = dns::decode_domain_name(upay, 12) {
                                    let ans =
                                        dns::build_a_response(qid, &qname, server_ip, 300, true)
                                            .unwrap();
                                    let urep = udp::build_datagram(
                                        dns_ip,
                                        ip.src_ip,
                                        dns::DNS_PORT,
                                        uh.src_port,
                                        &ans,
                                    )
                                    .unwrap();
                                    let irep = ipv4::build_packet(
                                        dns_ip,
                                        ip.src_ip,
                                        ipv4::IP_PROTO_UDP,
                                        1,
                                        64,
                                        &urep,
                                    )
                                    .unwrap();
                                    rx.push_back(
                                        eth::encode_frame(
                                            eh.src_mac,
                                            server_mac,
                                            eth::ETHERTYPE_IPV4,
                                            &irep,
                                        )
                                        .unwrap(),
                                    );
                                }
                            }
                        }
                    } else if ip.protocol == ipv4::IP_PROTO_TCP && ip.dst_ip == server_ip {
                        let Ok((th, tpay)) = TcpHeader::parse(ip.src_ip, ip.dst_ip, ip_pay) else {
                            return;
                        };
                        let send_tcp = |rx: &mut VecDeque<Vec<u8>>,
                                        seq: u32,
                                        ack: u32,
                                        flags: u8,
                                        payload: &[u8]| {
                            let seg = tcp::build_segment(
                                server_ip,
                                ip.src_ip,
                                th.dst_port,
                                th.src_port,
                                seq,
                                ack,
                                flags,
                                32768,
                                if (flags & tcp::TCP_FLAG_SYN) != 0 {
                                    Some(1460)
                                } else {
                                    None
                                },
                                payload,
                            )
                            .unwrap();
                            let ip_out = ipv4::build_packet(
                                server_ip,
                                ip.src_ip,
                                ipv4::IP_PROTO_TCP,
                                7,
                                64,
                                &seg,
                            )
                            .unwrap();
                            rx.push_back(
                                eth::encode_frame(
                                    eh.src_mac,
                                    server_mac,
                                    eth::ETHERTYPE_IPV4,
                                    &ip_out,
                                )
                                .unwrap(),
                            );
                        };

                        if th.has_flag(tcp::TCP_FLAG_SYN) && !th.has_flag(tcp::TCP_FLAG_ACK) {
                            srv_seq = 0x5000_0000;
                            let srv_ack = th.seq_num.wrapping_add(1);
                            req_buf.clear();
                            responded = false;
                            send_tcp(
                                rx,
                                srv_seq,
                                srv_ack,
                                tcp::TCP_FLAG_SYN | tcp::TCP_FLAG_ACK,
                                &[],
                            );
                            srv_seq = srv_seq.wrapping_add(1);
                        } else if th.has_flag(tcp::TCP_FLAG_FIN) {
                            let srv_ack = th.seq_num.wrapping_add(tpay.len() as u32).wrapping_add(1);
                            send_tcp(rx, srv_seq, srv_ack, tcp::TCP_FLAG_ACK, &[]);
                        } else if !tpay.is_empty() {
                            req_buf.extend_from_slice(tpay);
                            let srv_ack = th.seq_num.wrapping_add(tpay.len() as u32);
                            // Acknowledge request bytes.
                            send_tcp(rx, srv_seq, srv_ack, tcp::TCP_FLAG_ACK, &[]);
                            if !responded && req_buf.windows(4).any(|w| w == b"\r\n\r\n") {
                                responded = true;
                                let step = chunk_size.max(1);
                                let total = server_response.len();
                                let mut off = 0usize;
                                while off < total {
                                    let end = (off + step).min(total);
                                    let is_last = end == total;
                                    let mut flags = tcp::TCP_FLAG_ACK | tcp::TCP_FLAG_PSH;
                                    if is_last && send_fin_after_body {
                                        flags |= tcp::TCP_FLAG_FIN;
                                    }
                                    send_tcp(rx, srv_seq, srv_ack, flags, &server_response[off..end]);
                                    srv_seq = srv_seq.wrapping_add((end - off) as u32);
                                    if is_last && send_fin_after_body {
                                        srv_seq = srv_seq.wrapping_add(1);
                                    }
                                    off = end;
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        });

        let mut stack = NetStack::with_clock(nic, VirtualClock::new(0, 2));
        stack.configure_static(
            [10, 0, 2, 15],
            [255, 255, 255, 0],
            Some(server_ip),
            Some(dns_ip),
        );
        stack
    }

    #[test]
    fn http_get_content_length_with_dns_and_multi_segment_payload() {
        let json_body = format!(
            "{{\"version\":\"1.1.0\",\"channel\":\"stable\",\"padding\":\"{}\"}}",
            "A".repeat(3200) // > 2 * MSS to test multi-segment TCP reassembly!
        );
        let raw_http = format!(
            "HTTP/1.1 200 OK\r\n\
             Content-Type: application/json\r\n\
             Content-Length: {}\r\n\
             Server: AstralisUpdateServer\r\n\r\n\
             {}",
            json_body.len(),
            json_body
        )
        .into_bytes();

        // Notice `send_fin_after_body = false`: client must finish purely via Content-Length!
        let mut stack = make_mock_http_stack(
            [0x52, 0x54, 0x00, 0xAA, 0xBB, 0x01],
            [10, 0, 2, 2],
            [10, 0, 2, 3],
            raw_http,
            false,
            1000,
        );

        let resp = stack
            .http_get_url("http://updates.astralis.os:8080/api/v1/manifest.json")
            .expect("HTTP GET Content-Length should succeed");
        assert!(resp.is_success());
        assert_eq!(resp.status_code, 200);
        assert_eq!(resp.status_text, "OK");
        assert_eq!(resp.header("content-type"), Some("application/json"));
        assert_eq!(resp.content_length(), Some(json_body.len()));
        assert_eq!(resp.body_as_str(), Some(json_body.as_str()));
    }

    #[test]
    fn http_get_eof_terminated_and_chunked_bodies() {
        // 1. EOF-terminated body (no Content-Length header, server closes with TCP FIN).
        let eof_resp = b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\n\r\nAstralis EOF Body Payload!".to_vec();
        let mut stack_eof = make_mock_http_stack(
            [0x52, 0x54, 0x00, 0xAA, 0xBB, 0x02],
            [10, 0, 2, 2],
            [10, 0, 2, 3],
            eof_resp,
            true,
            16,
        );
        let r1 = stack_eof
            .http_get("10.0.2.2", 80, "/status")
            .expect("HTTP GET EOF body should succeed");
        assert_eq!(r1.status_code, 200);
        assert_eq!(r1.content_length(), None);
        assert_eq!(r1.body_as_str(), Some("Astralis EOF Body Payload!"));

        // 2. Chunked Transfer-Encoding body.
        let chunked_resp =
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n8\r\nAstralis\r\n4\r\n OS!\r\n0\r\n\r\n"
                .to_vec();
        let mut stack_chunked = make_mock_http_stack(
            [0x52, 0x54, 0x00, 0xAA, 0xBB, 0x03],
            [10, 0, 2, 2],
            [10, 0, 2, 3],
            chunked_resp,
            false,
            12,
        );
        let r2 = stack_chunked
            .http_get("10.0.2.2", 8080, "/chunked")
            .expect("HTTP GET chunked should succeed");
        assert_eq!(r2.status_code, 200);
        assert_eq!(r2.body_as_str(), Some("Astralis OS!"));

        // 3. URL parser edge cases.
        assert_eq!(
            parse_http_url("http://10.0.2.2:8080/update.aupd").unwrap(),
            ParsedHttpUrl {
                host: "10.0.2.2".into(),
                port: 8080,
                path: "/update.aupd".into(),
            }
        );
        assert_eq!(
            parse_http_url("http://updates.astralis.os").unwrap(),
            ParsedHttpUrl {
                host: "updates.astralis.os".into(),
                port: 80,
                path: "/".into(),
            }
        );
        assert_eq!(parse_http_url("https://unsupported.example/"), Err(NetError::InvalidUrl));
    }

    #[test]
    fn nic_ring_wraparound_vlan_unwrap_and_tcp_syn_refused() {
        // 1. Ethernet 802.1Q VLAN tag unwrapping.
        let mut vlan_frame = Vec::new();
        vlan_frame.extend_from_slice(&BROADCAST_MAC);
        vlan_frame.extend_from_slice(&[0x02, 0x01, 0x02, 0x03, 0x04, 0x05]);
        vlan_frame.extend_from_slice(&eth::ETHERTYPE_VLAN.to_be_bytes());
        vlan_frame.extend_from_slice(&0x0064u16.to_be_bytes()); // VLAN ID 100
        vlan_frame.extend_from_slice(&eth::ETHERTYPE_IPV4.to_be_bytes());
        vlan_frame.extend_from_slice(b"vlan-payload");
        let (eh, pay) = EthernetHeader::parse(&vlan_frame).unwrap();
        assert_eq!(eh.ether_type(), EtherType::Ipv4);
        assert_eq!(pay, b"vlan-payload");

        // 2. TCP SYN -> immediate RST returns ConnectionRefused.
        let local = [10, 0, 2, 15];
        let remote = [10, 0, 2, 2];
        let mut conn = TcpConnection::new_client(local, 54321, remote, 9999, 1000);
        let _ = conn.start_connect(0).unwrap();
        let rst = tcp::build_segment(
            remote,
            local,
            9999,
            54321,
            0,
            1001,
            tcp::TCP_FLAG_RST | tcp::TCP_FLAG_ACK,
            0,
            None,
            &[],
        )
        .unwrap();
        let (rh, rp) = TcpHeader::parse(remote, local, &rst).unwrap();
        assert_eq!(conn.on_segment(&rh, rp, 10), Err(NetError::ConnectionRefused));
        assert_eq!(conn.state(), TcpState::Closed);

        // 3. Realtek RTL8125 35-packet ring wraparound preserving DESC_EOR on slot 31 + 0x90 doorbell.
        let mmio = AlignedArena::new(4096);
        let dma = AlignedArena::new(256 * 1024);
        for (i, &b) in [0x02u8, 0x81, 0x25, 0x00, 0x00, 0x01].iter().enumerate() {
            mmio.write_u8(rtl8168::REG_IDR0 as usize + i, b);
        }
        mmio.write_u8(
            rtl8168::REG_PHYSTATUS as usize,
            rtl8168::PHYSTAT_LINK_STS | rtl8168::PHYSTAT_2500M_8125,
        );
        let rx_desc_pa = 0x0000u64;
        let tx_desc_pa = 0x1000u64;
        let rx_bufs_pa = 0x2000u64;
        let tx_bufs_pa = 0x1_2000u64;
        let mut rtl = unsafe {
            Rtl8168Driver::init_for_test_post_reset(
                mmio.addr(),
                dma.addr(),
                0x10EC,
                0x8125,
                rx_desc_pa,
                tx_desc_pa,
                rx_bufs_pa,
                tx_bufs_pa,
            )
        };
        assert_eq!(rtl.info().driver_name, "rtl8125");
        assert_eq!(rtl.info().speed_mbps, 2500);

        let pkt = eth::encode_frame(BROADCAST_MAC, rtl.mac_address(), eth::ETHERTYPE_ARP, &[0x77; 28])
            .unwrap();
        for i in 0..35usize {
            let slot = i % rtl8168::RING_SIZE;
            rtl.send_frame(&pkt).unwrap();
            assert_eq!(
                mmio.read_u8(rtl8168::REG_TPPOLL_8125 as usize),
                rtl8168::TPPOLL_8125_NPQ
            );
            // Simulate hardware completing descriptor (clearing OWN bit).
            let dptr = (dma.addr() + tx_desc_pa)
                .wrapping_add((slot * core::mem::size_of::<rtl8168::RtlDesc>()) as u64)
                as *mut rtl8168::RtlDesc;
            let mut d = unsafe { read_volatile(dptr) };
            assert_eq!(
                (d.opts1 & rtl8168::DESC_EOR) != 0,
                slot == rtl8168::RING_SIZE - 1
            );
            d.opts1 &= !rtl8168::DESC_OWN;
            unsafe { write_volatile(dptr, d) };
        }
        assert_eq!(rtl.info().tx_packets, 35);

        // 4. VMXNET3 35-packet TX + RX completion wraparound verifying generation-bit toggle.
        let pt = AlignedArena::new(4096);
        let vd = AlignedArena::new(4096);
        let vdma = AlignedArena::new(256 * 1024);
        let mut vmx = unsafe {
            Vmxnet3Driver::init_for_test_active(
                pt.addr(),
                vd.addr(),
                vdma.addr(),
                [0x00, 0x0C, 0x29, 0xAA, 0xBB, 0xCC],
                0x0000,
                0x1000,
                0x2000,
                0x3000,
                0x1_3000,
            )
        };
        let mut rx_buf = [0u8; 128];
        for i in 0..35usize {
            let gen = if (i / vmxnet3::RING_SIZE) % 2 == 0 {
                1u32
            } else {
                0u32
            };
            let slot = i % vmxnet3::RING_SIZE;
            vmx.send_frame(&pkt).unwrap();
            // Post TX completion so ring never fills.
            let tcomp_ptr = (vdma.addr() + 0x1000 + 0x200)
                .wrapping_add((slot * core::mem::size_of::<vmxnet3::Vmxnet3TxCompDesc>()) as u64)
                as *mut vmxnet3::Vmxnet3TxCompDesc;
            unsafe {
                write_volatile(
                    tcomp_ptr,
                    vmxnet3::Vmxnet3TxCompDesc {
                        dword0: slot as u32,
                        dword1: 0,
                        dword2: 0,
                        dword3: gen << 31,
                    },
                );
            }
            // Post RX packet + completion for slot `slot`.
            let tag = [0xA0u8, i as u8, 0x55, 0xAA];
            unsafe {
                let rbuf = (vdma.addr() + 0x1_3000 + (slot * vmxnet3::DMA_BUF_SIZE) as u64) as *mut u8;
                core::ptr::copy_nonoverlapping(tag.as_ptr(), rbuf, tag.len());
                let rcomp_ptr = (vdma.addr() + 0x2000 + 0x400)
                    .wrapping_add((slot * core::mem::size_of::<vmxnet3::Vmxnet3RxCompDesc>()) as u64)
                    as *mut vmxnet3::Vmxnet3RxCompDesc;
                write_volatile(
                    rcomp_ptr,
                    vmxnet3::Vmxnet3RxCompDesc {
                        dword0: (slot as u32) | (1 << 14) | (1 << 15),
                        dword1: 0,
                        dword2: tag.len() as u32,
                        dword3: gen << 31,
                    },
                );
            }
            let n = vmx.recv_frame(&mut rx_buf).unwrap().expect("RX expected");
            assert_eq!(&rx_buf[..n], &tag);
        }
        assert_eq!(vmx.info().tx_packets, 35);
        assert_eq!(vmx.info().rx_packets, 35);

        // 5. NicDriver enum polymorphism check with NetStack.
        let mut poly_stack = NetStack::with_clock(
            NicDriver::Loopback(LoopbackNetDevice::new()),
            VirtualClock::new(0, 1),
        );
        poly_stack.configure_static([127, 0, 0, 1], [255, 0, 0, 0], None, None);
        assert!(poly_stack.ping([127, 0, 0, 1], 100).is_ok());
    }
}
