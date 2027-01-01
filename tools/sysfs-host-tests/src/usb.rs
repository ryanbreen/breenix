//! The devices on the USB in sysfs (`sysfs_usb.rs`): a hub at port 2, and a reader for
//! smart cards behind its port 1.
use super::{list, lookup, machine, read};
use crate::sysfs_layout::{root_descriptors, UsbDevice, ROOT as ROOT_NUMBER};

const HUB: [u8; 18] = [18, 1, 0, 2, 9, 0, 0, 64, 9, 4, 0x55, 0, 0, 1, 1, 2, 3, 1];
const READER: [u8; 18] = [18, 1, 0x10, 1, 0, 0, 0, 8, 0xe6, 8, 0x37, 0x34, 1, 2, 1, 2, 0, 1];
const SET: [u8; 9] = [9, 2, 86, 0, 2, 1, 0, 0xa0, 50];

pub fn devices() -> [UsbDevice<'static>; 3] {
    let hub = UsbDevice {
        address: 3,
        major: 189,
        minor: 2,
        path: "2",
        speed: 480_000_000,
        ports: 8,
        descriptors: &HUB,
        strings: ["Maker", "Hub", "314159"],
        configuration: &SET,
        interfaces: &[([9, 4, 0, 0, 1, 9, 0, 0, 0], Some("hub"))],
    };
    let reader = UsbDevice {
        address: 4,
        minor: 3,
        path: "2.1",
        speed: 12_000_000,
        ports: 0,
        descriptors: &READER,
        strings: ["", "A reader", ""],
        interfaces: &[
            ([9, 4, 0, 0, 3, 0x0b, 0, 0, 0], None),
            ([9, 4, 1, 0, 1, 3, 0, 0, 0], Some("hidraw")),
        ],
        ..hub
    };
    static ROOT: [u8; 43] = root_descriptors(true);
    let root = UsbDevice {
        address: ROOT_NUMBER,
        path: "",
        speed: 5_000_000_000,
        descriptors: &ROOT,
        strings: ["Maker", "Controller", "0000:00:02.0"],
        configuration: ROOT.split_at(18).1,
        interfaces: &[([9, 4, 0, 0, 1, 9, 0, 0, 0], None)],
        ..hub
    };
    [root, hub, reader]
}

#[test]
fn a_device_says_what_programs_look_for() {
    let facts = &machine();
    assert_eq!(list("/sys/bus", facts), ["usb", "ata"]);
    assert_eq!(list("/sys/bus/usb/devices", facts), ["usb1", "1-0:1.0", "1-2", "1-2:1.0", "1-2.1", "1-2.1:1.0", "1-2.1:1.1"]);
    let home = "/sys/devices/usb/1-2.1";
    let file = |name: &str| read(&format!("{home}/{name}"), facts);
    for (name, text) in [
        ("idVendor", "08e6\n"),
        ("idProduct", "3437\n"),
        ("bcdDevice", "0201\n"),
        ("version", " 1.10\n"),
        ("busnum", "1\n"),
        ("devnum", "4\n"),
        ("devpath", "2.1\n"),
        ("dev", "189:3\n"),
        ("speed", "12\n"),
        ("product", "A reader\n"),
        ("bNumInterfaces", " 2\n"),
        ("bConfigurationValue", "1\n"),
        ("bMaxPower", "100mA\n"),
        ("bmAttributes", "a0\n"),
        ("1-2.1:1.0/bInterfaceClass", "0b\n"),
        ("1-2.1:1.0/bNumEndpoints", "03\n"),
        ("1-2.1:1.1/bInterfaceNumber", "01\n"),
        ("1-2.1:1.1/modalias", "usb:v08E6p3437d0201dc00dsc00dp00ic03isc00ip00in01\n"),
    ] {
        assert_eq!(file(name), text, "{name}");
    }
    assert!(file("uevent").contains("DEVNAME=bus/usb/001/004\nDEVTYPE=usb_device\nPRODUCT=8e6/3437/201\n"));
    assert_eq!(read("/sys/devices/usb/1-2/maxchild", facts), "8\n");
    // The controller's ports are a hub that is no device, so it has no node.
    for (name, text) in [("devnum", "0\n"), ("devpath", "0\n"), ("idVendor", "1d6b\n"), ("idProduct", "0003\n"),
        ("version", " 3.00\n"), ("bDeviceClass", "09\n"), ("speed", "5000\n"), ("maxchild", "8\n")] {
        assert_eq!(read(&format!("/sys/devices/usb/usb1/{name}"), facts), text, "{name}");
    }
    assert_eq!(lookup("/sys/devices/usb/usb1/dev", facts), None);
    assert!(!read("/sys/devices/usb/usb1/uevent", facts).contains("DEVNAME"));
    // It names no maker, and has no serial number.
    let names = list(home, facts);
    for name in ["manufacturer", "serial"] {
        assert!(!names.iter().any(|own| own == name));
        assert_eq!(lookup(&format!("{home}/{name}"), facts), None);
    }
    // The descriptors are given as they are.
    assert_eq!(lookup(&format!("{home}/descriptors"), facts).unwrap().bytes(facts), Some(Ok(READER.to_vec())));
}

#[test]
fn each_name_of_the_usb_is_there_and_each_link_leads_to_a_directory() {
    let facts = &machine();
    let mut inodes = Vec::new();
    let mut open = vec!["/sys/bus".to_string(), "/sys/devices/usb".to_string()];
    let mut links = 0;
    while let Some(dir) = open.pop() {
        for name in list(&dir, facts) {
            let path = format!("{dir}/{name}");
            let node = lookup(&path, facts).unwrap_or_else(|| panic!("{path}"));
            inodes.push(node.inode());
            if node.link() {
                links += 1;
                let mut parts: Vec<&str> = dir.split('/').collect();
                let target = node.target(facts).unwrap();
                for part in target.split('/') {
                    if part == ".." { parts.pop().unwrap(); } else { parts.push(part) }
                }
                let end = lookup(&parts.join("/"), facts);
                assert!(end.is_some_and(|node| node.directory()), "{path} -> {target}");
            } else if node.directory() {
                open.push(path);
            }
        }
    }
    // Three devices and four interfaces, each with its link and `subsystem`, two drivers,
    // linked both ways, the controller's, and the disk's on its own bus.
    assert_eq!(links, 7 + 7 + 2 + 2 + 1 + 1);
    let all = inodes.len();
    inodes.sort_unstable();
    inodes.dedup();
    assert_eq!(inodes.len(), all);
    // An interface is in its own device alone, and at its own driver.
    assert_eq!(lookup("/sys/devices/usb/1-2/1-2.1:1.0", facts), None);
    assert_eq!(lookup("/sys/bus/usb/drivers/hub/1-2.1:1.1", facts), None);
    assert_eq!(lookup("/sys/devices/usb/1-2.1/1-2.1:1.0/driver", facts), None);
}
