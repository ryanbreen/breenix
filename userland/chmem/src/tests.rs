//! The suite drives chmem over fixture trees as root; these run the same
//! trees unprivileged, and check what each change writes.
use super::*;

/// A sysfs tree of 128 MiB blocks, removed when dropped.
struct Tree(PathBuf);

impl Tree {
    /// A block for each `(state, valid_zones)`.
    fn new(name: &str, blocks: &[(&str, Option<&str>)]) -> Self {
        let root = std::env::temp_dir().join(format!("chmem-{name}-{}", std::process::id()));
        let memory = root.join(MEMORY.trim_start_matches('/'));
        for (n, (state, zones)) in blocks.iter().enumerate() {
            let dir = memory.join(format!("memory{n}"));
            fs::create_dir_all(&dir).unwrap();
            fs::write(dir.join("state"), state).unwrap();
            if let Some(zones) = zones {
                fs::write(dir.join("valid_zones"), zones).unwrap();
            }
        }
        if !blocks.is_empty() {
            fs::write(memory.join("block_size_bytes"), "8000000\n").unwrap();
        }
        Tree(root)
    }

    /// The states, with the bytes a longer old state leaves cut off: sysfs
    /// takes each write whole, and a plain file does not.
    fn states(&self) -> Vec<String> {
        let memory = self.0.join(MEMORY.trim_start_matches('/'));
        (0..4)
            .map_while(|n| fs::read_to_string(memory.join(format!("memory{n}/state"))).ok())
            .collect()
    }

    fn go(&self, line: &str) -> (u8, String, String) {
        let args: Vec<OsString> = line.split(' ').map(Into::into).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = run(&args, &self.0, &mut out, &mut err);
        (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
    }
}

impl Drop for Tree {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_size_enables_from_the_lowest_block_and_disables_from_the_highest() {
    let tree = Tree::new("size", &[("offline", None), ("online", None), ("offline", None), ("offline", None)]);
    let (status, out, err) = tree.go("-v -e 256m");
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(
        out,
        "Memory Block 0 (0x0000000000000000-0x0000000007ffffff) enabled\n\
         Memory Block 2 (0x0000000010000000-0x0000000017ffffff) enabled\n"
    );
    assert_eq!(tree.states(), ["onlinee", "online", "onlinee", "offline"]);
    let tree = Tree::new("down", &[("online", None), ("online", None), ("online", None)]);
    assert_eq!(tree.go("-d 128"), (0, String::new(), String::new()));
    assert_eq!(tree.states(), ["online", "online", "offline"]);
}

#[test]
fn the_zone_chooses_what_is_written() {
    let zones = [("offline", Some("Normal Movable\n")), ("offline", Some("Normal\n")), ("offline", Some("none\n"))];
    let tree = Tree::new("zone", &zones);
    assert_eq!(tree.go("-e 128m").0, 0);
    assert_eq!(tree.states()[0], "online_movable");
    let tree = Tree::new("kernel", &zones);
    assert_eq!(tree.go("-e -z normal -b 0-1").0, 0);
    assert_eq!(tree.states(), ["online_kernel", "online_kernel", "offline"]);
    let (status, _, err) = tree.go("-e -z Movable -b 2");
    assert_eq!(status, 1);
    assert_eq!(err, "chmem: Memory Block 2 (0x0000000010000000-0x0000000017ffffff) enable failed: Zone mismatch\n");
}

#[test]
fn a_range_without_both_ends_changes_nothing() {
    // The reference takes the end that is there for a size or a block.
    let tree = Tree::new("ends", &[("online", None), ("online", None), ("offline", None)]);
    for (options, range) in [
        ("-d", "0x08000000-"),
        ("-d --", "-0x08000000"),
        ("-d -b", "1-"),
        ("-d -b --", "-1"),
        ("-e -b", "0--2"),
        ("-d -b --", "-"),
    ] {
        let expected = (1, String::new(), format!("chmem: Invalid parameter: {range}\n"));
        assert_eq!(tree.go(&format!("{options} {range}")), expected);
    }
    assert_eq!(tree.states(), ["online", "online", "offline"]);
}

#[test]
fn a_zone_takes_offline_only_blocks_known_to_be_in_it() {
    // The reference ignores the zone when the first block has no valid_zones.
    let first = [("online", None), ("online", Some("Normal\n"))];
    let tree = Tree::new("first", &first);
    let none = "chmem: Could only disable 0B of memory\n";
    assert_eq!(tree.go("-v -d -z DMA32 128"), (1, String::new(), none.into()));
    let (status, out, err) = tree.go("-v -d -z DMA32 -b 0-1");
    assert_eq!((status, out.as_str(), err.matches("disable failed: Zone mismatch\n").count()), (1, "", 2));
    assert_eq!(tree.states(), ["online", "online"]);
    // The blocks that are known to be in the zone still go.
    assert_eq!(tree.go("-d -z Normal 256").0, PARTIAL);
    assert_eq!(tree.states(), ["online", "offline"]);
    // No block has the file.
    let tree = Tree::new("unknown", &[("online", None), ("online", None)]);
    assert_eq!(tree.go("-d -z Normal 128"), (1, String::new(), none.into()));
    assert_eq!(tree.states(), ["online", "online"]);
}

#[test]
fn part_of_the_memory_is_status_64_and_none_is_1() {
    let tree = Tree::new("part", &[("offline", None), ("offline", None)]);
    let (status, _, err) = tree.go("-e 1g");
    assert_eq!((status, err.as_str()), (64, "chmem: Could only enable 256M of memory\n"));
    let tree = Tree::new("none", &[("online", None)]);
    let (status, _, err) = tree.go("-e 1g");
    assert_eq!((status, err.as_str()), (1, "chmem: Could only enable 0B of memory\n"));
    // A range counts the blocks that were there already, and one that does
    // not exist is left out without a message.
    assert_eq!(tree.go("-v -e -b 0-1"), (64, "Memory Block 0 (0x0000000000000000-0x0000000007ffffff) already enabled\n".into(), String::new()));
}

#[test]
fn help_and_version_need_no_memory_blocks() {
    let tree = Tree::new("empty", &[]);
    assert!(tree.go("--help").1.starts_with("Usage: chmem"));
    assert_eq!(tree.go("-V").1, concat!("chmem (Wonderland) ", env!("CARGO_PKG_VERSION"), "\n"));
    let missing = "chmem: Failed to read /sys/devices/system/memory: No such file or directory\n";
    assert_eq!(tree.go("-e 1g"), (1, String::new(), missing.into()));
    assert_eq!(tree.go("--bogus"), (1, String::new(), missing.into()));
}

#[test]
fn a_missing_size_is_named_as_empty() {
    // The reference ends on a signal here.
    let tree = Tree::new("operand", &[("online", None)]);
    assert_eq!(tree.go("-e ").2, "chmem: Failed to parse size: '': Invalid argument\n");
    assert_eq!(tree.go("-e").2, "chmem: bad usage\nTry 'chmem --help' for more information.\n");
}
