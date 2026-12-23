use super::*;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};

const UUID: &str = "01234567-89ab-cdef-0123-456789abcdef";

struct Fake(u64);
impl System for Fake {
    fn page_size(&self) -> u64 {
        self.0
    }
    fn random(&mut self, buf: &mut [u8]) -> io::Result<()> {
        buf.fill(0x5a);
        Ok(())
    }
    fn now(&self) -> Duration {
        Duration::from_secs(1_700_000_000)
    }
}

/// A private directory for one test, removed when it ends.
struct Scratch(PathBuf);
impl Scratch {
    fn new() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let n = NEXT.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("mkswap-test-{}-{n}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn file(&self, name: &str, bytes: &[u8], mode: u32) -> PathBuf {
        let path = self.0.join(name);
        fs::write(&path, bytes).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(mode)).unwrap();
        path
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn call(page: u64, args: &[&OsStr]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(|&a| a.to_owned()).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut Fake(page), &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

fn os(s: &str) -> &OsStr {
    OsStr::new(s)
}

/// The header page the reference wrote in the captured cases.
fn expected_page(label: &[u8], last: u32, big: bool, page: u64) -> Vec<u8> {
    let header = Header { last_page: last, uuid: Uuid::parse(UUID.as_bytes()).unwrap().0, label: bu_swap::label(label).0, big_endian: big };
    let mut bytes = vec![0; HEADER as usize];
    bytes.extend(header.page(page));
    bytes
}

#[test]
fn sizes_print_like_the_reference() {
    // Each pair comes from a captured case's stdout.
    for (bytes, text) in [
        (61440, "60 KiB"),
        (3067904, "2.9 MiB"),
        (2093056, "2 MiB"),
        (1310720, "1.3 MiB"),
        (2147479552, "2 GiB"),
        (1610612736, "1.5 GiB"),
        (5119999995904, "4.7 TiB"),
    ] {
        assert_eq!(human(bytes), text);
    }
}

#[test]
fn the_header_page_replaces_the_first_page_only() {
    let s = Scratch::new();
    let path = s.file("swap", &[b'Z'; 65536], 0o600);
    let (status, out, err) = call(4096, &[os("-L"), os("swaps"), os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(
        out,
        format!("Setting up swapspace version 1, size = 60 KiB (61440 bytes)\nLABEL=swaps, UUID={UUID}\n")
    );
    let data = fs::read(&path).unwrap();
    assert_eq!(&data[..4096], expected_page(b"swaps", 15, false, 4096));
    assert!(data[4096..].iter().all(|&b| b == b'Z'));
}

#[test]
fn the_system_page_size_sets_the_layout() {
    // macOS on Apple silicon uses 16 KiB pages, where the captures used 4 KiB.
    let s = Scratch::new();
    let path = s.file("swap", &[b'Z'; 262144], 0o600);
    let (status, out, _) = call(16384, &[os("-e"), os("big"), os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Setting up swapspace version 1, size = 240 KiB (245760 bytes)\n"));
    assert_eq!(&fs::read(&path).unwrap()[..16384], expected_page(b"", 15, true, 16384));
    let path = s.file("small", &[b'Z'; 65536], 0o600);
    let (status, _, err) = call(16384, &[os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!((status, err.as_str()), (1, "mkswap: error: swap area needs to be at least 160 KiB\n"));
}

#[test]
fn old_signatures_are_wiped_quietly_under_q() {
    let s = Scratch::new();
    let old = expected_page(b"old", 15, false, 4096).repeat(16);
    let path = s.file("old", &old, 0o600);
    let (status, out, err) = call(4096, &[os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!((status, err.matches("wiping old swap signature.").count()), (0, 5));
    assert!(out.contains("no label"));
    let data = fs::read(&path).unwrap();
    for at in [8182, 16374, 32758, 65526] {
        assert_eq!(&data[at..at + 10], &[0; 10]);
    }
    let path = s.file("quiet", &old, 0o600);
    assert_eq!(call(4096, &[os("-q"), os("-U"), os(UUID), path.as_os_str()]), (0, String::new(), String::new()));
}

#[test]
fn files_open_to_others_draw_a_warning() {
    let s = Scratch::new();
    let path = s.file("open", &[b'Z'; 65536], 0o644);
    let (status, _, err) = call(4096, &[os("-U"), os(UUID), path.as_os_str()]);
    let shown = path.display();
    assert_eq!(status, 0);
    assert_eq!(err, format!("mkswap: {shown}: insecure permissions 0644, fix with: chmod 0600 {shown}\n"));
}

#[test]
fn a_new_file_is_written_out_with_mode_0600() {
    let s = Scratch::new();
    let path = s.0.join("new");
    let (status, out, err) = call(4096, &[os("-F"), os("-s"), os("45056"), os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert!(out.contains("size = 40 KiB (40960 bytes)"));
    let meta = fs::metadata(&path).unwrap();
    assert_eq!((meta.len(), meta.permissions().mode() & 0o777), (45056, 0o600));
    let (status, _, err) = call(4096, &[os("-F"), os("-s"), os("64K"), path.as_os_str()]);
    assert_eq!(status, 1);
    let shown = path.display();
    assert_eq!(err, format!("mkswap: cannot set permissions on swap file {shown}: No such file or directory\n"));
}

#[test]
fn file_without_a_size_never_formats_an_existing_file() {
    let s = Scratch::new();
    let image = vec![0x5a; 65536];
    let path = s.file("swap", &image, 0o600);
    let (status, out, err) = call(4096, &[os("-F"), os("-U"), os(UUID), path.as_os_str()]);
    let shown = path.display();
    assert_eq!((status, out.as_str()), (1, ""));
    assert_eq!(err, format!("mkswap: cannot set permissions on swap file {shown}: No such file or directory\n"));
    assert_eq!(fs::read(&path).unwrap(), image);
    // A block count is not a size: nothing is created.
    let new = s.0.join("new");
    let (status, _, err) = call(4096, &[os("-F"), os("-U"), os(UUID), new.as_os_str(), os("64")]);
    assert_eq!(status, 1);
    assert_eq!(err, format!("mkswap: cannot open {}: No such file or directory\n", new.display()));
    assert!(fs::symlink_metadata(&new).is_err());
}

/// A system on which another process moves the file -F created and puts a
/// different one under its name, before mkswap formats it.
struct Swapped {
    moved: PathBuf,
    replacement: Vec<u8>,
}
impl System for Swapped {
    fn page_size(&self) -> u64 {
        4096
    }
    fn random(&mut self, buf: &mut [u8]) -> io::Result<()> {
        Fake(4096).random(buf)
    }
    fn now(&self) -> Duration {
        Fake(4096).now()
    }
    fn created(&mut self, path: &Path) {
        fs::rename(path, &self.moved).unwrap();
        fs::write(path, &self.replacement).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
    }
}

#[test]
fn a_created_file_is_formatted_through_its_own_handle() {
    let s = Scratch::new();
    let path = s.0.join("new");
    let mut system = Swapped { moved: s.0.join("moved"), replacement: vec![0x5a; 65536] };
    let args: Vec<OsString> = ["-F", "-s", "65536", "-U", UUID].iter().map(OsString::from).chain([path.clone().into()]).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut system, &mut out, &mut err);
    assert_eq!((status, String::from_utf8(err).unwrap().as_str()), (0, ""));
    assert_eq!(fs::read(&path).unwrap(), system.replacement);
    let moved = fs::read(&system.moved).unwrap();
    assert_eq!(&moved[4086..4096], b"SWAPSPACE2");
    assert_eq!(&moved[..4096], expected_page(b"", 15, false, 4096));
}

#[test]
fn an_existing_file_replaced_before_its_open_is_refused() {
    let s = Scratch::new();
    let first = s.file("first", &[1; 8192], 0o600);
    let second = s.file("second", &[2; 8192], 0o600);
    let before = fs::metadata(&first).unwrap();
    assert!(open_checked(&first, &before).is_ok());
    let e = open_checked(&second, &before).unwrap_err();
    assert_eq!(bu_diag::file_error(&e), "the file changed while it was being opened");
    assert_eq!(fs::read(&second).unwrap(), vec![2; 8192]);
}

#[test]
fn a_sun_label_keeps_its_sector_without_f() {
    let s = Scratch::new();
    // The sun case's label: text, VTOC sanity, the magic, and its checksum.
    let mut sector = [0u8; 512];
    sector[..4].copy_from_slice(b"disk");
    sector[188..192].copy_from_slice(&0x600D_DEEEu32.to_be_bytes());
    sector[508..510].copy_from_slice(&[0xda, 0xbe]);
    let sum = (0..510).step_by(2).fold(0, |x, i| x ^ u16::from_be_bytes([sector[i], sector[i + 1]]));
    sector[510..].copy_from_slice(&sum.to_be_bytes());
    assert!(sun_label(&sector));
    let mut image = sector.to_vec();
    image.resize(65536, 0);
    let path = s.file("sun", &image, 0o600);
    let (status, _, err) = call(4096, &[os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!(status, 0);
    assert!(err.ends_with("don't erase bootbits sectors\n        (sun partition table detected). Use -f to force.\n"));
    assert_eq!(&fs::read(&path).unwrap()[..1024], &image[..1024]);
    // A bad checksum is no label.
    sector[0] ^= 1;
    assert!(!sun_label(&sector));
    let path = s.file("forced", &image, 0o600);
    let (status, _, err) = call(4096, &[os("-f"), os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(&fs::read(&path).unwrap()[..1024], &[0; 1024]);
}

#[test]
fn a_bsd_label_keeps_its_sectors_without_f() {
    // The bsd and bsd64 fixtures: the magic, then the slice table, then
    // the magic again 132 bytes in. Unlike the pinned reference, which
    // clears them (the suite's README), the label survives without -f.
    let s = Scratch::new();
    for (name, at) in [("sector-1", 512), ("byte-64", 64)] {
        let mut image = vec![0u8; 65536];
        for magic in [at, at + 132] {
            image[magic..magic + 4].copy_from_slice(&0x8256_4557u32.to_le_bytes());
        }
        image[at + 40..at + 44].copy_from_slice(&512u32.to_le_bytes());
        let path = s.file(name, &image, 0o600);
        let (status, _, err) = call(4096, &[os("-U"), os(UUID), path.as_os_str()]);
        assert_eq!(status, 0, "{name}");
        assert!(err.ends_with("don't erase bootbits sectors\n        (bsd partition table detected). Use -f to force.\n"), "{name}: {err}");
        assert_eq!(&fs::read(&path).unwrap()[..1024], &image[..1024], "{name}");
        let path = s.file(&format!("{name}-forced"), &image, 0o600);
        let (status, _, err) = call(4096, &[os("-f"), os("-U"), os(UUID), path.as_os_str()]);
        assert_eq!((status, err.as_str()), (0, ""), "{name}");
        assert_eq!(&fs::read(&path).unwrap()[..1024], &[0; 1024], "{name}");
    }
    // One magic alone is no label.
    let mut image = vec![0u8; 65536];
    image[512..516].copy_from_slice(&0x8256_4557u32.to_le_bytes());
    let path = s.file("half", &image, 0o600);
    let (status, _, err) = call(4096, &[os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(&fs::read(&path).unwrap()[..1024], &[0; 1024]);
}

#[test]
fn a_partition_table_keeps_its_sectors_without_f() {
    let s = Scratch::new();
    let mut sector = vec![0; 512];
    sector[446..462].copy_from_slice(&[0, 0, 0, 0, 0x83, 0, 0, 0, 1, 0, 0, 0, 100, 0, 0, 0]);
    sector[510..].copy_from_slice(&[0x55, 0xaa]);
    let image = sector.repeat(128);
    let path = s.file("mbr", &image, 0o600);
    let (status, _, err) = call(4096, &[os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!(status, 0);
    assert!(err.ends_with("don't erase bootbits sectors\n        (dos partition table detected). Use -f to force.\n"));
    assert_eq!(&fs::read(&path).unwrap()[..1024], &image[..1024]);
    let path = s.file("forced", &image, 0o600);
    let (status, _, err) = call(4096, &[os("-f"), os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert_eq!(&fs::read(&path).unwrap()[..1024], &[0; 1024]);
}

#[test]
fn arguments_are_checked_in_the_reference_order() {
    // A bad page size value stops option parsing; its range comes later.
    assert_eq!(call(4096, &[os("-p"), os("4k"), os("-e"), os("x")]).2, "mkswap: parsing page size failed: '4k'\n");
    assert_eq!(call(4096, &[os("-v"), os("0"), os("-e"), os("x")]).2, "mkswap: swapspace version 0 is not supported\n");
    assert_eq!(call(4096, &[os("-e"), os("x"), os("-p"), os("1000")]).2, "mkswap: invalid endianness x is not supported\n");
    assert!(call(4096, &[os("-p"), os("1000")]).2.contains("Nowhere to set up swap on?"));
    assert_eq!(call(4096, &[os("-p"), os("1000"), os("f"), os("1x")]).2, "mkswap: invalid block count argument: '1x'\n");
    assert_eq!(call(4096, &[os("-p"), os("1000"), os("-U"), os("x"), os("f")]).2, "mkswap: Bad user-specified page size 1000\n");
    assert_eq!(call(4096, &[os("-U"), os("x"), os("missing")]).2, "mkswap: error: parsing UUID failed\n");
    assert_eq!(call(4096, &[os("--lock=maybe")]).2, "mkswap: unsupported lock mode: maybe\n");
}

#[test]
fn time_and_random_uuids_carry_their_versions() {
    let s = Scratch::new();
    for (word, version) in [("time", 1), ("random", 4)] {
        let path = s.file(word, &[b'Z'; 65536], 0o600);
        assert_eq!(call(4096, &[os("-U"), os(word), path.as_os_str()]).0, 0);
        let data = fs::read(&path).unwrap();
        assert_eq!(data[1036 + 6] >> 4, version);
    }
}

#[test]
fn the_device_check_reads_every_page() {
    let s = Scratch::new();
    let path = s.file("pages", &[b'Z'; 40960], 0o600);
    let mut file = File::open(&path).unwrap();
    assert!(check(&mut file, 0, 10, 4096).is_ok());
    // Past the end, the eleventh page cannot be read.
    let (page, e) = check(&mut file, 0, 11, 4096).unwrap_err();
    assert_eq!((page, e.kind()), (10, io::ErrorKind::UnexpectedEof));
}

#[test]
fn help_and_version() {
    let (status, out, _) = call(4096, &[os("--help")]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Usage: mkswap [options] device [size]\n"));
    let (status, out, _) = call(4096, &[os("-V")]);
    assert_eq!(status, 0);
    assert!(out.starts_with("mkswap (Wonderland) "));
}

#[cfg(target_os = "linux")]
#[test]
fn holes_are_reported_with_their_offsets() {
    let s = Scratch::new();
    let path = s.0.join("sparse");
    {
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path).unwrap();
        file.write_all(&[b'Z'; 4096]).unwrap();
        file.set_len(1 << 20).unwrap();
    }
    let (status, _, err) = call(4096, &[os("--verbose"), os("-U"), os(UUID), path.as_os_str()]);
    assert_eq!(status, 0);
    assert!(err.contains("contains holes or other unsupported extents."));
    assert!(err.contains(" - hole detected at offset "));
}
