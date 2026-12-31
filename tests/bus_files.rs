extern crate alloc;
#[allow(dead_code)] // tests/usb_programs.rs has the rest.
#[path = "../kernel/src/drivers/usb_config.rs"]
mod usb_config;
#[allow(dead_code)]
#[path = "../kernel/src/drivers/usb_inventory.rs"]
mod usb_inventory;
// The host exercises only the formatting API used by the bus files.
#[path = "../kernel/src/fs/procfs/bus.rs"]
mod bus;
#[allow(dead_code)]
#[path = "../kernel/src/fs/procfs/text.rs"]
pub mod text;

use bus::Node;
use usb_inventory::UsbDevice;

fn inventory() -> UsbDevice {
    let mut d = UsbDevice::new(7, usb_config::Path::root(4).under(3).unwrap(), 2, 12_000_000);
    d.raw.extend_from_slice(&[
        18, 1, 0, 2, 0, 0, 0, 8, 0x34, 0x12, 0x78, 0x56, 0, 1, 1, 0, 0, 2,
    ]);
    d.raw.extend_from_slice(&[
        9, 2, 25, 0, 1, 1, 0, 128, 10, 9, 4, 0, 0, 1, 3, 1, 1, 0, 7, 5, 0x81, 3, 8, 0, 10,
    ]);
    d.raw.extend_from_slice(&[9, 2, 9, 0, 0, 2, 0, 128, 25]);
    d.strings[0] = usb_inventory::decode(&[8, 3, 65, 0, 10, 0, 66, 0]).unwrap().unwrap();
    d.active = 1;
    d.drivers.push((0, "keyboard"));
    d
}

mod drivers {
    pub mod pci {
        pub struct Device {
            pub bus: u8,
            pub device: u8,
            pub function: u8,
            pub driver: Option<&'static str>,
        }
        pub fn inventory<T>(f: impl FnOnce(&[Device]) -> T) -> T {
            f(&[Device {
                bus: 10,
                device: 31,
                function: 7,
                driver: Some("xhci"),
            }])
        }
        pub fn pci_read_config_dword(bus: u8, dev: u8, func: u8, offset: u8) -> u32 {
            assert_eq!((bus, dev, func), (10, 31, 7));
            u32::from_le_bytes([offset, offset + 1, offset + 2, offset + 3])
        }
    }
    pub mod xhci {
        use crate::UsbDevice;
        use std::sync::Arc;
        pub fn usb_device(addr: u8) -> Option<Arc<UsbDevice>> {
            (addr == 7).then(|| Arc::new(crate::inventory()))
        }
    }
}

#[test]
fn pci_enumerated_functions_and_access() {
    assert_eq!(bus::list("/proc/bus/pci").unwrap().unwrap(), ["0a"]);
    assert_eq!(bus::list("/proc/bus/pci/0a").unwrap().unwrap(), ["1f.7"]);
    for bad in [
        "devices",
        "0a/1f.6",
        "0a/1f.8",
        "0a/1f.07",
        "0a/20.0",
        "0a/1f.7/extra",
    ] {
        assert!(bus::lookup(&format!("/proc/bus/pci/{bad}")).is_none());
    }
    let config = bus::lookup("/proc/bus/pci/0a/1f.7").unwrap();
    assert!(!config.directory());
    assert_eq!(config.read(false).unwrap(), (0u8..64).collect::<Vec<_>>());
    assert_eq!(config.read(true).unwrap(), (0u8..=255).collect::<Vec<_>>());
    assert_eq!(Node::Drivers.read(false).unwrap(), b"0a:1f.7 xhci\n");
}

#[test]
fn usb_order_and_safe_strings() {
    assert_eq!(bus::list("/dev/bus/usb/001").unwrap().unwrap(), ["007"]);
    let device = bus::lookup("/dev/bus/usb/001/007").unwrap();
    assert_ne!(device.inode(), Node::DevBus.inode());
    assert!(matches!(device, Node::Descriptors(7)));
    let text = String::from_utf8(
        bus::lookup("/proc/bus/usb/devices")
            .unwrap()
            .read(false)
            .unwrap(),
    )
    .unwrap();
    for field in [
        "Bus=01 Lev=02 Prnt=02 Port=02",
        "Dev#=  7",
        "Ver= 2.00",
        "Vendor=1234 ProdID=5678",
        "Manufacturer=A?B",
        "C:*",
        "Driver=keyboard",
        "Ad=81(I)",
        "Cfg#= 2",
    ] {
        assert!(text.contains(field), "{field}: {text}");
    }
    assert!(usb_inventory::decode(&[5, 3, 65, 0, 5]).unwrap().is_none());
    assert!(usb_inventory::decode(&[6, 3, 65, 0]).unwrap().is_none());
}
