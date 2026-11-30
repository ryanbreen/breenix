// TCP and device consumers use the rest of the packet API in the kernel.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/packet.rs"]
mod packet;

#[path = "tcp_receive_checks.rs"]
mod tcp;

// The kernel's ARP and Ethernet code, with the network module's device,
// configuration and pending-packet hooks below standing in for `net/mod.rs`.
// Cache management and the frame parser are used by the kernel's receive path.
#[allow(dead_code)]
#[path = "../../../kernel/src/net/arp.rs"]
pub mod arp;
#[allow(dead_code)]
#[path = "../../../kernel/src/net/ethernet.rs"]
pub mod ethernet;

#[path = "arp_checks.rs"]
mod arp_checks;

pub struct NetConfig {
    pub ip_addr: [u8; 4],
    pub gateway: [u8; 4],
}

pub const HOST_MAC: [u8; 6] = [0x52, 0x54, 0x00, 0x12, 0x34, 0x56];
pub const HOST_IP: [u8; 4] = [10, 0, 2, 15];

pub fn config() -> NetConfig {
    NetConfig { ip_addr: HOST_IP, gateway: [10, 0, 2, 2] }
}

pub fn get_mac_address() -> Option<[u8; 6]> {
    Some(HOST_MAC)
}

/// The frames handed to the device, kept without allocating so a check can
/// refuse the heap around the code that transmits them.
pub static TRANSMITTED: spin::Mutex<(usize, [u8; 64])> = spin::Mutex::new((0, [0; 64]));

pub fn driver_transmit(data: &[u8]) -> Result<(), &'static str> {
    let mut sent = TRANSMITTED.lock();
    sent.0 += 1;
    let len = data.len().min(sent.1.len());
    sent.1 = [0; 64];
    sent.1[..len].copy_from_slice(&data[..len]);
    Ok(())
}

pub fn net_lock_guard() {}

pub fn flush_arp_pending_packets(_: &[u8; 4], _: &[u8; 6]) {}

pub mod dhcp {
    pub fn observe_arp(_: [u8; 6], _: [u8; 4], _: [u8; 4]) {}
}
