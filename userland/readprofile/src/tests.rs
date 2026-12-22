use super::*;

const MAP: &str = "0000000000001000 T _stext\n0000000000001000 T f1\n0000000000001008 T f2\n0000000000001010 T _etext\n";

/// A private directory for one test, removed when it ends.
struct Scratch(PathBuf);
impl Scratch {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("readprofile-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(dir)
    }
    fn paths(&self) -> Paths {
        Paths { profile: self.0.join("profile"), maps: vec![self.0.join("System.map"), self.0.join("System.map-6.1")] }
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn words(values: &[u32]) -> Vec<u8> {
    values.iter().flat_map(|v| v.to_ne_bytes()).collect()
}

fn call(paths: &Paths, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, paths, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn the_default_map_falls_back_to_the_release_map() {
    let s = Scratch::new("fallback");
    let paths = s.paths();
    fs::write(&paths.profile, words(&[4, 1, 2, 3, 4, 9])).unwrap();
    let (status, _, err) = call(&paths, &[]);
    assert_eq!(status, 1);
    assert_eq!(err, format!("readprofile: {}: No such file or directory\n", paths.maps[1].display()));
    fs::write(&paths.maps[1], MAP).unwrap();
    let (status, out, _) = call(&paths, &[]);
    assert_eq!(status, 0);
    assert_eq!(
        out,
        "     1 f1                                         0.1250\n     5 f2                                         0.6250\n     9 *unknown*\n     6 total                                      0.3750\n"
    );
}

#[test]
fn the_multiplier_and_reset_write_the_kernel_buffer() {
    let s = Scratch::new("write");
    let paths = s.paths();
    fs::write(&paths.profile, b"").unwrap();
    // -p does not redirect the write, and nothing is read afterwards.
    assert_eq!(call(&paths, &["-M", "4", "-p", "other"]), (0, String::new(), String::new()));
    assert_eq!(fs::read(&paths.profile).unwrap(), 4i32.to_ne_bytes());
    assert_eq!(call(&paths, &["-r"]).0, 0);
    assert_eq!(fs::read(&paths.profile).unwrap(), [0, 0, 0, 0]);
    assert_eq!(call(&paths, &["-M", "99999999999"]).2, "readprofile: failed to parse multiplier: '99999999999': Numerical result out of range\n");
}

#[test]
fn loads_round_ties_to_even() {
    // The reference prints 25 samples over 32 bytes as 0.7812.
    assert_eq!(load(25, 32), "0.7812");
    assert_eq!(load(3, 8), "0.3750");
    assert_eq!(load(5, 0), "0.0000");
}

#[test]
fn map_lines_read_like_scanf() {
    assert_eq!(map_line(b"  0x10 T name extra\n"), Some((16, b'T', b"name".as_slice())));
    assert_eq!(map_line(b"ffffffff81000010 T\n"), None);
    assert_eq!(map_line(b"not a map line\n"), None);
}

#[test]
fn help_and_version() {
    let s = Scratch::new("info");
    let (status, out, _) = call(&s.paths(), &["--help"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Usage: readprofile [options]\n"));
    let (status, out, _) = call(&s.paths(), &["-V"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("readprofile (Wonderland) "));
}
