//! The devices on the USB in sysfs, as programs look for them: `/sys/bus/usb/devices`
//! links to a directory for each device, `1-2.1` for port 1 of the hub at port 2, and to one
//! for each interface of its configuration, `1-2.1:1.0`. They are in `/sys/devices/usb`.
//!
//! Sources (interface facts): the kernel's USB document (Documentation/driver-api/usb) and
//! the ABI documents sysfs-bus-usb and sysfs-dev for the names; USB 2.0, 9.6, for the
//! descriptors; and black-box reads of a Linux host's `/sys/bus/usb/devices/usb1` and
//! `1-0:1.0` for how each value is written. Breenix has one bus, and its controller's own ports are
//! the hub `usb1`, as on Linux. That one is no device and has no node in `/dev`, and its number is 0,
//! since 1 can be a device's.
use super::{render, Facts, EISDIR, ENOENT, ENOMEM, ENOTDIR};
use alloc::{string::String, vec::Vec};
use core::fmt::{self, Write};

/// One device as it is now.
#[derive(Clone, Copy, Debug)]
pub struct Device<'a> {
    /// Its number on the bus, which its node has too, and the node's numbers.
    pub address: u8,
    pub major: u32,
    pub minor: u32,
    /// The ports on the way to it: `2.1`. Empty for the controller's own ports.
    pub path: &'a str,
    /// Bits a second.
    pub speed: u64,
    /// The ports of a hub.
    pub ports: u8,
    /// The device descriptor, and then the configurations.
    pub descriptors: &'a [u8],
    /// The maker, the product, and the serial number, each empty if there is none.
    pub strings: [&'a str; 3],
    /// The configuration that is set. Empty when there is none.
    pub configuration: &'a [u8],
    /// The descriptor of each of its interfaces, and the name of the kernel's driver.
    pub interfaces: &'a [([u8; 9], Option<&'static str>)],
}

/// The drivers there are. A name is a directory of `/sys/bus/usb/drivers`. The last is the controller's.
pub const DRIVERS: [&str; 5] = ["hidraw", "hub", "keyboard", "pointer", "xhci"];

/// The controller's own ports, which hang on no port of anything.
pub const ROOT: u8 = 0;

/// The descriptors of the hub that they are, and its interface. USB 2.0, 9.6 and 11.23.1, and USB 3.2,
/// 9.6 and 10.15.1, give the form and the class. The numbers of the vendor and the product are those
/// by which programs know such a hub, as Linux reports it.
pub const fn root_descriptors(fast: bool) -> [u8; 43] {
    let (release, packet, product) = if fast { (3, 9, 3) } else { (2, 64, 2) };
    let interval = 12;
    [
        18, 1, 0, release, 9, 0, release, packet, 0x6b, 0x1d, product, 0, 0, 0, 3, 2, 1, 1,
        9, 2, 25, 0, 1, 1, 0, 0xe0, 0,
        9, 4, 0, 0, 1, 9, 0, 0, 0,
        7, 5, 0x81, 3, 4, 0, interval,
    ]
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Usb {
    /// `/sys/bus`, `/sys/bus/usb`, and `/sys/bus/usb/devices` with its links
    Buses,
    Bus,
    Index,
    Link(u8),
    InterfaceLink(u8, u8),
    /// `/sys/bus/usb/drivers`, one of them, and its links
    Drivers,
    Driver(u8),
    DriverLink(u8, u8),
    /// `/sys/devices/usb`, which stands for the controller, and the link to its driver
    Devices,
    Controller,
    Device(u8),
    File(u8, File),
    Subsystem(u8),
    Interface(u8, u8),
    InterfaceFile(u8, u8, InterfaceFile),
    InterfaceSubsystem(u8, u8),
    InterfaceDriver(u8, u8),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum File {
    Configuration,
    Class,
    Protocol,
    SubClass,
    PacketSize,
    Power,
    Configurations,
    Interfaces,
    Release,
    Attributes,
    Bus,
    Descriptors,
    Numbers,
    Number,
    Path,
    Product,
    Vendor,
    Maker,
    Ports,
    Name,
    RxLanes,
    TxLanes,
    Serial,
    Speed,
    Event,
    Version,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum InterfaceFile {
    Setting,
    Class,
    Number,
    Protocol,
    SubClass,
    Endpoints,
    Alias,
    Event,
}

const FILES: [(&str, File); 26] = [
    ("bConfigurationValue", File::Configuration),
    ("bDeviceClass", File::Class),
    ("bDeviceProtocol", File::Protocol),
    ("bDeviceSubClass", File::SubClass),
    ("bMaxPacketSize0", File::PacketSize),
    ("bMaxPower", File::Power),
    ("bNumConfigurations", File::Configurations),
    ("bNumInterfaces", File::Interfaces),
    ("bcdDevice", File::Release),
    ("bmAttributes", File::Attributes),
    ("busnum", File::Bus),
    ("descriptors", File::Descriptors),
    ("dev", File::Numbers),
    ("devnum", File::Number),
    ("devpath", File::Path),
    ("idProduct", File::Product),
    ("idVendor", File::Vendor),
    ("manufacturer", File::Maker),
    ("maxchild", File::Ports),
    ("product", File::Name),
    ("rx_lanes", File::RxLanes),
    ("serial", File::Serial),
    ("speed", File::Speed),
    ("tx_lanes", File::TxLanes),
    ("uevent", File::Event),
    ("version", File::Version),
];
const INTERFACE_FILES: [(&str, InterfaceFile); 8] = [
    ("bAlternateSetting", InterfaceFile::Setting),
    ("bInterfaceClass", InterfaceFile::Class),
    ("bInterfaceNumber", InterfaceFile::Number),
    ("bInterfaceProtocol", InterfaceFile::Protocol),
    ("bInterfaceSubClass", InterfaceFile::SubClass),
    ("bNumEndpoints", InterfaceFile::Endpoints),
    ("modalias", InterfaceFile::Alias),
    ("uevent", InterfaceFile::Event),
];

/// What `pick` gives of the first device for which it gives something.
fn find<R>(
    facts: &dyn Facts, mut pick: impl FnMut(&Device<'_>) -> Option<Result<R, i32>>,
) -> Result<R, i32> {
    let mut found = None;
    facts.usb_devices(&mut |device| {
        if found.is_none() {
            found = pick(device);
        }
    })?;
    found.unwrap_or(Err(ENOENT))
}

fn at<R>(facts: &dyn Facts, address: u8, pick: impl Fn(&Device<'_>) -> Result<R, i32>) -> Result<R, i32> {
    find(facts, |device| (device.address == address).then(|| pick(device)))
}

/// An interface's descriptor and driver.
type Own = ([u8; 9], Option<&'static str>);

impl Device<'_> {
    fn name(&self) -> Result<String, i32> {
        if self.path.is_empty() {
            return render(format_args!("usb1"));
        }
        render(format_args!("1-{}", self.path))
    }

    /// The ports on the way to it, where a name has a number in any case.
    fn route(&self) -> &str {
        if self.path.is_empty() { "0" } else { self.path }
    }

    fn interface(&self, number: u8) -> Option<&Own> {
        self.interfaces.iter().find(|(raw, _)| raw[2] == number)
    }

    fn interface_name(&self, number: u8) -> Result<String, i32> {
        render(format_args!("1-{}:{}.{number}", self.route(), self.configuration.get(5).unwrap_or(&0)))
    }

    fn word(&self, offset: usize) -> u16 {
        self.descriptors.get(offset..offset + 2).map_or(0, |b| u16::from_le_bytes([b[0], b[1]]))
    }

    fn byte(&self, offset: usize) -> u8 {
        self.descriptors.get(offset).copied().unwrap_or(0)
    }

    /// Whether the device has something to say in `file`.
    fn has(&self, file: File) -> bool {
        match file {
            File::Maker => !self.strings[0].is_empty(),
            File::Name => !self.strings[1].is_empty(),
            File::Serial => !self.strings[2].is_empty(),
            File::Numbers => !self.path.is_empty(),
            _ => true,
        }
    }

    fn write(&self, file: File, out: &mut dyn Write) -> fmt::Result {
        let set = self.configuration;
        match file {
            // Without a configuration these are empty.
            File::Configuration | File::Interfaces | File::Attributes | File::Power if set.len() < 9 => Ok(()),
            File::Configuration => writeln!(out, "{}", set[5]),
            File::Interfaces => writeln!(out, "{:2}", set[4]),
            File::Attributes => writeln!(out, "{:02x}", set[7]),
            // USB 2.0, table 9-10: units of 2 mA, and of 8 at SuperSpeed.
            File::Power => writeln!(out, "{}mA", u16::from(set[8]) * if self.speed >= 5_000_000_000 { 8 } else { 2 }),
            File::Class => writeln!(out, "{:02x}", self.byte(4)),
            File::SubClass => writeln!(out, "{:02x}", self.byte(5)),
            File::Protocol => writeln!(out, "{:02x}", self.byte(6)),
            // An exponent since USB 3.
            File::PacketSize if self.speed >= 5_000_000_000 => writeln!(out, "512"),
            File::PacketSize => writeln!(out, "{}", self.byte(7)),
            File::Configurations => writeln!(out, "{}", self.byte(17)),
            File::Release => writeln!(out, "{:04x}", self.word(12)),
            File::Bus | File::RxLanes | File::TxLanes => writeln!(out, "1"),
            File::Descriptors => Ok(()),
            File::Numbers => writeln!(out, "{}:{}", self.major, self.minor),
            File::Number => writeln!(out, "{}", self.address),
            File::Path => writeln!(out, "{}", self.route()),
            File::Product => writeln!(out, "{:04x}", self.word(10)),
            File::Vendor => writeln!(out, "{:04x}", self.word(8)),
            File::Maker => writeln!(out, "{}", self.strings[0]),
            File::Name => writeln!(out, "{}", self.strings[1]),
            File::Serial => writeln!(out, "{}", self.strings[2]),
            File::Ports => writeln!(out, "{}", self.ports),
            File::Speed if self.speed == 1_500_000 => writeln!(out, "1.5"),
            File::Speed => writeln!(out, "{}", self.speed / 1_000_000),
            File::Event => {
                if self.path.is_empty() {
                    writeln!(out, "DEVTYPE=usb_device")?;
                    self.write_product(out)?;
                    return writeln!(out, "BUSNUM=001\nDEVNUM={:03}", self.address);
                }
                writeln!(out, "MAJOR={}\nMINOR={}\nDEVNAME=bus/usb/001/{:03}", self.major, self.minor, self.address)?;
                writeln!(out, "DEVTYPE=usb_device")?;
                self.write_product(out)?;
                writeln!(out, "BUSNUM=001\nDEVNUM={:03}", self.address)
            }
            File::Version => writeln!(out, "{:2x}.{:02x}", self.byte(3), self.byte(2)),
        }
    }

    fn write_product(&self, out: &mut dyn Write) -> fmt::Result {
        writeln!(out, "PRODUCT={:x}/{:x}/{:x}", self.word(8), self.word(10), self.word(12))?;
        writeln!(out, "TYPE={}/{}/{}", self.byte(4), self.byte(5), self.byte(6))
    }

    fn write_alias(&self, raw: &[u8; 9], out: &mut dyn Write) -> fmt::Result {
        write!(out, "usb:v{:04X}p{:04X}d{:04X}", self.word(8), self.word(10), self.word(12))?;
        write!(out, "dc{:02X}dsc{:02X}dp{:02X}", self.byte(4), self.byte(5), self.byte(6))?;
        writeln!(out, "ic{:02X}isc{:02X}ip{:02X}in{:02X}", raw[5], raw[6], raw[7], raw[2])
    }

    fn write_interface(&self, (raw, driver): &Own, file: InterfaceFile, out: &mut dyn Write) -> fmt::Result {
        match file {
            InterfaceFile::Setting => writeln!(out, "{:2}", raw[3]),
            InterfaceFile::Class => writeln!(out, "{:02x}", raw[5]),
            InterfaceFile::Number => writeln!(out, "{:02x}", raw[2]),
            InterfaceFile::Protocol => writeln!(out, "{:02x}", raw[7]),
            InterfaceFile::SubClass => writeln!(out, "{:02x}", raw[6]),
            InterfaceFile::Endpoints => writeln!(out, "{:02x}", raw[4]),
            InterfaceFile::Alias => self.write_alias(raw, out),
            InterfaceFile::Event => {
                writeln!(out, "DEVTYPE=usb_interface")?;
                if let Some(driver) = driver {
                    writeln!(out, "DRIVER={driver}")?;
                }
                self.write_product(out)?;
                writeln!(out, "INTERFACE={}/{}/{}", raw[5], raw[6], raw[7])?;
                write!(out, "MODALIAS=")?;
                self.write_alias(raw, out)
            }
        }
    }
}

impl Usb {
    pub fn directory(self) -> bool {
        matches!(
            self,
            Self::Buses
                | Self::Bus
                | Self::Index
                | Self::Drivers
                | Self::Driver(_)
                | Self::Devices
                | Self::Device(_)
                | Self::Interface(..)
        )
    }

    pub fn link(self) -> bool {
        matches!(
            self,
            Self::Controller
                | Self::Link(_)
                | Self::InterfaceLink(..)
                | Self::DriverLink(..)
                | Self::Subsystem(_)
                | Self::InterfaceSubsystem(..)
                | Self::InterfaceDriver(..)
        )
    }

    /// Inode numbers above those of the HID devices.
    pub fn inode(self) -> u64 {
        let of = |address: u8, interface: u64, slot: u64| (1 << 53) + (u64::from(address) << 16 | interface << 6 | slot);
        // The device's own slots are those of no interface.
        let own = |address: u8, slot: u64| of(address, 256, slot);
        match self {
            Self::Buses => 0x530,
            Self::Bus => 0x531,
            Self::Index => 0x532,
            Self::Drivers => 0x533,
            Self::Devices => 0x534,
            Self::Controller => 0x535,
            Self::Driver(number) => 0x538 + u64::from(number),
            Self::Device(address) => own(address, 0),
            Self::Link(address) => own(address, 1),
            Self::Subsystem(address) => own(address, 2),
            Self::File(address, file) => own(address, 8 + file as u64),
            Self::Interface(address, number) => of(address, number.into(), 0),
            Self::InterfaceLink(address, number) => of(address, number.into(), 1),
            Self::DriverLink(address, number) => of(address, number.into(), 2),
            Self::InterfaceSubsystem(address, number) => of(address, number.into(), 3),
            Self::InterfaceDriver(address, number) => of(address, number.into(), 4),
            Self::InterfaceFile(address, number, file) => of(address, number.into(), 8 + file as u64),
        }
    }

    pub fn child(self, name: &str, facts: &dyn Facts) -> Option<Self> {
        let device = || find(facts, |d| d.name().is_ok_and(|own| own == name).then_some(Ok(d.address))).ok();
        let interface = |of: Option<u8>, driver: Option<&str>| {
            let pick = |d: &Device<'_>| {
                let own = |(raw, by): &&Own| {
                    (driver.is_none() || driver == *by) && d.interface_name(raw[2]).is_ok_and(|own| own == name)
                };
                let number = d.interfaces.iter().find(own).map(|(raw, _)| raw[2])?;
                of.is_none_or(|of| of == d.address).then_some(Ok((d.address, number)))
            };
            find(facts, pick).ok()
        };
        match self {
            Self::Buses => (name == "usb").then_some(Self::Bus),
            Self::Bus if name == "devices" => Some(Self::Index),
            Self::Bus if name == "drivers" => Some(Self::Drivers),
            Self::Index => {
                device().map(Self::Link).or_else(|| interface(None, None).map(|(a, n)| Self::InterfaceLink(a, n)))
            }
            Self::Drivers => DRIVERS.iter().position(|own| *own == name).map(|at| Self::Driver(at as u8)),
            Self::Driver(at) => interface(None, Some(DRIVERS[usize::from(at)])).map(|(a, n)| Self::DriverLink(a, n)),
            Self::Devices if name == "driver" => at(facts, ROOT, |_| Ok(Self::Controller)).ok(),
            Self::Devices => device().map(Self::Device),
            Self::Device(address) if name == "subsystem" => Some(Self::Subsystem(address)),
            Self::Device(address) => {
                if let Some((_, file)) = FILES.iter().find(|(own, _)| *own == name) {
                    return at(facts, address, |d| Ok(d.has(*file))).ok()?.then_some(Self::File(address, *file));
                }
                interface(Some(address), None).map(|(a, n)| Self::Interface(a, n))
            }
            Self::Interface(address, number) => match name {
                "subsystem" => Some(Self::InterfaceSubsystem(address, number)),
                "driver" => {
                    let driven = |d: &Device<'_>| Ok(d.interface(number).is_some_and(|(_, driver)| driver.is_some()));
                    at(facts, address, driven).ok()?.then_some(Self::InterfaceDriver(address, number))
                }
                _ => INTERFACE_FILES
                    .iter()
                    .find(|(own, _)| *own == name)
                    .map(|(_, file)| Self::InterfaceFile(address, number, *file)),
            },
            _ => None,
        }
    }

    pub fn list(
        self, facts: &dyn Facts, push: &mut dyn FnMut(fmt::Arguments<'_>) -> Result<(), i32>,
    ) -> Result<(), i32> {
        match self {
            Self::Buses => push(format_args!("usb")),
            Self::Bus => ["devices", "drivers"].iter().try_for_each(|name| push(format_args!("{name}"))),
            Self::Drivers => DRIVERS.iter().try_for_each(|name| push(format_args!("{name}"))),
            Self::Index | Self::Devices | Self::Driver(_) => {
                let mut result = Ok(());
                if self == Self::Devices && at(facts, ROOT, |_| Ok(())).is_ok() {
                    push(format_args!("driver"))?;
                }
                facts.usb_devices(&mut |device| {
                    let mut each = || {
                        if !matches!(self, Self::Driver(_)) {
                            push(format_args!("{}", device.name()?))?;
                        }
                        for (raw, driver) in device.interfaces {
                            let listed = match self {
                                Self::Driver(at) => *driver == Some(DRIVERS[usize::from(at)]),
                                _ => self == Self::Index,
                            };
                            if listed {
                                push(format_args!("{}", device.interface_name(raw[2])?))?;
                            }
                        }
                        Ok(())
                    };
                    if result.is_ok() {
                        result = each();
                    }
                })?;
                result
            }
            Self::Device(address) => {
                push(format_args!("subsystem"))?;
                let mut result = Err(ENOENT);
                facts.usb_devices(&mut |device| {
                    if device.address == address {
                        let files = FILES.iter().filter(|(_, file)| device.has(*file));
                        let mut names = files.map(|(name, _)| push(format_args!("{name}")));
                        result = names.try_for_each(|pushed| pushed);
                        for (raw, _) in device.interfaces {
                            result = result
                                .and_then(|()| device.interface_name(raw[2]))
                                .and_then(|name| push(format_args!("{name}")));
                        }
                    }
                })?;
                result
            }
            Self::Interface(address, number) => {
                push(format_args!("subsystem"))?;
                if at(facts, address, |d| Ok(d.interface(number).is_some_and(|(_, driver)| driver.is_some())))? {
                    push(format_args!("driver"))?;
                }
                INTERFACE_FILES.iter().try_for_each(|(name, _)| push(format_args!("{name}")))
            }
            _ => Err(ENOTDIR),
        }
    }

    /// Where a link leads, from the directory it is in.
    pub fn target(self, facts: &dyn Facts) -> Result<String, i32> {
        let home = |d: &Device<'_>, number: u8| {
            render(format_args!("../../../devices/usb/{}/{}", d.name()?, d.interface_name(number)?))
        };
        match self {
            Self::Link(address) => at(facts, address, |d| render(format_args!("../../../devices/usb/{}", d.name()?))),
            Self::InterfaceLink(address, number) => at(facts, address, |d| home(d, number)),
            Self::DriverLink(address, number) => {
                at(facts, address, |d| render(format_args!("../{}", home(d, number)?)))
            }
            Self::Controller => render(format_args!("../../bus/usb/drivers/xhci")),
            Self::Subsystem(_) => render(format_args!("../../../bus/usb")),
            Self::InterfaceSubsystem(..) => render(format_args!("../../../../bus/usb")),
            Self::InterfaceDriver(address, number) => at(facts, address, |d| {
                let driver = d.interface(number).and_then(|(_, driver)| *driver).ok_or(ENOENT)?;
                render(format_args!("../../../../bus/usb/drivers/{driver}"))
            }),
            _ => Err(ENOENT),
        }
    }

    pub fn read(self, facts: &dyn Facts, out: &mut dyn Write) -> Result<(), i32> {
        let (Self::File(address, _) | Self::InterfaceFile(address, ..)) = self else { return Err(EISDIR) };
        // `out` is borrowed for the one device that is found.
        let mut result = Err(ENOENT);
        facts.usb_devices(&mut |device| {
            if device.address == address {
                result = match self {
                    Self::File(_, file) => device.write(file, out).map_err(|_| ENOMEM),
                    Self::InterfaceFile(_, number, file) => match device.interface(number) {
                        Some(own) => device.write_interface(own, file, out).map_err(|_| ENOMEM),
                        None => Err(ENOENT),
                    },
                    _ => Err(EISDIR),
                };
            }
        })?;
        result
    }

    /// The contents of a file that is no text.
    pub fn bytes(self, facts: &dyn Facts) -> Option<Result<Vec<u8>, i32>> {
        let Self::File(address, File::Descriptors) = self else { return None };
        Some(at(facts, address, |device| {
            let mut bytes = Vec::new();
            bytes.try_reserve_exact(device.descriptors.len()).map_err(|_| ENOMEM)?;
            bytes.extend_from_slice(device.descriptors);
            Ok(bytes)
        }))
    }
}
