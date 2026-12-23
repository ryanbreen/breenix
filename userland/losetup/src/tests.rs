//! What a capture cannot show: a loop device belongs to the whole machine, so
//! no suite may set one up. These tests lay out /sys and /dev in a directory
//! and put a fake driver behind them. The expected lines are util-linux
//! 2.41.5's losetup's, observed as a black box.
use super::*;
use std::collections::BTreeMap;

// errno(3): the same numbers on every host here.
const ENXIO: i32 = 6;
const EBUSY: i32 = 16;

fn error<T>(errno: i32) -> io::Result<T> {
    Err(io::Error::from_raw_os_error(errno))
}

/// Loop devices 0 to 3, and what each is attached to.
struct Fake {
    root: PathBuf,
    attached: BTreeMap<u32, Status>,
    /// Free devices to offer that another process has just taken.
    taken: u32,
    calls: Vec<String>,
}

impl Fake {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("losetup-{name}-{}", std::process::id()));
        for n in 0..4 {
            fs::create_dir_all(root.join(format!("sys/block/loop{n}/queue"))).unwrap();
            fs::write(root.join(format!("sys/block/loop{n}/dev")), format!("7:{n}\n")).unwrap();
            fs::write(root.join(format!("sys/block/loop{n}/ro")), "0\n").unwrap();
            fs::write(root.join(format!("sys/block/loop{n}/queue/logical_block_size")), "512\n").unwrap();
        }
        fs::create_dir_all(root.join("dev")).unwrap();
        for n in 0..3 {
            fs::write(root.join(format!("dev/loop{n}")), "").unwrap();
        }
        fs::write(root.join("img"), vec![0; 8192]).unwrap();
        fs::write(root.join("odd"), vec![0; 1000]).unwrap();
        fs::write(root.join("tiny"), vec![0; 100]).unwrap();
        // The commands name files by paths that other tests cannot change.
        let root = fs::canonicalize(root).unwrap();
        Self { root, attached: BTreeMap::new(), taken: 0, calls: Vec::new() }
    }
    fn number(&self, device: &Path) -> io::Result<u32> {
        // The directory of a relative path has no devices.
        let node = self.root.join(device.strip_prefix("/").map_err(|_| io::ErrorKind::NotFound)?);
        fs::metadata(node)?;
        number(device).map(|(_, n)| n).ok_or_else(|| io::Error::from_raw_os_error(25))
    }
    /// The status of an attached device.
    fn held(&mut self, device: &Path) -> io::Result<&mut Status> {
        let n = self.number(device)?;
        self.attached.get_mut(&n).ok_or_else(|| io::Error::from_raw_os_error(ENXIO))
    }
    /// Run a command line in which `@` stands for the test's directory.
    fn call(&mut self, line: &str) -> (u8, String, String) {
        let root = self.root.clone();
        let home = root.to_str().unwrap().to_owned();
        let args: Vec<OsString> = line.split_whitespace().map(|word| word.replace('@', &home).into()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = run(&args, &root, self, &mut out, &mut err);
        let text = |bytes| String::from_utf8(bytes).unwrap().replace(&home, "@");
        (status, text(out), text(err))
    }
    fn output(&mut self, line: &str) -> String {
        let (status, out, err) = self.call(line);
        assert_eq!((status, err.as_str()), (0, ""), "{line}");
        out
    }
    fn message(&mut self, line: &str) -> String {
        let (status, out, err) = self.call(line);
        assert_eq!((status, out.as_str()), (1, ""), "{line}");
        err
    }
}
impl Drop for Fake {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Kernel for Fake {
    fn status(&mut self, device: &Path) -> io::Result<Status> {
        self.held(device).cloned()
    }
    fn attach(&mut self, device: &Path, file: &Path, setup: &Setup) -> Result<(), Refused> {
        let node = fs::metadata(file).map_err(Refused::Open)?;
        let n = self.number(device).map_err(Refused::Open)?;
        self.calls.push(format!("attach {n} sector={} flags={}", setup.sector_size, setup.flags));
        if self.attached.contains_key(&n) || self.taken > 0 {
            self.taken = self.taken.saturating_sub(1);
            return error(EBUSY).map_err(Refused::Attach);
        }
        let status = Status {
            device: node.dev(),
            inode: node.ino(),
            offset: setup.offset,
            size_limit: setup.size_limit,
            flags: setup.flags,
            reference: setup.reference.clone(),
        };
        self.attached.insert(n, status);
        let sys = self.root.join(format!("sys/block/loop{n}"));
        fs::create_dir_all(sys.join("loop")).unwrap();
        let flag = |flag| u64::from(setup.flags & flag != 0);
        for (name, value) in [
            ("offset", setup.offset),
            ("sizelimit", setup.size_limit),
            ("autoclear", 0),
            ("partscan", flag(loopdev::PARTSCAN)),
            ("dio", flag(loopdev::DIRECT_IO)),
            ("../ro", flag(loopdev::READ_ONLY)),
        ] {
            fs::write(sys.join("loop").join(name), format!("{value}\n")).unwrap();
        }
        fs::write(sys.join("loop/backing_file"), format!("{}\n", file.display())).unwrap();
        Ok(())
    }
    fn detach(&mut self, device: &Path) -> io::Result<()> {
        self.held(device)?;
        let n = self.number(device)?;
        self.attached.remove(&n);
        fs::remove_dir_all(self.root.join(format!("sys/block/loop{n}/loop")))
    }
    fn refresh_size(&mut self, device: &Path) -> io::Result<()> {
        self.held(device)?;
        self.calls.push("refresh".into());
        Ok(())
    }
    fn set_sector_size(&mut self, device: &Path, bytes: u64) -> io::Result<()> {
        self.held(device)?;
        self.calls.push(format!("sector {bytes}"));
        if bytes.is_power_of_two() { Ok(()) } else { error(22) }
    }
    fn set_direct_io(&mut self, device: &Path, on: bool) -> io::Result<()> {
        self.held(device)?;
        self.calls.push(format!("direct {on}"));
        Ok(())
    }
    fn free_device(&mut self) -> io::Result<u32> {
        Ok((0..).find(|n| !self.attached.contains_key(n)).unwrap())
    }
    fn add_device(&mut self, _: u32) -> io::Result<()> {
        error(17)
    }
}

#[test]
fn a_device_shows_its_file_until_it_is_detached() {
    let mut fake = Fake::new("life");
    assert_eq!(fake.output("-f"), "/dev/loop0\n");
    assert_eq!(fake.output("-f --show @/img"), "/dev/loop0\n");
    assert_eq!(fake.output("-r -P --direct-io -b 4096 -o 512 --sizelimit 4K --loop-ref mine loop2 @/img"), "");
    assert_eq!(fake.calls, ["attach 0 sector=0 flags=0", "attach 2 sector=4096 flags=25"]);
    assert_eq!(
        fake.output("-l -n"),
        "/dev/loop0     0     0 0 0 @/img 0  512\n/dev/loop2  4096   512 0 1 @/img 1  512\n"
    );
    assert!(fake.output("").starts_with("NAME       SIZELIMIT OFFSET AUTOCLEAR RO BACK-FILE "));
    assert_eq!(fake.output("-n -O NAME,REF,PARTSCAN,MAJ:MIN,MAJ,MIN loop2"), "/dev/loop2 mine 1   7:2   7 2\n");
    let node = fs::metadata(fake.root.join("img")).unwrap();
    let id = format!("[{:04}]:{}", node.dev(), node.ino());
    assert_eq!(fake.output("loop0"), format!("/dev/loop0: {id} (@/img)\n"));
    assert_eq!(fake.output("-j @/img -o 512"), format!("/dev/loop2: {id} (@/img), offset 512, sizelimit 4096\n"));
    assert_eq!(fake.output("-a").lines().count(), 2);
    assert_eq!(fake.output("-j @/odd"), "");
    assert_eq!(
        fake.output("-J -O NAME,OFFSET,RO,MAJ:MIN,MAJ /dev/loop2"),
        "{
   \"loopdevices\": [
      {
         \"name\": \"/dev/loop2\",
         \"offset\": 512,
         \"ro\": true,
         \"maj:min\": \"7:2\",
         \"maj\": 7
      }
   ]
}
"
    );
    assert_eq!(fake.output("-d loop0"), "");
    assert_eq!(
        fake.message("-d loop0 /dev/loop2 nope"),
        "losetup: /dev/loop0: detach failed: No such device or address
losetup: /dev/nope: detach failed: No such file or directory\n"
    );
    assert!(fake.attached.is_empty());
    assert_eq!(fake.message("/dev/loop0"), "losetup: /dev/loop0: No such file or directory\n");
    assert_eq!(fake.output("-n -l /dev/loop0"), "/dev/loop0             0 0  0  512\n");
}

#[test]
fn detach_all_detaches_each_device_in_use() {
    let mut fake = Fake::new("all");
    for device in ["loop0", "loop1"] {
        fake.output(&format!("{device} @/img"));
    }
    assert_eq!(fake.output("-D"), "");
    assert!(fake.attached.is_empty());
    assert_eq!(fake.output("-D"), "");
}

/// Two devices that write the same bytes corrupt the file.
#[test]
fn no_overlap_allows_only_separate_ranges() {
    let mut fake = Fake::new("overlap");
    fake.output("-o 1024 --sizelimit 1024 loop1 @/img");
    let refused = "losetup: @/img: overlapping loop device exists\n";
    for range in ["", "-o 2047", "--sizelimit 1025", "-o 1024", "-o 1024 --sizelimit 1024"] {
        assert_eq!(fake.message(&format!("-L {range} loop2 @/img")), refused, "{range}");
    }
    assert_eq!(fake.output("-L -f --show -o 1024 --sizelimit 1024 @/img"), "/dev/loop1\n");
    assert_eq!(fake.message("-L -f -o 1024 @/img"), refused);
    assert_eq!(fake.attached.len(), 1);
    fake.output("-L --sizelimit 1024 loop2 @/img");
    fake.output("-L -o 2048 loop0 @/img");
    assert_eq!(fake.attached.len(), 3);
}

/// A caller that asked for a device it cannot write through does not get one
/// that it can.
#[test]
fn no_overlap_finds_only_a_read_only_device_for_a_read_only_request() {
    let mut fake = Fake::new("reuse");
    fake.output("loop1 @/img");
    let refused = "losetup: @/img: /dev/loop1 shows this data, but is not read-only\n";
    assert_eq!(fake.message("-r -L -f --show @/img"), refused);
    assert_eq!((fake.attached.len(), fake.attached[&1].flags), (1, 0));
    fake.output("-d loop1");
    fake.output("-r loop2 @/img");
    assert_eq!(fake.output("-r -L -f --show @/img"), "/dev/loop2\n");
    // A file that takes no writes gets such a device without -r.
    assert_eq!(fake.output("-L -f --show @/img"), "/dev/loop2\n");
}

#[test]
fn json_goes_with_every_list() {
    let mut fake = Fake::new("json");
    let empty = "{\n   \"loopdevices\": [\n\n   ]\n}\n";
    for line in ["-J", "-a -J", "-j @/img -J"] {
        assert_eq!(fake.output(line), empty, "{line}");
    }
    fake.output("loop1 @/img");
    let table = fake.output("-J");
    assert!(table.contains("\"name\": \"/dev/loop1\""), "{table}");
    for line in ["-a -J", "-j @/img -J", "-J loop1"] {
        assert_eq!(fake.output(line), table, "{line}");
    }
}

/// Only a bare name is one in /dev. A path is the caller's own, which can lead
/// to another device than the one of that name.
#[test]
fn a_relative_path_is_not_a_device_name() {
    let mut fake = Fake::new("relative");
    fake.output("loop0 @/img");
    let none = "No such file or directory\n";
    assert_eq!(fake.message("-d ./loop0"), format!("losetup: ./loop0: detach failed: {none}"));
    assert_eq!(fake.message("-d dir/loop0"), format!("losetup: dir/loop0: detach failed: {none}"));
    assert_eq!(fake.message("-c ./loop0"), format!("losetup: ./loop0: set capacity failed: {none}"));
    assert_eq!(fake.message("./loop0"), format!("losetup: ./loop0: {none}"));
    assert_eq!(fake.message("./loop1 @/img"), format!("losetup: ./loop1: failed to set up loop device: {none}"));
    assert_eq!(fake.attached.keys().collect::<Vec<_>>(), [&0]);
    // Nor does a file with a device's name have that device's values.
    assert_eq!(fake.message("@/loop0"), format!("losetup: @/loop0: {none}"));
}

#[test]
fn a_device_taken_meanwhile_is_tried_again() {
    let mut fake = Fake::new("race");
    fake.taken = 15;
    assert_eq!(fake.output("-f --show @/img"), "/dev/loop0\n");
    fake.output("-d loop0");
    fake.taken = 16;
    let busy = "losetup: @/img: failed to set up loop device: Device or resource busy\n";
    assert_eq!(fake.message("-f @/img"), busy);
    fake.taken = 1;
    assert_eq!(fake.message("loop0 @/img"), busy);
}

#[test]
fn a_file_that_ends_inside_a_sector_gets_a_warning() {
    let mut fake = Fake::new("size");
    let odd = "Warning: file does not end on a 512-byte sector boundary; the remaining end of the file will be ignored.";
    let tiny = "Warning: file is smaller than 512 bytes; the loop device may be useless or invisible for system tools.";
    for (line, name, warning) in [
        ("loop0 @/odd", "odd", odd),
        ("loop0 @/tiny", "tiny", tiny),
        ("-o 100 loop0 @/img", "img", odd),
        ("--sizelimit 100 loop0 @/img", "img", tiny),
    ] {
        assert_eq!(fake.call(line), (0, String::new(), format!("losetup: @/{name}: {warning}\n")), "{line}");
        fake.output("-d loop0");
    }
    fake.output("-o 488 loop0 @/odd");
}

#[test]
fn an_attached_device_changes_in_place() {
    let mut fake = Fake::new("change");
    fake.output("loop0 @/img");
    fake.calls.clear();
    fake.output("-c loop0");
    fake.output("-b 4096 --direct-io=on /dev/loop0");
    assert_eq!(
        fake.message("-b 1000 loop0"),
        "losetup: /dev/loop0: set logical block size failed: Invalid argument\n"
    );
    assert_eq!(fake.calls, ["refresh", "direct true", "sector 4096", "sector 1000"]);
    let gone = "No such device or address\n";
    assert_eq!(fake.message("-c loop1"), format!("losetup: /dev/loop1: set capacity failed: {gone}"));
    assert_eq!(fake.message("--direct-io=off loop1"), format!("losetup: /dev/loop1: set direct io failed: {gone}"));
}

/// The kernel has loop3, but its node is missing from /dev.
#[test]
fn a_missing_node_is_named_with_its_numbers() {
    let mut fake = Fake::new("lost");
    let lost = "losetup: device node /dev/loop3 (7:3) is lost. You may use mknod(1) to recover it.\n";
    let none = "No such file or directory\n";
    assert_eq!(fake.message("-d loop3"), format!("losetup: /dev/loop3: detach failed: {none}{lost}"));
    assert_eq!(fake.message("loop3 @/img"), format!("losetup: /dev/loop3: failed to set up loop device: {none}{lost}"));
    for n in 0..3 {
        fake.output(&format!("loop{n} @/img"));
    }
    assert_eq!(fake.output("-f"), "/dev/loop3 (lost)\n");
    assert_eq!(fake.message("-f @/img"), format!("losetup: @/img: failed to set up loop device: {none}{lost}"));
    assert_eq!(fake.message("loop0 @/none"), format!("losetup: /dev/loop0: failed to set up loop device: {none}"));
}

/// A kernel without loop attributes in sysfs, such as Breenix's, still
/// answers for a device's status.
#[test]
fn the_status_stands_in_for_sysfs() {
    let mut fake = Fake::new("status");
    fake.output("-o 512 -r loop1 @/img");
    fs::remove_dir_all(fake.root.join("sys")).unwrap();
    assert_eq!(fake.output("-n --raw -O NAME,OFFSET,SIZELIMIT,RO,BACK-FILE,LOG-SEC"), "/dev/loop1 512 0 1 @/img \n");
    assert_eq!(fake.output("-j @/img").lines().count(), 1);
}
