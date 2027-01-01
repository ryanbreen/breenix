//! `/sys`, mounted as sysfs: the tree `sysfs_layout` describes, over the
//! kernel's CPU and RAM state, served through procfs's open, read, and
//! directory machinery as `/dev/bus` is.
use super::sysfs_layout::{self as layout, Facts};
use super::text::{oom, Text};
pub use layout::topology::Place;
use layout::topology::{self, Cache};
use alloc::{string::String, vec::Vec};

pub use super::sysfs_layout::{DmiTable, Node, RtcFacts, WatchdogFacts, SYSFS_MAGIC};

/// stat(2) `st_dev` for sysfs, beside procfs's 0xffff0004 and the other
/// virtual filesystems' numbers.
pub const DEVICE: u64 = 0xffff_0008;

/// errno(3) EIO, negated as procfs readers return it: the clock did not read.
const EIO: i32 = -5;

/// The place of processor `cpu`, once it has run.
pub(super) fn place(cpu: u32) -> Option<Place> {
    #[cfg(target_arch = "x86_64")]
    {
        use crate::arch_impl::x86_64::{cpuinfo::cpuid, smp};
        Some(topology::x86_place(smp::cpu_apic_id(cpu as usize)?, &cpuid))
    }
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::{cpuinfo, smp};
        // MPIDR_EL1's MT bit, which every processor of a machine has the same.
        let threads = cpuinfo::get()?.mpidr & 1 << 24 != 0;
        smp::is_cpu_online(cpu as usize).then(|| topology::arm_place(cpu, threads))
    }
}

struct Live;

impl Facts for Live {
    fn cpu_online(&self, cpu: u32) -> bool {
        #[cfg(target_arch = "x86_64")]
        return crate::arch_impl::x86_64::smp::is_cpu_online(cpu as usize);
        #[cfg(target_arch = "aarch64")]
        return crate::arch_impl::aarch64::smp::is_cpu_online(cpu as usize);
    }

    fn cpus_reported(&self) -> u32 {
        #[cfg(target_arch = "x86_64")]
        let reported = crate::arch_impl::x86_64::smp::cpus_present();
        #[cfg(target_arch = "aarch64")]
        let reported = crate::arch_impl::aarch64::smp::reported_cpus().0;
        reported.min(u64::from(self.cpu_max())) as u32
    }

    fn place(&self, cpu: u32) -> Option<Place> {
        place(cpu)
    }

    fn cache(&self, index: u8) -> Option<Cache> {
        #[cfg(target_arch = "x86_64")]
        return topology::x86_cache(index, &crate::arch_impl::x86_64::cpuinfo::cpuid);
        #[cfg(target_arch = "aarch64")]
        return topology::arm_cache(crate::arch_impl::aarch64::cpuinfo::get()?.clidr, index);
    }

    fn cpu_max(&self) -> u32 {
        #[cfg(target_arch = "x86_64")]
        return crate::task::scheduler::MAX_CPUS as u32;
        #[cfg(target_arch = "aarch64")]
        return crate::arch_impl::aarch64::smp::MAX_CPUS as u32;
    }

    fn ram(&self, each: &mut dyn FnMut(u64, u64, usize)) {
        crate::memory::frame_allocator::ram_pieces(each);
    }

    fn meminfo(&self) -> Result<String, i32> {
        super::generate_meminfo()
    }

    fn dmi(&self) -> Option<&DmiTable> {
        crate::drivers::smbios::table()
    }

    fn watchdog(&self) -> WatchdogFacts {
        crate::fs::devfs::watchdog::report()
    }

    fn rtc(&self) -> Option<RtcFacts> {
        use crate::{fs::devfs, time::rtc};
        // By number: fstat asks with the process manager locked, and this
        // lookup neither allocates nor goes on to the disk table.
        let (major, minor) = devfs::RTC_NUMBERS;
        devfs::lookup_by_rdev(devfs::disks::rdev(major, minor))?;
        Some(RtcFacts {
            name: rtc::name(),
            major,
            minor,
            set_system_clock: rtc::get_boot_wall_time() != 0,
            alarm: rtc::alarm_kind().is_some(),
        })
    }

    fn rtc_time(&self) -> Result<(u64, [i32; 9]), i32> {
        let now = crate::time::rtc::read_rtc_time().map_err(|_| EIO)?;
        Ok((now, crate::time::rtc_alarm::tm(now)))
    }

    fn rtc_wake(&self) -> Result<Option<u64>, i32> {
        // Without the pending flag, reading the file clears no alarm match.
        let (now, alarm, time) = crate::syscall::ioctl::rtc_alarm_state(false).map_err(|_| EIO)?;
        crate::time::rtc_alarm::wake_time(alarm.enabled, &time, now).map_err(|e| -e)
    }

    fn block_devices(&self, each: &mut dyn FnMut(&layout::BlockDevice<'_>)) -> Result<(), i32> {
        use crate::fs::devfs::disks;
        const UNIT: u64 = 512;
        let mut disk = layout::BlockNumber { major: 0, minor: 0 };
        for listed in disks::list().map_err(|errno| -(errno as i32))? {
            let number = layout::BlockNumber { major: listed.node.major, minor: listed.node.minor };
            let partition = disks::Node::of(listed.node.device_type).and_then(disks::Node::part);
            if partition.is_none() {
                disk = number;
            }
            let shown = match disks::Node::of(listed.node.device_type) {
                Some(disks::Node::Loop(number)) => crate::block::loops::shown(number),
                _ => None,
            };
            let file = || {
                let name = shown.as_ref().and_then(|(name, _)| name.as_ref()).ok_or(-crate::syscall::errno::ENOENT)?;
                name.shown().map_err(|errno| -(errno as i32))
            };
            each(&layout::BlockDevice {
                name: &listed.node.device_type.name(),
                number,
                disk,
                partition,
                start: listed.first * listed.sector / UNIT,
                size: listed.bytes / UNIT,
                read_only: listed.read_only,
                sector: listed.sector,
                read_ahead_kb: listed.read_ahead / 1024,
                physical: listed.topology.physical,
                least: listed.topology.least,
                best: listed.topology.best,
                misalignment: listed.topology.misalignment(listed.first * listed.sector),
                most: listed.most as u64,
                about: listed.about.as_ref().map(|about| layout::BlockAbout {
                    bus: about.bus.name(),
                    turns: about.turns,
                    vendor: about.vendor(),
                    model: about.model(),
                    revision: about.revision(),
                    serial: about.serial(),
                }),
                sequence: listed.sequence,
                stat: listed.stats.map(|stats| stats.fields()),
                attached: shown.as_ref().map(|(_, settings)| layout::Attached {
                    file: &file,
                    offset: settings.offset,
                    size_limit: settings.size_limit,
                    autoclear: settings.autoclear,
                    scan: settings.scan,
                }),
            });
        }
        Ok(())
    }

    fn interfaces(&self, each: &mut dyn FnMut(&layout::Interface<'_>)) {
        use crate::net::interface::text;
        let bond = crate::net::bond::name();
        let names = crate::net::control::names();
        crate::net::rtnetlink::list_links(true, &mut |row| {
            use crate::net::bonding::Shown;
            let port_name = |port| *names.get(crate::net::interface::Link::Ethernet(port));
            let files = |shown: Shown| {
                let port_name = &port_name;
                move |file: &mut dyn FnMut(&str, core::fmt::Arguments<'_>)| shown.files(row.carrier, port_name, file)
            };
            let files = row.bond.map(files);
            each(&layout::Interface {
                bond: files.as_ref().map(|files| layout::Bond {
                    master: bond.as_ref().filter(|_| row.master != 0).and_then(|name| core::str::from_utf8(text(name)).ok()),
                    files,
                }),
                index: row.index as u16,
                name: core::str::from_utf8(text(&row.name)).unwrap_or(""),
                real: !row.loopback && row.tunnel.is_none() && !matches!(row.bond, Some(Shown::Bond { .. })),
                hardware: row.hardware(),
                addresses: row.addresses(),
                flags: row.flags as u16,
                mtu: row.mtu,
                queue: row.queue(),
                carrier: (row.flags & 1 != 0).then_some(row.carrier),
                state: row.state_name(),
                statistics: row.statistics.unwrap_or_default(),
                tunnel: row.tunnel.map(|tunnel| layout::Tunnel {
                    flags: tunnel.flags(),
                    owner: tunnel.owner,
                    group: tunnel.group,
                }),
            });
        });
    }

    fn hid_devices(&self, each: &mut dyn FnMut(&layout::HidDevice<'_>)) -> Result<(), i32> {
        use crate::drivers::hidraw;
        for device in hidraw::devices().iter().flatten() {
            let about = &device.about;
            each(&layout::HidDevice {
                instance: device.instance,
                major: hidraw::MAJOR,
                minor: device.number,
                vendor: about.vendor,
                product: about.product,
                name: &about.name,
                place: &about.place().map_err(|errno| -errno)?,
                serial: &about.serial,
                descriptor: &about.descriptor,
            });
        }
        Ok(())
    }

    fn usb_devices(&self, each: &mut dyn FnMut(&layout::UsbDevice<'_>)) -> Result<(), i32> {
        use crate::drivers::{usb_config, usbfs, xhci};
        if let Some(root) = xhci::root_hub() {
            let descriptors = layout::root_descriptors(root.speed >= 5_000_000_000);
            let (bus, device, function) = root.place;
            each(&layout::UsbDevice {
                address: layout::ROOT,
                major: 0,
                minor: 0,
                path: "",
                speed: root.speed,
                ports: root.ports,
                descriptors: &descriptors,
                strings: ["Breenix", "xHCI Host Controller", &super::text::render(format_args!("0000:{bus:02x}:{device:02x}.{function}"))?],
                configuration: &descriptors[18..],
                interfaces: &[(core::array::from_fn(|at| descriptors[27 + at]), None)],
            });
        }
        for device in (1..=127).filter_map(xhci::usb_device) {
            let path = super::text::render(format_args!("{}", device.path))?;
            let configuration = device.configuration();
            let mut interfaces = Vec::new();
            for raw in usb_config::interfaces(configuration) {
                let raw = <[u8; 9]>::try_from(&raw[..9]).map_err(|_| EIO)?;
                interfaces.try_reserve(1).map_err(oom)?;
                interfaces.push((raw, device.driver(raw[2])));
            }
            let (major, minor) = usbfs::numbers(device.address);
            each(&layout::UsbDevice {
                address: device.address,
                major,
                minor,
                path: &path,
                speed: device.speed,
                ports: device.ports,
                descriptors: &device.raw,
                strings: device.strings.each_ref().map(String::as_str),
                configuration,
                interfaces: &interfaces,
            });
        }
        Ok(())
    }
}

/// The node `path` names.
pub fn lookup(path: &str) -> Option<Node> {
    layout::lookup(path, &Live)
}

/// The entry `name` in the directory `dir`.
pub fn child(dir: &str, name: &str) -> Option<Node> {
    lookup(dir)?.child(name, &Live)
}

/// Whether `path` is in sysfs, for a caller that holds a lock a lookup may
/// take.
pub fn contains(path: &str) -> bool {
    path.strip_prefix("/sys").is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
}

/// The target of the link `path` names, when it is one.
pub fn link_target(path: &str) -> Option<Result<Vec<u8>, u64>> {
    let node = lookup(path).filter(|node| node.link())?;
    Some(node.target(&Live).map(String::into_bytes).map_err(|errno| u64::from(errno.unsigned_abs())))
}

/// The names in the directory `path`, when `path` is in sysfs.
pub fn list(path: &str) -> Option<Result<Vec<String>, i32>> {
    Some(lookup(path)?.list(&Live))
}

pub fn read(node: Node) -> Result<Vec<u8>, i32> {
    if let Some(bytes) = node.bytes(&Live) {
        return bytes;
    }
    let mut out = Text::default();
    node.read(&Live, &mut out)?;
    Ok(out.finish().into_bytes())
}

/// The mode and owner of the node `path` names: root owns the tree.
pub fn attrs(path: &str) -> Option<crate::fs::attrs::InodeAttrs> {
    lookup(path).map(|node| crate::fs::attrs::InodeAttrs::new(node.mode(), 0, 0))
}

/// The meminfo lines of the empty huge-page pool (K70).
pub(super) fn meminfo(out: &mut Text) -> Result<(), i32> {
    layout::meminfo_hugepages(out).map_err(oom)
}

/// The errno for a MAP_HUGETLB or SHM_HUGETLB request made with `cred`
/// (K70): EPERM without the privilege, else ENOMEM for the empty pool.
pub fn huge_page_refusal(cred: &crate::fs::permissions::Credentials) -> u64 {
    layout::huge_page_refusal(cred.has(crate::process::capability::IPC_LOCK, crate::process::user_ns::Over::First), cred.in_group(crate::fs::attrs::Kgid::stored(layout::HUGETLB_SHM_GROUP)))
}
