//! What the firmware says of the machine in sysfs (`sysfs_dmi.rs`).
use super::{list, lookup, machine, read};
use crate::sysfs_layout::DmiTable;

/// A BIOS, a system without a family in its older and shorter structure, a chassis with a lock, and
/// the end.
pub fn table() -> Option<DmiTable> {
    let mut bytes = vec![0, 0x18, 0, 0, 1, 2, 0, 0, 3, 0];
    bytes.resize(0x14, 0);
    bytes.extend([1, 4, 0xff, 0xff]);
    bytes.extend(b"Maker\x002.1\x0008/12/2026\0\0");
    bytes.extend([1, 0x19, 1, 0, 1, 2, 0, 3]);
    bytes.extend([0x33, 0x22, 0x11, 0, 0x55, 0x44, 0x77, 0x66, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff, 6]);
    bytes.extend(b"A: B  \0Box One\0S-1\0\0");
    bytes.extend([3, 9, 2, 0, 0, 0x97, 0, 0, 0, 0, 0]);
    bytes.extend([127, 4, 3, 0, 0, 0]);
    DmiTable::new(bytes.into())
}

#[test]
fn the_firmware_names_the_machine_and_root_alone_reads_its_numbers() {
    let mut facts = machine();
    let home = "/sys/devices/virtual/dmi/id";
    for (name, text) in [
        ("bios_vendor", "Maker\n"),
        ("bios_date", "08/12/2026\n"),
        ("bios_release", "1.4\n"),
        ("sys_vendor", "A: B\n"),
        ("product_name", "Box One\n"),
        ("product_version", "\n"),
        ("product_serial", "S-1\n"),
        ("product_uuid", "00112233-4455-6677-8899-aabbccddeeff\n"),
        ("chassis_type", "23\n"),
        ("modalias", "dmi:bvnMaker:bvr2.1:bd08/12/2026:br1.4:svnAB:pnBoxOne:pvr:cvn:ct23:cvr:\n"),
    ] {
        assert_eq!(read(&format!("{home}/{name}"), &facts), text, "{name}");
        let private = name.ends_with("serial") || name.ends_with("uuid");
        let mode = lookup(&format!("{home}/{name}"), &facts).unwrap().mode();
        assert_eq!(mode, if private { 0o100400 } else { 0o100444 }, "{name}");
    }
    // No controller, no family, and no board.
    for name in ["ec_firmware_release", "product_family", "board_name"] {
        assert_eq!(lookup(&format!("{home}/{name}"), &facts), None, "{name}");
        assert!(!list(home, &facts).contains(&name.to_string()));
    }
    let link = lookup("/sys/class/dmi/id", &facts).unwrap();
    assert!(link.link());
    assert_eq!(link.target(&facts).unwrap(), "../../devices/virtual/dmi/id");
    facts.dmi = None;
    assert_eq!(lookup("/sys/class/dmi", &facts), None);
    assert!(!list("/sys/class", &facts).contains(&"dmi".to_string()));
}

/// A table that is cut off has what is whole of it.
#[test]
fn a_broken_table_is_read_to_its_last_whole_structure() {
    assert!(DmiTable::new(vec![0, 0x18, 0, 0].into()).is_none());
    assert!(DmiTable::new(vec![].into()).is_none());
    assert!(DmiTable::new(vec![1, 4, 0, 0, 0, 0, 2, 60].into()).is_some());
}
