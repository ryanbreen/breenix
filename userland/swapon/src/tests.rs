//! No test starts swapping on the host: a fake kernel records what the command
//! asks for, and a directory stands in for the system's root. The texts and
//! flags are util-linux 2.41.5's, observed in the pinned image with a seccomp
//! filter that answers swapon(2), but where a comment says otherwise.
use super::*;
use bu_swap::{label, Header};
use std::os::unix::fs::PermissionsExt;

#[derive(Default)]
struct Fake {
    refuse: Option<i32>,
    mkswap_fails: bool,
    calls: Vec<String>,
}

impl Kernel for Fake {
    fn page_size(&self) -> u64 {
        4096
    }
    fn swapon(&mut self, path: &Path, flags: u32) -> io::Result<()> {
        self.calls.push(format!("{} {flags:#x}", path.file_name().unwrap().to_str().unwrap()));
        self.refuse.map_or(Ok(()), |code| Err(io::Error::from_raw_os_error(code)))
    }
    fn mkswap(&mut self, args: &[&OsStr]) -> io::Result<bool> {
        let words: Vec<_> = args.iter().map(|arg| Path::new(arg).file_name().unwrap().to_str().unwrap()).collect();
        self.calls.push(format!("mkswap {}", words.join(" ")));
        Ok(!self.mkswap_fails)
    }
}

/// A root with one good area, tmp/good.
struct Root(PathBuf);

fn area(page_size: u64) -> Vec<u8> {
    let header = Header { last_page: 9, uuid: [1; 16], label: label(b"data").0, big_endian: false };
    let mut area = [vec![0; 1024], header.page(page_size)].concat();
    // Data all the way, for a file without holes.
    area.resize(page_size as usize * 10, 7);
    area
}

impl Root {
    fn new(name: &str) -> Self {
        let root = std::env::temp_dir().join(format!("swapon-{}-{name}", std::process::id()));
        for dir in ["proc", "etc", "tmp", "dev/disk/by-label"] {
            fs::create_dir_all(root.join(dir)).unwrap();
        }
        let root = Self(fs::canonicalize(root).unwrap());
        root.area("good", &area(4096));
        root
    }
    fn write(&self, name: &str, text: &str) {
        fs::write(self.0.join(name), text.replace("TMP/", &self.tmp())).unwrap();
    }
    fn area(&self, name: &str, bytes: &[u8]) {
        let path = self.0.join("tmp").join(name);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        // Allocate the blocks now, so that the file has no holes.
        File::open(&path).unwrap().sync_all().unwrap();
    }
    fn tmp(&self) -> String {
        format!("{}/tmp/", self.0.display())
    }
    fn with(&self, kernel: &mut Fake, args: &[&str]) -> (u8, String, String) {
        let args: Vec<OsString> = args.iter().map(|arg| arg.replace("TMP/", &self.tmp()).into()).collect();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let status = run(&args, &self.0, kernel, &mut out, &mut err);
        let text = |bytes| String::from_utf8(bytes).unwrap().replace(&self.tmp(), "");
        // Who runs the tests decides the warning about the owner.
        let keep = |line: &&str| !line.contains("insecure file owner");
        (status, text(out), text(err).split_inclusive('\n').filter(keep).collect())
    }
    fn call(&self, args: &[&str]) -> (u8, String, String) {
        self.with(&mut Fake::default(), args)
    }
    /// What a run that prints no error asks of the kernel.
    fn asks(&self, args: &[&str]) -> Vec<String> {
        let mut kernel = Fake::default();
        let (status, _, err) = self.with(&mut kernel, args);
        assert_eq!((status, err.as_str()), (0, ""), "{args:?}");
        kernel.calls
    }
}
impl Drop for Root {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn options_become_the_flags_of_the_call() {
    let root = Root::new("flags");
    for (options, flags) in [
        ("", "0x0"),
        ("-p 0", "0x8000"),
        ("-p 32767", "0xffff"),
        ("-p -1", "0x0"),
        ("-d", "0x10000"),
        ("--discard=once", "0x30000"),
        ("--discard=pages -p 5", "0x58005"),
        ("--discard=pages --discard=once", "0x10000"),
        ("-p 5 -o pri=3,discard", "0x18003"),
        ("-p 5 -o discard=foo", "0x18005"),
        // The first of two options in a list counts, and a priority too high
        // is the highest one.
        ("-o pri=5,discard=once,pri=3,discard=pages", "0x38005"),
        ("-o pri=40000", "0xffff"),
        ("-p 5 -o pri=-1", "0x0"),
        ("-p 5 -o pri=x", "0x8005"),
    ] {
        let mut args: Vec<&str> = options.split_whitespace().collect();
        args.push("TMP/good");
        assert_eq!(root.asks(&args), [format!("good {flags}")], "{options}");
    }
}

#[test]
fn all_takes_fstabs_areas_but_the_noauto_ones() {
    let root = Root::new("all");
    root.write("proc/swaps", "Filename Type Size Used Priority\nTMP/used file 36 0 -2\n");
    root.area("used", &area(4096));
    root.area("later", &area(4096));
    root.write(
        "etc/fstab",
        "# swap\nbroken\nTMP/used none swap sw 0 0\nTMP/good none swap pri=3 0 0\nTMP/good swap swap\n\
        TMP/later none swap noauto,pri=1 0 0\nLABEL=no none swap noauto 0 0\nTMP/gone none swap nofail 0 0\n\
        LABEL=no none swap nofail 0 0\n/dev/root / ext4 defaults 0 1\n",
    );
    let mut kernel = Fake::default();
    let (status, out, err) = root.with(&mut kernel, &["-a", "-v", "-p", "7"]);
    assert_eq!((status, out.as_str()), (0, "swapon good\nswapon good\n"));
    assert_eq!(kernel.calls, ["good 0x8003", "good 0x8007"]);
    let quiet: Vec<_> = err.lines().filter(|line| line.contains("ignored")).collect();
    assert_eq!(
        quiet,
        [
            "swapon: /etc/fstab: parse error at line 2 -- ignored",
            "swapon: used: already active -- ignored",
            "swapon: later: noauto option -- ignored",
            "swapon: LABEL=no: noauto option -- ignored",
            "swapon: gone: inaccessible -- ignored",
        ]
    );
    // Without nofail or -e, what is missing is an error, and the rest goes on.
    root.write("etc/fstab", "TMP/gone none swap sw 0 0\nLABEL=no none swap sw 0 0\nTMP/good none swap sw 0 0\n");
    let mut kernel = Fake::default();
    let expected = "swapon: cannot open gone: No such file or directory\nswapon: cannot find the device for LABEL=no\n";
    assert_eq!(root.with(&mut kernel, &["-a"]), (FAILED, String::new(), expected.into()));
    assert_eq!(kernel.calls, ["good 0x0"]);
    assert_eq!(root.asks(&["-a", "-e"]), ["good 0x0"]);
    // Operands come after the areas of fstab.
    assert_eq!(root.asks(&["-a", "-e", "TMP/later"]), ["good 0x0", "later 0x0"]);
}

#[test]
fn other_tables_can_stand_in_for_fstab() {
    let root = Root::new("tables");
    fs::create_dir(root.0.join("tmp/tables")).unwrap();
    for (file, priority) in [("a10.fstab", 3), ("a9.fstab", 2), (".a.fstab", 8), ("a.conf", 9)] {
        root.write(&format!("tmp/tables/{file}"), &format!("TMP/good none swap pri={priority} 0 0\n"));
    }
    root.write("tmp/one", "TMP/good none swap pri=1 0 0\n");
    assert_eq!(root.asks(&["-a", "-T", "TMP/one", "-T", "TMP/tables"]), ["good 0x8001", "good 0x8002", "good 0x8003"]);
    let missing = |name: &str| (USAGE, String::new(), format!("swapon: failed to parse {name}: No such file or directory\n"));
    assert_eq!(root.call(&["-a"]), missing("/etc/fstab"));
    // The reference names /etc/fstab here too.
    assert_eq!(root.call(&["-a", "-T", "TMP/none"]), missing("none"));
}

#[test]
fn an_area_is_checked_before_the_kernel_sees_it() {
    let root = Root::new("checks");
    let good = "swapon: good: found signature [pagesize=4096, signature=swap]\nswapon: good: pagesize=4096, swapsize=40960, devsize=40960\n";
    assert_eq!(root.call(&["-v", "TMP/good"]), (0, "swapon good\n".into(), good.into()));
    let refused = |args: &[&str], reason: &str| {
        let mut kernel = Fake::default();
        assert_eq!(root.with(&mut kernel, args), (FAILED, String::new(), format!("swapon: {reason}\n")), "{args:?}");
        assert!(kernel.calls.is_empty());
    };
    refused(&["TMP/gone"], "cannot open gone: No such file or directory");
    refused(&["-L", "none"], "cannot find the device for none");
    refused(&["PARTUUID=none"], "cannot find the device for PARTUUID=none");
    refused(&["LABEL="], "cannot open LABEL=: No such file or directory");
    root.area("blank", &[7; 40960]);
    refused(&["TMP/blank"], "blank: read swap header failed");
    let mut old = area(4096);
    old[4086..4096].copy_from_slice(b"SWAP-SPACE");
    root.area("old", &old);
    refused(&["TMP/old"], "old: read swap header failed");
    // The mode is a warning, and the kernel decides.
    fs::set_permissions(root.0.join("tmp/good"), fs::Permissions::from_mode(0o644)).unwrap();
    let mut kernel = Fake { refuse: Some(22), ..Fake::default() };
    let expected = "swapon: good: insecure permissions 0644, 0600 suggested.\nswapon: good: swapon failed: Invalid argument\n";
    assert_eq!(root.with(&mut kernel, &["TMP/good"]), (FAILED, String::new(), expected.into()));
    // A label leads to the device its link names.
    std::os::unix::fs::symlink(root.0.join("tmp/old"), root.0.join("dev/disk/by-label/data")).unwrap();
    refused(&["-L", "data"], "old: read swap header failed");
}

#[test]
fn missing_areas_can_be_skipped() {
    // The manual says that -e skips an area that does not exist, and that the
    // nofail option does too. The reference refuses -e with an operand.
    let root = Root::new("skip");
    assert_eq!(root.asks(&["-e", "TMP/gone", "LABEL=none", "TMP/good"]), ["good 0x0"]);
    assert_eq!(root.asks(&["-o", "nofail", "TMP/gone", "-L", "none", "TMP/good"]), ["good 0x0"]);
}

// Whether a truncated file has holes is up to the file system. The hosts these
// tests run on give a file extended with truncate(1) no blocks.
#[test]
fn a_file_with_holes_is_refused() {
    let root = Root::new("holes");
    let file = OpenOptions::new().write(true).open(root.0.join("tmp/good")).unwrap();
    file.set_len(64 << 20).unwrap();
    file.sync_all().unwrap();
    let expected = "swapon: good: skipping - it appears to have holes.\n";
    assert_eq!(root.call(&["TMP/good"]), (FAILED, String::new(), expected.into()));
}

#[test]
fn a_suspended_systems_signature_is_replaced() {
    let root = Root::new("suspend");
    for (signature, page_size) in [("S1SUSPEND\0", 4096), ("LINHIB0001", 16384)] {
        let mut image = area(page_size);
        let end = page_size as usize;
        image[end - 10..end].copy_from_slice(signature.as_bytes());
        root.area("asleep", &image);
        let expected = "swapon: asleep: software suspend data detected. Rewriting the swap signature.\n";
        assert_eq!(root.call(&["TMP/asleep"]), (0, String::new(), expected.into()));
        assert_eq!(fs::read(root.0.join("tmp/asleep")).unwrap(), area(page_size));
    }
}

#[test]
fn another_page_size_is_repaired_on_request() {
    let root = Root::new("pages");
    root.area("big", &area(16384));
    let warning = "swapon: big: swap format pagesize does not match. (Use --fixpgsz to reinitialize it.)\n";
    assert_eq!(root.call(&["TMP/big"]), (0, String::new(), warning.into()));
    let mut kernel = Fake::default();
    let repair = "swapon: big: swap format pagesize does not match.\nswapon: big: reinitializing the swap.\n";
    assert_eq!(root.with(&mut kernel, &["-f", "TMP/big"]), (0, String::new(), repair.into()));
    assert_eq!(kernel.calls, ["mkswap -U 01010101-0101-0101-0101-010101010101 -L data -- big", "big 0x0"]);
    let mut kernel = Fake { mkswap_fails: true, ..Fake::default() };
    assert_eq!(root.with(&mut kernel, &["-f", "TMP/big"]).0, FAILED);
    assert_eq!(kernel.calls.len(), 1);
}

#[test]
fn the_list_shows_names_from_the_headers() {
    let root = Root::new("list");
    // A kernel without the file is an error, where the reference is silent.
    let expected = "swapon: cannot open /proc/swaps: No such file or directory\n";
    assert_eq!(root.call(&["--show"]), (FAILED, String::new(), expected.into()));
    root.write("proc/swaps", "Filename Type Size Used Priority\n");
    assert_eq!(root.call(&["-s"]), (0, String::new(), String::new()));
    root.write("proc/swaps", "Filename Type Size Used Priority\nTMP/good file 1048572 524 -2\nTMP/gone partition 36 0 5\n");
    let expected = "SIZE USED LABEL UUID\n1024M 524K data 01010101-0101-0101-0101-010101010101\n36K 0B  \n";
    assert_eq!(root.call(&["--show=size,used,label,uuid", "--raw"]).1, expected);
}

#[test]
fn usage_help_and_version() {
    let root = Root::new("usage");
    let usage = |args: &[&str], reason: &str| {
        assert_eq!(root.call(args), (USAGE, String::new(), format!("swapon: {reason}\n")), "{args:?}");
    };
    let hint = "Try 'swapon --help' for more information.";
    usage(&["-z"], &format!("invalid option -- 'z'\n{hint}"));
    usage(&["-a", "-s"], "mutually exclusive arguments: --all --options --summary --show");
    usage(&["-p", "x", "TMP/good"], "failed to parse priority: 'x'");
    usage(&["-p", "32768", "TMP/good"], "failed to parse priority: '32768': Numerical result out of range");
    usage(&["--discard=foo", "TMP/good"], "unsupported discard policy: foo");
    usage(&["--show=NAME,BAD,TYPE"], "unknown column: BAD,TYPE");
    let version = format!("swapon (Wonderland) {}", env!("CARGO_PKG_VERSION"));
    assert_eq!(root.call(&["-V"]).1.lines().next(), Some(version.as_str()));
    assert!(root.call(&["--help"]).1.starts_with("Usage: swapon"));
}
