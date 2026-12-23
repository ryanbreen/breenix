//! The network arping uses on Linux and Breenix.
use super::{route_answer, route_request, Device, Frame, Network, ETH_P_ARP};
use bu_sys::{
    handlers::caught,
    netcfg::{
        interface,
        packet::{LinkAddress, PacketSocket},
        IFREQ,
    },
    signal::{sigaction, Sigaction, SIGINT},
};
use std::{
    ffi::OsStr,
    io,
    net::{Ipv4Addr, SocketAddr, UdpSocket},
    os::fd::AsFd,
    time::{Duration, Instant},
};

/// netdevice(7)'s requests.
const SIOCGIFFLAGS: u32 = 0x8913;
const SIOCGIFHWADDR: u32 = 0x8927;
const SIOCGIFINDEX: u32 = 0x8933;
const SIOCGIFNAME: u32 = 0x8910;
/// An Ethernet address's length; the only hardware arping speaks to.
const ETH_ALEN: usize = 6;

pub struct Host {
    socket: Option<PacketSocket>,
    start: Instant,
    signals: u32,
}

impl Host {
    pub fn new() -> Self {
        Host { socket: None, start: Instant::now(), signals: 0 }
    }
}

fn request(name: &[u8], code: u32) -> io::Result<[u8; IFREQ]> {
    if name.is_empty() || name.len() >= 16 {
        return Err(io::Error::from_raw_os_error(19));
    }
    let mut buffer = [0; IFREQ];
    buffer[..name.len()].copy_from_slice(name);
    interface(code, &mut buffer)?;
    Ok(buffer)
}

impl Host {
    fn socket(&self) -> io::Result<&PacketSocket> {
        self.socket.as_ref().ok_or_else(|| io::Error::from(io::ErrorKind::NotConnected))
    }
}

impl Network for Host {
    fn open(&mut self) -> io::Result<()> {
        self.socket = Some(PacketSocket::open(ETH_P_ARP)?);
        self.signals = caught(SIGINT);
        sigaction(SIGINT, Some(&Sigaction::counted()), None)?;
        Ok(())
    }
    fn resolve(&mut self, host: &OsStr) -> Result<Ipv4Addr, String> {
        let found = bu_inet::endpoints(host.as_encoded_bytes(), 0).map_err(|e| {
            let text = bu_inet::reason(&e);
            text.strip_prefix("failed to lookup address information: ").map_or(text.clone(), str::to_owned)
        })?;
        found
            .into_iter()
            .find_map(|a| match a {
                SocketAddr::V4(v) => Some(*v.ip()),
                SocketAddr::V6(_) => None,
            })
            .ok_or_else(|| "Address family for hostname not supported".to_owned())
    }
    fn device(&mut self, name: &[u8]) -> io::Result<Device> {
        let index = request(name, SIOCGIFINDEX)?;
        let flags = request(name, SIOCGIFFLAGS)?;
        let hardware = request(name, SIOCGIFHWADDR)?;
        Ok(Device {
            name: name.to_vec(),
            index: i32::from_ne_bytes(index[16..20].try_into().expect("four bytes")),
            flags: u16::from_ne_bytes([flags[16], flags[17]]),
            hatype: u16::from_ne_bytes([hardware[16], hardware[17]]),
            address: hardware[18..18 + ETH_ALEN].to_vec(),
        })
    }
    fn source(&mut self, to: Ipv4Addr) -> io::Result<Ipv4Addr> {
        // A connected datagram socket learns the source the kernel picks.
        let probe = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
        probe.connect((to, 1025))?;
        let SocketAddr::V4(local) = probe.local_addr()? else {
            return Err(io::ErrorKind::NetworkUnreachable.into());
        };
        Ok(*local.ip())
    }
    fn link(&mut self, to: Ipv4Addr, source: Option<Ipv4Addr>) -> io::Result<(Vec<u8>, Option<Ipv4Addr>)> {
        // The kernel resolves the route, so local and policy routes count;
        // where it cannot name the interface, arping stops rather than guess.
        let (index, preferred) = route_answer(&bu_sys::netcfg::rtnetlink(&route_request(to, source))?)?;
        let mut buffer = [0; IFREQ];
        buffer[16..20].copy_from_slice(&index.to_ne_bytes());
        interface(SIOCGIFNAME, &mut buffer)?;
        let name = buffer[..16].split(|&b| b == 0).next().unwrap_or_default();
        if name.is_empty() {
            return Err(io::ErrorKind::NetworkUnreachable.into());
        }
        Ok((name.to_vec(), preferred))
    }
    fn claim(&mut self, source: Ipv4Addr) -> io::Result<()> {
        UdpSocket::bind((source, 0)).map(drop)
    }
    fn bind(&mut self, device: &Device) -> io::Result<()> {
        self.socket()?.bind(&LinkAddress {
            ifindex: device.index,
            protocol: ETH_P_ARP,
            hatype: device.hatype,
            pkttype: 0,
            address: Vec::new(),
        })
    }
    fn send(&mut self, payload: &[u8], to: &LinkAddress) -> io::Result<()> {
        self.socket()?.send_to(payload, to).map(drop)
    }
    fn receive(&mut self, until: Duration) -> io::Result<Option<Frame>> {
        let socket = self.socket()?;
        let mut buffer = [0; 1500];
        loop {
            let left = until.saturating_sub(self.start.elapsed());
            if left.is_zero() || !bu_sys::screen::poll_input(Some(socket.as_fd()), left)? {
                return Ok(None);
            }
            match socket.receive(&mut buffer) {
                Ok((length, from)) => {
                    let at = self.start.elapsed();
                    return Ok(Some(Frame { payload: buffer[..length].to_vec(), from, at }));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Err(e),
            }
        }
    }
    fn now(&self) -> Duration {
        self.start.elapsed()
    }
    fn interrupted(&self) -> bool {
        caught(SIGINT) != self.signals
    }
}
