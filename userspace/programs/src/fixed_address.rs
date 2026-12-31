//! A port whose address the saved settings fix. ifup adds that address through
//! netlink, which never ends the port's DHCP client: a lease would stand beside
//! it. So whoever applies the setting ends the client here first.
use libbreenix::error::Error;
use libbreenix::netdev::{self, InterfaceRequest};
use libbreenix::socket::{socket, AF_INET, SOCK_CLOEXEC, SOCK_DGRAM};
use libbreenix::types::OwnedFd;

/// End the DHCP client of `iface`, as `ifconfig IFACE 0.0.0.0` does. The address of
/// its lease goes with it.
pub fn end_dhcp(iface: &str) -> Result<(), Error> {
    let socket = OwnedFd::new(socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0)?);
    netdev::interface(socket.fd(), netdev::SIOCSIFADDR, &mut InterfaceRequest::with_ip(iface, [0; 4]))
}

/// Start the client again if `iface` has got no address, so that a setting that
/// does not work leaves the machine on the network. Returns whether it did.
pub fn or_dhcp(iface: &str) -> Result<bool, Error> {
    let socket = OwnedFd::new(socket(AF_INET, SOCK_DGRAM | SOCK_CLOEXEC, 0)?);
    let mut about = InterfaceRequest::new(iface);
    if netdev::interface(socket.fd(), netdev::SIOCGIFADDR, &mut about).is_ok() {
        return Ok(false);
    }
    netdev::interface(socket.fd(), netdev::BREENIX_DHCP_RENEW, &mut InterfaceRequest::new(iface)).map(|()| true)
}
