//! Native NIC drivers (Intel e1000/e1000e, Realtek RTL8168, VMware VMXNET3)
//! and pure Rust Ethernet/ARP/IPv4/ICMP/UDP/DHCP/DNS/TCP/HTTP stack.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub use astralis_abi::{NetDeviceInfo, NetworkDevice};
use drivers_platform as _;
use kernel_arch as _;
use kernel_mm as _;
