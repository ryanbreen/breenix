//! The USB HID devices that programs read and write themselves (`drivers::hidraw`),
//! in sysfs. Each has a directory in `/sys/devices/hid` with its report descriptor,
//! and in it one for its node, `hidraw/hidrawN`, to which `/sys/class/hidraw` links.
//!
//! Sources (interface facts): the kernel's hidraw document, sysfs(5), and
//! sysfs-dev's `dev`; the names of `uevent`'s lines and of a device's directory
//! are those that udevadm(8) shows.
use super::{render, Facts, EISDIR, ENOENT, ENOMEM, ENOTDIR};
use alloc::{string::String, vec::Vec};
use core::fmt::{self, Write};

/// One device as it is now.
#[derive(Clone, Copy, Debug)]
pub struct Device<'a> {
    /// Which of the devices since the boot it is, and its node's numbers.
    pub instance: u32,
    pub major: u32,
    pub minor: u8,
    pub vendor: u16,
    pub product: u16,
    pub name: &'a str,
    pub place: &'a str,
    pub serial: &'a str,
    pub descriptor: &'a [u8],
}

/// A device is told by its instance, which no later one has.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Hid {
    /// `/sys/class/hidraw`, and a link in it
    Class,
    Link(u32),
    /// `/sys/devices/hid`
    Devices,
    Device(u32),
    Descriptor(u32),
    DeviceEvent(u32),
    /// `hidraw` in a device's directory, and `hidrawN` in that
    Nodes(u32),
    Node(u32),
    Numbers(u32),
    NodeEvent(u32),
    Parent(u32),
    Subsystem(u32),
}

/// The files of a device and of its node.
const DEVICE: [(&str, fn(u32) -> Hid); 3] =
    [("report_descriptor", Hid::Descriptor), ("uevent", Hid::DeviceEvent), ("hidraw", Hid::Nodes)];
const NODE: [(&str, fn(u32) -> Hid); 4] =
    [("dev", Hid::Numbers), ("uevent", Hid::NodeEvent), ("device", Hid::Parent), ("subsystem", Hid::Subsystem)];

/// What `pick` gives of the device that `wanted` accepts.
fn find<R>(
    facts: &dyn Facts, wanted: &dyn Fn(&Device<'_>) -> bool, mut pick: impl FnMut(&Device<'_>) -> Result<R, i32>,
) -> Result<R, i32> {
    let mut found = None;
    facts.hid_devices(&mut |device| {
        if found.is_none() && wanted(device) {
            found = Some(pick(device));
        }
    })?;
    found.unwrap_or(Err(ENOENT))
}

/// The name of a device's directory: its bus, vendor, product, and instance.
fn directory(device: &Device<'_>) -> Result<String, i32> {
    render(format_args!("0003:{:04X}:{:04X}.{:04X}", device.vendor, device.product, device.instance))
}

fn node(device: &Device<'_>) -> Result<String, i32> {
    render(format_args!("hidraw{}", device.minor))
}

impl Hid {
    pub fn directory(self) -> bool {
        matches!(self, Self::Class | Self::Devices | Self::Device(_) | Self::Nodes(_) | Self::Node(_))
    }

    pub fn link(self) -> bool {
        matches!(self, Self::Link(_) | Self::Parent(_) | Self::Subsystem(_))
    }

    /// Inode numbers above those of the network interfaces.
    pub fn inode(self) -> u64 {
        let of = |instance: u32, slot: u64| (1 << 52) + u64::from(instance) * 16 + slot;
        match self {
            Self::Class => 0x520,
            Self::Devices => 0x521,
            Self::Link(instance) => of(instance, 0),
            Self::Device(instance) => of(instance, 1),
            Self::Descriptor(instance) => of(instance, 2),
            Self::DeviceEvent(instance) => of(instance, 3),
            Self::Nodes(instance) => of(instance, 4),
            Self::Node(instance) => of(instance, 5),
            Self::Numbers(instance) => of(instance, 6),
            Self::NodeEvent(instance) => of(instance, 7),
            Self::Parent(instance) => of(instance, 8),
            Self::Subsystem(instance) => of(instance, 9),
        }
    }

    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Self> {
        let named = |of: fn(&Device<'_>) -> Result<String, i32>, instance: Option<u32>| {
            let wanted = |device: &Device<'_>| {
                instance.is_none_or(|instance| instance == device.instance) && of(device).is_ok_and(|n| n == name)
            };
            find(facts, &wanted, |device| Ok(device.instance)).ok()
        };
        let file = |files: &[(&str, fn(u32) -> Self)], instance| {
            files.iter().find(|(n, _)| *n == name).map(|(_, file)| file(instance))
        };
        match self {
            Self::Class => named(node, None).map(Self::Link),
            Self::Devices => named(directory, None).map(Self::Device),
            Self::Device(instance) => file(&DEVICE, instance),
            Self::Nodes(instance) => named(node, Some(instance)).map(Self::Node),
            Self::Node(instance) => file(&NODE, instance),
            _ => None,
        }
    }

    pub fn list(
        self, facts: &dyn Facts, push: &mut dyn FnMut(fmt::Arguments<'_>) -> Result<(), i32>,
    ) -> Result<(), i32> {
        match self {
            Self::Class | Self::Devices | Self::Nodes(_) => {
                let mut result = Ok(());
                facts.hid_devices(&mut |device| {
                    if result.is_ok() && !matches!(self, Self::Nodes(instance) if instance != device.instance) {
                        let name = if self == Self::Devices { directory(device) } else { node(device) };
                        result = name.and_then(|name| push(format_args!("{name}")));
                    }
                })?;
                result
            }
            Self::Device(_) => DEVICE.iter().try_for_each(|(name, _)| push(format_args!("{name}"))),
            Self::Node(_) => NODE.iter().try_for_each(|(name, _)| push(format_args!("{name}"))),
            _ => Err(ENOTDIR),
        }
    }

    /// Where a link leads, from the directory it is in.
    pub fn target(self, facts: &dyn Facts) -> Result<String, i32> {
        match self {
            Self::Link(instance) => find(facts, &|device| device.instance == instance, |device| {
                render(format_args!("../../devices/hid/{}/hidraw/{}", directory(device)?, node(device)?))
            }),
            Self::Parent(_) => render(format_args!("../..")),
            Self::Subsystem(_) => render(format_args!("../../../{}class/hidraw", "../../")),
            _ => Err(ENOENT),
        }
    }

    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        let (Self::DeviceEvent(instance) | Self::Numbers(instance) | Self::NodeEvent(instance)) = self else {
            return Err(EISDIR);
        };
        find(facts, &|device| device.instance == instance, |d| {
            let written = match self {
                Self::Numbers(_) => writeln!(out, "{}:{}", d.major, d.minor),
                Self::NodeEvent(_) => {
                    writeln!(out, "MAJOR={}\nMINOR={}\nDEVNAME=hidraw{}", d.major, d.minor, d.minor)
                }
                _ => writeln!(
                    out,
                    "HID_ID=0003:{:08X}:{:08X}\nHID_NAME={}\nHID_PHYS={}\nHID_UNIQ={}",
                    d.vendor, d.product, d.name, d.place, d.serial
                ),
            };
            written.map_err(|_| ENOMEM)
        })
    }

    /// The contents of a file that is no text.
    pub fn bytes(self, facts: &dyn Facts) -> Option<Result<Vec<u8>, i32>> {
        let Self::Descriptor(instance) = self else { return None };
        Some(find(facts, &|device| device.instance == instance, |device| {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(device.descriptor.len()).map_err(|_| ENOMEM)?;
            bytes.extend_from_slice(device.descriptor);
            Ok(bytes)
        }))
    }
}
