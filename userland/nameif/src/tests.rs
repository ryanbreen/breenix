use super::*;
use std::collections::BTreeMap;

/// Stand-in interfaces and files. Renames succeed unless `refuse` says
/// otherwise, and are recorded.
#[derive(Default)]
struct Fake {
    files: BTreeMap<PathBuf, Vec<u8>>,
    addresses: Vec<(&'static str, [u8; 6])>,
    refuse: Option<i32>,
    renames: Vec<String>,
    logged: Vec<String>,
}

impl System for Fake {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path == Path::new("/proc/net/dev") {
            let mut text = b"Inter-|   Receive\n face |bytes\n".to_vec();
            for (name, _) in &self.addresses {
                text.extend_from_slice(format!("{name:>6}: 0 0 0 0\n").as_bytes());
            }
            return Ok(text);
        }
        self.files.get(path).cloned().ok_or_else(|| io::Error::from_raw_os_error(2))
    }
    fn hardware_address(&mut self, name: &[u8]) -> io::Result<[u8; 14]> {
        let (_, mac) = self.addresses.iter().find(|(n, _)| n.as_bytes() == name).ok_or_else(|| io::Error::from_raw_os_error(19))?;
        let mut data = [0; 14];
        data[..6].copy_from_slice(mac);
        Ok(data)
    }
    fn rename(&mut self, old: &[u8], new: &[u8]) -> io::Result<()> {
        self.renames.push(format!("{} -> {}", String::from_utf8_lossy(old), String::from_utf8_lossy(new)));
        match self.refuse {
            Some(errno) => Err(io::Error::from_raw_os_error(errno)),
            None => Ok(()),
        }
    }
    fn syslog(&mut self, message: &str) {
        self.logged.push(message.to_owned());
    }
}

/// lo and two ethernet cards, as /proc/net/dev lists them.
fn fake() -> Fake {
    Fake {
        addresses: vec![
            ("lo", [0; 6]),
            ("eth0", [0x02, 0, 0, 0, 0xa0, 0x99]),
            ("eth1", [0x02, 0, 0, 0, 0xa0, 0x98]),
        ],
        ..Fake::default()
    }
}

/// The status and standard error; nameif writes nothing else unless asked
/// for its help or version.
fn call(fake: &mut Fake, args: &[&str]) -> (u8, String) {
    let (status, out, err) = call_out(fake, args);
    assert_eq!(out, "", "{args:?}");
    (status, err)
}

fn call_out(fake: &mut Fake, args: &[&str]) -> (u8, String, String) {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn the_long_help_and_version_forms_succeed() {
    assert_eq!(call_out(&mut fake(), &["--help"]), (0, USAGE.into(), String::new()));
    let mut f = fake();
    let (status, out, err) = call_out(&mut f, &["-s", "--version"]);
    assert_eq!((status, err.as_str()), (0, ""));
    assert!(out.starts_with("nameif (Wonderland) "), "{out}");
    assert!(f.renames.is_empty());
    // As -c's file or after --, --help is no option.
    let expected = (1, "opening configuration file --help: No such file or directory\n".into());
    assert_eq!(call(&mut fake(), &["-c", "--help"]), expected);
    let mut f = fake();
    assert_eq!(call(&mut f, &["-sc", "--help"]), (1, String::new()));
    assert_eq!(f.logged, ["opening configuration file --help: No such file or directory"]);
    assert_eq!(call(&mut fake(), &["--", "--help"]), (0, USAGE.into()));
}

#[test]
fn an_interface_is_renamed_after_its_address() {
    let mut f = fake();
    assert_eq!(call(&mut f, &["wan", "02:00:00:00:a0:99"]), (0, String::new()));
    assert_eq!(f.renames, ["eth0 -> wan"]);
}

#[test]
fn macs_are_read_as_the_reference_reads_them() {
    for mac in [
        "02:00:00:00:a0:99",
        "2:0:0:0:a0:99",
        "02:00:00:00:A0:99",
        "02:00:00:00:a0:99:00",
        "02-00-00-00-a0-99",
        "02.00.00.00.a0.99",
        "0x02:00:00:00:a0:99",
        " 02:00:00:00:a0:99",
        "02:00:00:00:a0:99x",
        "02:00:00:00:a0:0099",
        "02 00 00 00 a0 99",
    ] {
        let mut f = fake();
        assert_eq!(call(&mut f, &["n", mac]), (0, String::new()), "{mac}");
        assert_eq!(f.renames, ["eth0 -> n"], "{mac}");
    }
    // Only the bytes given are compared: five match both cards.
    let mut f = fake();
    assert_eq!(call(&mut f, &["n", "02:00:00:00:a0"]).0, 0);
    assert_eq!(f.renames, ["eth0 -> n", "eth1 -> n"]);
    let mut f = fake();
    assert_eq!(call(&mut f, &["n", "02:00:00:00:a0:9"]), (1, "interface 'n' not found\n".into()));
}

#[test]
fn bad_macs_are_named_up_to_their_first_colon() {
    for (mac, shown) in [
        ("020000:00:a0:99", "020000"),
        ("02:00:00:00:a0:199", "02"),
        ("2::", "2"),
        ("zz:11", "zz"),
        (":02", ""),
        ("02000000a099", "02000000a099"),
        ("", ""),
    ] {
        let expected = (1, format!("cannot parse MAC `{shown}' at argument 2\n"));
        assert_eq!(call(&mut fake(), &["n", mac]), expected, "{mac}");
    }
    let expected = (1, "cannot parse MAC `zz' at argument 4\n".into());
    assert_eq!(call(&mut fake(), &["a", "02:00:00:00:a0:99", "b", "zz"]), expected);
    let expected: (u8, String) = (1, String::new());
    assert_eq!(call(&mut fake(), &["b", "zz", "-s"]), expected);
    let expected = (1, "cannot parse MAC `zz' at argument 3\n".to_owned());
    assert_eq!(call(&mut fake(), &["b", "zz", "-c", "m"]).1, "cannot parse MAC `zz' at argument 4\n");
    assert_eq!(call(&mut fake(), &["--", "b", "zz"]), expected);
}

#[test]
fn names_hold_fifteen_bytes() {
    let long = "a".repeat(16);
    assert_eq!(call(&mut fake(), &[&long, "00:00:00:00:00:00"]), (1, format!("interface name `{long}' too long\n")));
    let mut f = fake();
    assert_eq!(call(&mut f, &[&long[1..], "02:00:00:00:a0:98"]).0, 0);
    assert_eq!(f.renames, [format!("eth1 -> {}", &long[1..])]);
}

#[test]
fn an_interface_already_named_is_left_alone() {
    let mut f = fake();
    assert_eq!(call(&mut f, &["lo", "00:00:00:00:00:00"]), (0, String::new()));
    assert!(f.renames.is_empty());
}

#[test]
fn the_first_refusal_stops_nameif() {
    for (errno, reason) in [(1, "Operation not permitted"), (16, "Device or resource busy"), (17, "File exists"), (22, "Invalid argument")] {
        let mut f = fake();
        f.refuse = Some(errno);
        let expected = (1, format!("cannot change name of eth0 to n: {reason}\n"));
        assert_eq!(call(&mut f, &["n", "02:00:00:00:a0"]), expected);
        assert_eq!(f.renames, ["eth0 -> n"]);
    }
}

#[test]
fn unmatched_entries_are_reported_last_first() {
    let mut f = fake();
    f.files.insert("m".into(), b"a 02:00:00:00:00:91\nb 02:00:00:00:00:92\nc 02:00:00:00:00:93\n".to_vec());
    let expected = "interface 'c' not found\ninterface 'b' not found\ninterface 'a' not found\n";
    assert_eq!(call(&mut f, &["-c", "m"]), (1, expected.into()));
    let expected = "interface 'b' not found\ninterface 'a' not found\n";
    assert_eq!(call(&mut fake(), &["a", "02:00:00:00:00:91", "b", "02:00:00:00:00:92"]), (1, expected.into()));
}

#[test]
fn a_later_entry_for_an_address_wins() {
    let mut f = fake();
    f.files.insert("m".into(), b"one 02:00:00:00:a0:99\ntwo 02:00:00:00:a0:99\n".to_vec());
    assert_eq!(call(&mut f, &["-c", "m"]), (1, "interface 'one' not found\n".into()));
    assert_eq!(f.renames, ["eth0 -> two"]);
}

#[test]
fn configuration_files_take_comments_and_blanks() {
    let mut f = fake();
    let text = "# only a comment\n\n   \n  x\t02:00:00:00:a0:99 more words # trailing\ny 02:00:00:00:a0:98#c\n";
    f.files.insert("m".into(), text.as_bytes().to_vec());
    assert_eq!(call(&mut f, &["-c", "m"]), (0, String::new()));
    assert_eq!(f.renames, ["eth0 -> x", "eth1 -> y"]);
}

#[test]
fn configuration_errors_name_the_line() {
    for (text, message) in [
        ("bad\n", "cannot parse MAC `' at line 1\n"),
        // Only entry lines count, as the config-bad-mac captures show.
        ("# c\nx zz:00\n", "cannot parse MAC `' at line 1\n"),
        ("n 02:00:00:00:00:91\n\n# c\n\nx zz:00\n", "cannot parse MAC `' at line 2\n"),
        ("x", "cannot parse MAC `' at line 1\n"),
        ("aaaaaaaaaaaaaaaaaaaa 00:00:00:00:00:00\n", "interface name too long at aaaaaaaaaaaaaaaaaaaa 00:00:00:00:00:00\n\n"),
    ] {
        let mut f = fake();
        f.files.insert("m".into(), text.as_bytes().to_vec());
        assert_eq!(call(&mut f, &["-c", "m"]), (1, message.into()), "{text}");
        assert!(f.renames.is_empty());
    }
}

#[test]
fn the_default_configuration_is_mactab() {
    let expected = (1, "opening configuration file /etc/mactab: No such file or directory\n".into());
    assert_eq!(call(&mut fake(), &[]), expected);
    let mut f = fake();
    f.files.insert(MACTAB.into(), b"wan 02:00:00:00:a0:99\n".to_vec());
    assert_eq!(call(&mut f, &[]), (0, String::new()));
    assert_eq!(f.renames, ["eth0 -> wan"]);
    // Pairs on the command line replace it, unless -c names a file.
    let expected = (1, "opening configuration file /nonexistent: No such file or directory\n".into());
    assert_eq!(call(&mut fake(), &["-c", "/nonexistent", "a", "00:00:00:00:00:00"]), expected);
}

#[test]
fn syslog_takes_the_diagnostics() {
    let mut f = fake();
    assert_eq!(call(&mut f, &["-s", "-c", "/nonexistent"]), (1, String::new()));
    assert_eq!(f.logged, ["opening configuration file /nonexistent: No such file or directory"]);
}

#[test]
fn usage_mistakes_print_the_usage_and_succeed() {
    assert_eq!(call(&mut fake(), &["a", "00:00:00:00:00:00", "b"]), (0, USAGE.into()));
    assert_eq!(call(&mut fake(), &["-c"]), (0, format!("nameif: option requires an argument -- 'c'\n{USAGE}")));
    assert_eq!(call(&mut fake(), &["-x"]), (0, format!("nameif: invalid option -- 'x'\n{USAGE}")));
}
