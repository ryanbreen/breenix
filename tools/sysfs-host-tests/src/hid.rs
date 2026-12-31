//! The HID devices in sysfs (`sysfs_hid.rs`): a security key, and a tablet that was
//! plugged in as the third since the boot.
use super::{list, lookup, machine, read};
use crate::sysfs_layout::HidDevice;

pub fn devices() -> [HidDevice<'static>; 2] {
    let key = HidDevice {
        instance: 1,
        major: 241,
        minor: 0,
        vendor: 0x1050,
        product: 0x407,
        name: "Maker Key",
        place: "usb-xhci-2/input1",
        serial: "",
        descriptor: &[6, 0xd0, 0xf1, 9, 1, 0xff, 0],
    };
    [key, HidDevice { instance: 3, minor: 1, vendor: 0x627, product: 1, name: "", serial: "42", ..key }]
}

#[test]
fn a_node_leads_to_its_device_and_its_descriptor() {
    let facts = &machine();
    assert_eq!(list("/sys/class/hidraw", facts), ["hidraw0", "hidraw1"]);
    assert_eq!(list("/sys/devices/hid", facts), ["0003:1050:0407.0001", "0003:0627:0001.0003"]);
    let home = "/sys/devices/hid/0003:0627:0001.0003";
    let node = format!("{home}/hidraw/hidraw1");
    let target = |path: &str| lookup(path, facts).unwrap().target(facts).unwrap();
    assert_eq!(target("/sys/class/hidraw/hidraw1"), format!("../../{}", node.strip_prefix("/sys/").unwrap()));
    assert_eq!(target(&format!("{node}/device")), "../..");
    let up = node.matches('/').count() - 1;
    assert_eq!(target(&format!("{node}/subsystem")), format!("{}class/hidraw", "../".repeat(up)));
    assert_eq!(read(&format!("{node}/dev"), facts), "241:1\n");
    assert_eq!(read(&format!("{node}/uevent"), facts), "MAJOR=241\nMINOR=1\nDEVNAME=hidraw1\n");
    assert_eq!(
        read(&format!("{home}/uevent"), facts),
        "HID_ID=0003:00000627:00000001\nHID_NAME=\nHID_PHYS=usb-xhci-2/input1\nHID_UNIQ=42\n"
    );
    // The descriptor is no text, and is given as it is.
    let descriptor = lookup(&format!("{home}/report_descriptor"), facts).unwrap();
    assert_eq!(descriptor.bytes(facts), Some(Ok(devices()[1].descriptor.to_vec())));
    assert_eq!(descriptor.mode(), 0o100444);
    for dir in [home, &node, &format!("{home}/hidraw")] {
        for name in list(dir, facts) {
            assert!(lookup(&format!("{dir}/{name}"), facts).is_some(), "{dir}/{name}");
        }
    }
    // Another device's node is not in this one, and a name has one spelling.
    assert_eq!(lookup(&format!("{home}/hidraw/hidraw0"), facts), None);
    assert_eq!(lookup("/sys/devices/hid/0003:1050:0407.1", facts), None);
}
