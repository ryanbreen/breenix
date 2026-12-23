use super::*;
use std::{
    net::{IpAddr, Ipv6Addr},
    path::PathBuf,
};

pub struct Link {
    pub index: u32,
    pub flags: u32,
    pub kind: u16,
    pub mtu: u32,
    pub mac: Vec<u8>,
    pub address: Option<Cidr>,
    pub queue: u32,
}
pub struct Net {
    pub root: PathBuf,
    pub(crate) replay: Option<Replay>,
}
pub(crate) struct Replay {
    links: Vec<u8>,
    requests: Vec<u8>,
    netlink: Vec<u8>,
    pub(crate) kernel: Option<kernel::Transcript>,
}
impl Net {
    pub fn open() -> Result<Self> {
        let fixture = std::env::var_os("BU_NETCFG_ROOT");
        let root = fixture
            .as_ref()
            .map(PathBuf::from)
            .unwrap_or_else(|| "/".into());
        let replay = if fixture.is_some() {
            Some(Replay {
                links: optional(root.join("ioctl"))?,
                requests: optional(root.join("requests"))?,
                netlink: optional(root.join("netlink"))?,
                kernel: kernel::Transcript::open(root.join("kernel"))?,
            })
        } else {
            None
        };
        Ok(Self { root, replay })
    }
    pub fn fixture(&self) -> bool {
        self.replay.is_some()
    }
    /// The first name that the hosts(5) file gives an address.
    pub fn host_name(&self, ip: IpAddr) -> Option<Vec<u8>> {
        lines(&optional(self.root.join("etc/hosts")).ok()?).find_map(|line| {
            let mut f = bu_inet::fields(line);
            (bu_inet::parse_ip(f.next()?)? == ip)
                .then(|| f.next().map(Into::into))
                .flatten()
        })
    }
    /// The addresses of a host name: the hosts(5) file's, or else the ones a
    /// name server gives.
    pub fn host_addresses(&self, name: &[u8]) -> Vec<IpAddr> {
        let data = optional(self.root.join("etc/hosts")).unwrap_or_default();
        let list: Vec<_> = lines(&data)
            .filter_map(|line| {
                let mut f = bu_inet::fields(line);
                let ip = bu_inet::parse_ip(f.next()?)?;
                f.any(|n| n.eq_ignore_ascii_case(name)).then_some(ip)
            })
            .collect();
        if !list.is_empty() || self.fixture() {
            return list;
        }
        let found = bu_inet::endpoints(name, 0).unwrap_or_default();
        found.into_iter().map(|a| a.ip()).collect()
    }
    /// Empty the kernel's cache of IPv4 routes, as ip-sysctl's route/flush does.
    pub fn flush_route_cache(&self) -> Result<()> {
        const FLUSH: &str = "proc/sys/net/ipv4/route/flush";
        if !self.fixture() {
            live()?;
        }
        std::fs::OpenOptions::new()
            .write(true)
            .open(self.root.join(FLUSH))
            .and_then(|mut f| f.write_all(b"1\n"))
            .map_err(|e| {
                let why = kernel::strerror(e.raw_os_error().unwrap_or(0));
                refuse(format!("Cannot open \"/{FLUSH}\": {why}\n"), 1)
            })
    }
    pub fn finish(&self) -> Result<()> {
        if self.replay.as_ref().is_some_and(|r| {
            !r.requests.is_empty()
                || !r.netlink.is_empty()
                || r.kernel.as_ref().is_some_and(|k| !k.complete())
        }) {
            return Err(io::Error::other("missing network operation"));
        }
        Ok(())
    }
    pub fn table(&self, file: &str) -> Result<Vec<u8>> {
        if !self.fixture() {
            live()?;
        }
        let v = read(self.root.join("proc/net").join(file))?;
        if lines(&v).take(4097).count() > 4096 {
            return Err(io::Error::other("too many network records"));
        }
        Ok(v)
    }
    pub fn v6(&self, dev: &[u8]) -> Result<Vec<(Ipv6Addr, u32, u32)>> {
        let mut out = vec![];
        for row in lines(&optional(self.root.join("proc/net/if_inet6"))?) {
            let f: Vec<_> = fields(row).take(6).collect();
            if f.len() != 6 {
                return Err(invalid());
            }
            if f[5] == dev {
                let a = u128::from_str_radix(std::str::from_utf8(f[0]).map_err(|_| invalid())?, 16)
                    .map_err(|_| invalid())?;
                out.push((Ipv6Addr::from(a), hex(f[2])?, hex(f[3])?));
            }
        }
        Ok(out)
    }
    pub fn link(&self, dev: &[u8]) -> Result<Link> {
        name(dev)?;
        if let Some(r) = &self.replay {
            for row in lines(&r.links) {
                let f: Vec<_> = fields(row).take(10).collect();
                if f.len() != 9 {
                    return Err(invalid());
                }
                if f[0] != dev {
                    continue;
                }
                let address = if f[6] == b"-" {
                    None
                } else {
                    Some(
                        Cidr::from_netmask(Ip::from(hex(f[6])?), Ip::from(hex(f[7])?))
                            .ok_or_else(invalid)?,
                    )
                };
                return Ok(Link {
                    index: num(f[1])?,
                    flags: hex(f[2])?,
                    kind: num(f[3])?,
                    mtu: num(f[4])?,
                    mac: f[5].to_vec(),
                    address,
                    queue: num(f[8])?,
                });
            }
            return Err(io::Error::from_raw_os_error(19));
        }
        live()?;
        let get = |op| -> Result<[u8; 40]> {
            let mut buf = ifreq(dev)?;
            bu_sys::netcfg::interface(op, &mut buf)?;
            Ok(buf)
        };
        let int =
            |op| -> Result<u32> { Ok(u32::from_ne_bytes(get(op)?[16..20].try_into().unwrap())) };
        let hw = get(0x8927)?;
        let mac = hw[18..24]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<Vec<_>>()
            .join(":")
            .into_bytes();
        let address = match get(0x8915) {
            Ok(a) => {
                let ip = |v: [u8; 40]| Ip::new(v[20], v[21], v[22], v[23]);
                Some(Cidr::from_netmask(ip(a), ip(get(0x891b)?)).ok_or_else(invalid)?)
            }
            Err(e) if e.raw_os_error() == Some(99) => None,
            Err(e) => return Err(e),
        };
        Ok(Link {
            index: int(0x8933)?,
            flags: int(0x8913)? & 65535,
            kind: u16::from_ne_bytes([hw[16], hw[17]]),
            mtu: int(0x8921)?,
            mac,
            address,
            queue: int(0x8942)?,
        })
    }
    /// Replay one request, or make it live through `call`.
    fn send<const N: usize>(
        &mut self,
        op: u32,
        buf: &mut [u8; N],
        call: impl FnOnce(&mut [u8; N]) -> Result<()>,
    ) -> Result<()> {
        if let Some(r) = &mut self.replay {
            let mut expected = op.to_le_bytes().to_vec();
            expected.extend((N as u32).to_le_bytes());
            expected.extend_from_slice(buf);
            let rest = r
                .requests
                .strip_prefix(&expected[..])
                .ok_or_else(|| io::Error::other("unexpected network request"))?;
            let errno = i32::from_le_bytes(rest.get(..4).ok_or_else(invalid)?.try_into().unwrap());
            r.requests.drain(..expected.len() + 4);
            if errno != 0 {
                return Err(io::Error::from_raw_os_error(errno));
            }
            return Ok(());
        }
        live()?;
        call(buf)
    }
    fn interface(&mut self, op: u32, buf: &mut [u8; 40]) -> Result<()> {
        self.send(op, buf, |b| bu_sys::netcfg::interface(op, b))
    }
    pub fn up(&mut self, dev: &[u8], on: bool) -> Result<()> {
        let mut buf = ifreq(dev)?;
        let flags = (self.link(dev)?.flags as u16 & !1) | u16::from(on);
        buf[16..18].copy_from_slice(&flags.to_ne_bytes());
        self.interface(0x8914, &mut buf)
    }
    pub fn mtu(&mut self, dev: &[u8], mtu: u32) -> Result<()> {
        let mut buf = ifreq(dev)?;
        buf[16..20].copy_from_slice(&mtu.to_ne_bytes());
        self.interface(0x8922, &mut buf)
    }
    pub fn set_address(&mut self, dev: &[u8], ip: Ip, mask: Option<Ip>) -> Result<()> {
        let mut buf = ifreq(dev)?;
        buf[16..18].copy_from_slice(&2u16.to_ne_bytes());
        buf[20..24].copy_from_slice(&ip.octets());
        self.interface(0x8916, &mut buf)?;
        if let Some(m) = mask {
            self.set_mask(dev, m)?;
        }
        Ok(())
    }
    pub fn set_mask(&mut self, dev: &[u8], mask: Ip) -> Result<()> {
        let mut buf = ifreq(dev)?;
        buf[16..18].copy_from_slice(&2u16.to_ne_bytes());
        buf[20..24].copy_from_slice(&mask.octets());
        self.interface(0x891c, &mut buf)
    }
    pub fn dhcp(&mut self, dev: &[u8], renew: bool) -> Result<()> {
        // K33 device-private requests must never go to another OS. bu-sys
        // refuses them elsewhere too.
        if !cfg!(target_os = "breenix") && !self.fixture() {
            return Err(io::ErrorKind::Unsupported.into());
        }
        self.interface(if renew { 0x89f1 } else { 0x89f0 }, &mut ifreq(dev)?)
    }
    pub fn delete(&mut self, ip: Ip, dev: Option<&[u8]>) -> Result<()> {
        // arp(7), arpreq with an Ethernet hardware family.
        let mut buf = [0; 68];
        buf[..2].copy_from_slice(&2u16.to_ne_bytes());
        buf[4..8].copy_from_slice(&ip.octets());
        buf[16..18].copy_from_slice(&1u16.to_ne_bytes());
        if let Some(d) = dev {
            buf[52..52 + name(d)?.len()].copy_from_slice(d)
        }
        self.send(0x8953, &mut buf, bu_sys::netcfg::delete_neighbor)
    }
    pub fn route(
        &mut self,
        add: bool,
        dest: Cidr,
        gateway: Option<Ip>,
        dev: Option<&[u8]>,
        metric: Option<u32>,
    ) -> Result<()> {
        if dest.network() != dest.address()
            || !dest.address().is_ipv4()
            || (add && gateway.is_none() && dev.is_none())
        {
            return Err(invalid());
        }
        let index = dev.map(|d| self.link(d).map(|l| l.index)).transpose()?;
        if self
            .replay
            .as_ref()
            .map_or(cfg!(target_os = "breenix"), |r| r.netlink.is_empty())
        {
            // bu-sys sets the rtentry's device pointer for a live call, so
            // a replayed record holds zero there and carries the device's
            // name after the rtentry instead.
            let mut entry = wire::route_entry(dest, gateway, metric)?;
            let op = if add { 0x890b } else { 0x890c };
            if let (Some(d), true) = (dev, self.replay.is_some()) {
                let mut record = [0u8; 120 + 16];
                record[..120].copy_from_slice(&entry);
                record[120..120 + name(d)?.len()].copy_from_slice(d);
                return self.send(op, &mut record, |_| Err(invalid()));
            }
            return self.send(op, &mut entry, |e| bu_sys::netcfg::route(add, e, dev));
        }
        let req = wire::route(add, dest, gateway, index, metric)?;
        if let Some(r) = &mut self.replay {
            let reply = r
                .netlink
                .strip_prefix(&req[..])
                .ok_or_else(|| io::Error::other("unexpected route request"))?;
            let end = wire::length(reply)?;
            ack(&reply[..end])?;
            r.netlink.drain(..req.len() + end);
            return Ok(());
        }
        live()?;
        let reply = bu_sys::netcfg::rtnetlink(&req)?;
        ack(&reply[..wire::length(&reply)?])
    }
}
/// Refuse live network work on a host whose kernel takes none of these
/// requests and publishes no proc(5) network tables.
pub(crate) fn live() -> Result<()> {
    if bu_sys::netcfg::supported() {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "network configuration is not supported on this host",
        ))
    }
}
fn ifreq(dev: &[u8]) -> Result<[u8; 40]> {
    let mut v = [0; 40];
    v[..name(dev)?.len()].copy_from_slice(dev);
    Ok(v)
}
