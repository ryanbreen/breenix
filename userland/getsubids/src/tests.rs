use super::*;

struct Fake {
    subuid: &'static str,
    subgid: &'static str,
}
impl Source for Fake {
    fn ranges(&mut self, groups: bool) -> io::Result<Vec<u8>> {
        let text = if groups { self.subgid } else { self.subuid };
        if text.is_empty() {
            return Err(io::ErrorKind::NotFound.into());
        }
        Ok(text.as_bytes().to_vec())
    }
    fn uid(&mut self, name: &[u8]) -> Option<u32> {
        (name == b"alice").then_some(1000)
    }
}

fn call(args: &[&str]) -> (u8, String, String) {
    let mut fake = Fake { subuid: "alice:100000:65536\n1000:5:6\nbob:1:2\n", subgid: "" };
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut out, mut err) = (Vec::new(), Vec::new());
    let status = run(&args, &mut fake, &mut out, &mut err);
    (status, String::from_utf8(out).unwrap(), String::from_utf8(err).unwrap())
}

#[test]
fn lines_match_by_name_or_user_id() {
    assert_eq!(call(&["alice"]), (0, "0: alice 100000 65536\n1: alice 5 6\n".into(), String::new()));
}

#[test]
fn a_missing_file_has_no_ranges() {
    assert_eq!(call(&["-g", "alice"]), (1, String::new(), "Error fetching ranges\n".into()));
}

#[test]
fn numbers_read_like_strtoul() {
    for (field, value) in [("0x10", Some(16)), ("010", Some(8)), (" 7", Some(7)), ("+11", Some(11)), ("0", Some(0))] {
        assert_eq!(number(field.as_bytes()), value, "{field}");
    }
    for field in ["", "5x", "-1", "9 ", "08", "18446744073709551616"] {
        assert_eq!(number(field.as_bytes()), None, "{field}");
    }
}

#[test]
fn passwd_lines_give_user_ids() {
    // Breenix looks accounts up in /etc/passwd this way.
    let passwd = b"root:x:0:0:root:/root:/bin/sh\nbob:x:1001:1001::/home/bob:/bin/sh\nbad:x:many:1::/:/bin/sh\n";
    assert_eq!(passwd_uid(passwd, b"bob"), Some(1001));
    assert_eq!(passwd_uid(passwd, b"bo"), None);
    assert_eq!(passwd_uid(passwd, b"bad"), None);
    assert_eq!(passwd_uid(passwd, b""), None);
}

#[test]
fn usage_help_and_version() {
    // -h and no arguments are usage errors, as in the reference.
    let (status, out, err) = call(&["-h"]);
    assert_eq!((status, out.as_str()), (1, ""));
    assert!(err.starts_with("Usage: getsubids [-g] user\n"));
    assert_eq!(call(&[]).2, err);
    let (status, out, _) = call(&["--help"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("Usage: getsubids [-g] user\n"));
    let (status, out, _) = call(&["--version"]);
    assert_eq!(status, 0);
    assert!(out.starts_with("getsubids (Wonderland) "));
}
