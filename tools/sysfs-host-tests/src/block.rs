//! The block devices in sysfs (`sysfs_block.rs`): a disk with two partitions,
//! and a loop device.
use super::*;
use crate::sysfs_layout::{Attached, BlockAbout, BlockDevice, BlockNumber};

const DISK: BlockNumber = BlockNumber { major: 8, minor: 0 };
const LOOP: BlockNumber = BlockNumber { major: 7, minor: 3 };

pub fn devices(each: &mut dyn FnMut(&BlockDevice<'_>)) {
    let disk = |name, number, disk, partition, start, size| BlockDevice {
        name,
        number,
        disk,
        partition,
        start,
        size,
        read_only: number == LOOP,
        sector: 4096,
        read_ahead_kb: 2048,
        physical: 8192,
        least: 16384,
        best: 65536,
        misalignment: start as u32 * 512 % 8192,
        most: 256 << 10,
        about: (disk == DISK).then_some(BlockAbout {
            bus: "ata",
            turns: Some(true),
            vendor: "",
            model: "Fast Disk 1",
            revision: "1.07",
            serial: "S-7",
        }),
        sequence: u64::from(number.major),
        stat: (number != LOOP).then(|| core::array::from_fn(|at| at as u64)),
        attached: (number == LOOP).then_some(Attached {
            file: &|| Ok(b"/home/a/disk \xff.img".to_vec()),
            offset: 512,
            size_limit: 8192,
            autoclear: true,
            scan: true,
        }),
    };
    let part = |minor| BlockNumber { major: 259, minor };
    each(&disk("disk0", DISK, DISK, None, 0, 1000));
    each(&disk("disk0p1", part(1), DISK, Some(1), 40, 200));
    each(&disk("disk0p5", part(5), DISK, Some(5), 240, 600));
    each(&disk("loop3", LOOP, LOOP, None, 0, 16));
}

/// Follow the link `path` names, as a pathname walk does.
fn follow(path: &str, facts: &Fixture) -> String {
    let node = lookup(path, facts).unwrap_or_else(|| panic!("{path} missing"));
    assert!(node.link() && !node.directory(), "{path}");
    assert_eq!(node.mode(), 0o120777, "{path}");
    let mut parts: Vec<&str> = path.split('/').collect();
    parts.pop();
    let target = node.target(facts).unwrap();
    for part in target.split('/') {
        match part {
            ".." => drop(parts.pop()),
            name => parts.push(name),
        }
    }
    parts.join("/")
}

#[test]
fn each_index_leads_to_the_one_directory_of_a_device() {
    let facts = machine();
    assert_eq!(list("/sys/class/block", &facts), ["disk0", "disk0p1", "disk0p5", "loop3"]);
    assert_eq!(list("/sys/block", &facts), ["disk0", "loop3"], "whole devices alone");
    assert_eq!(list("/sys/dev/block", &facts), ["8:0", "259:1", "259:5", "7:3"]);
    assert_eq!(list("/sys/devices/block", &facts), ["disk0", "loop3"]);
    for (link, home) in [
        ("/sys/class/block/disk0", "/sys/devices/block/disk0"),
        ("/sys/class/block/disk0p5", "/sys/devices/block/disk0/disk0p5"),
        ("/sys/block/loop3", "/sys/devices/block/loop3"),
        ("/sys/dev/block/259:1", "/sys/devices/block/disk0/disk0p1"),
        ("/sys/devices/block/disk0/subsystem", "/sys/class/block"),
        ("/sys/devices/block/disk0/disk0p1/subsystem", "/sys/class/block"),
        ("/sys/devices/block/disk0/device/subsystem", "/sys/bus/ata"),
        ("/sys/bus/ata/devices/disk0", "/sys/devices/block/disk0/device"),
    ] {
        assert_eq!(follow(link, &facts), home, "{link}");
        assert!(lookup(home, &facts).unwrap().directory(), "{home}");
    }
    for missing in ["class/block/disk1", "block/disk0p1", "dev/block/8:1", "dev/block/08:0", "dev/block/8", "devices/block/disk0p1"] {
        assert_eq!(lookup(&format!("/sys/{missing}"), &facts), None, "{missing}");
    }
}

#[test]
fn a_device_has_the_files_that_are_true_of_it() {
    let facts = machine();
    let disk = "/sys/devices/block/disk0";
    assert_eq!(list(disk, &facts), ["dev", "size", "ro", "stat", "alignment_offset", "diskseq", "serial", "queue", "device", "disk0p1", "disk0p5", "subsystem"]);
    let part = format!("{disk}/disk0p5");
    assert_eq!(list(&part, &facts), ["dev", "size", "ro", "stat", "start", "partition", "alignment_offset", "subsystem"]);
    assert_eq!(list("/sys/devices/block/loop3", &facts), ["dev", "size", "ro", "alignment_offset", "diskseq", "queue", "loop", "subsystem"]);
    let file = |name: &str| read(&format!("{part}/{name}"), &facts);
    assert_eq!([file("dev"), file("size"), file("ro"), file("start"), file("partition")], ["259:5\n", "600\n", "0\n", "240\n", "5\n"]);
    assert_eq!(file("stat").split_whitespace().count(), 17);
    assert_eq!(read("/sys/devices/block/loop3/ro", &facts), "1\n");
    assert_eq!([read(&format!("{disk}/alignment_offset"), &facts), file("alignment_offset")], ["0\n", "0\n"]);
    assert_eq!(read(&format!("{disk}/disk0p1/alignment_offset"), &facts), "4096\n");
    let queue = format!("{disk}/queue");
    let limits: Vec<String> = list(&queue, &facts).iter().map(|name| read(&format!("{queue}/{name}"), &facts)).collect();
    assert_eq!(limits, ["4096\n", "2048\n", "8192\n", "16384\n", "65536\n", "256\n", "256\n", "none\n", "1\n"]);
    // What the disk does not say has no file.
    assert!(!list("/sys/devices/block/loop3/queue", &facts).contains(&"rotational".into()));
    assert_eq!([read(&format!("{disk}/serial"), &facts), read(&format!("{disk}/diskseq"), &facts)], ["S-7", "8\n"]);
    assert_eq!(list(&format!("{disk}/device"), &facts), ["subsystem", "model", "rev"]);
    assert_eq!(read(&format!("{disk}/device/model"), &facts), "Fast Disk 1\n");
    assert_eq!(read(&format!("{disk}/device/rev"), &facts), "1.07\n");
    let attached = "/sys/devices/block/loop3/loop";
    let names = list(attached, &facts);
    assert_eq!(names, ["backing_file", "offset", "sizelimit", "autoclear", "partscan", "dio"]);
    let values: Vec<String> = names.iter().map(|name| read(&format!("{attached}/{name}"), &facts)).collect();
    assert_eq!(values, ["/home/a/disk \u{fffd}.img\n", "512\n", "8192\n", "1\n", "1\n", "0\n"]);
    for missing in ["disk0/device/vendor", "disk0/disk0p1/device", "loop3/device", "disk0/loop", "disk0/start", "disk0/disk0p1/diskseq", "disk0/disk0p1/serial", "loop3/serial", "loop3/queue/rotational", "disk0/partition", "disk0/disk0p1/queue", "loop3/stat", "disk0/disk0p2"] {
        assert_eq!(lookup(&format!("/sys/devices/block/{missing}"), &facts), None, "{missing}");
    }
}
