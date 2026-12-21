//! The shadow-utils account tools refuse a relative `-P`/`--prefix`. The
//! container runs each case in `/work`, the scratch tree, so a relative
//! prefix `db` names the same directory as `/work/db`. The capture passes the
//! absolute spelling to the reference and maps it back in its output, so the
//! goldens name the prefix as the case does.
use std::ffi::{OsStr, OsString};

const PREFIXED: &[&str] = &[
    "passwd",
    "chpasswd",
    "chgpasswd",
    "newusers",
    "useradd",
    "usermod",
    "userdel",
    "groupadd",
    "groupmod",
    "groupdel",
    "chage",
    "grpck",
    "pwck",
];

/// An absolute spelling and the case's relative one, as bytes.
pub(crate) type Pair = (Vec<u8>, Vec<u8>);

pub(crate) fn rooted(program: &str) -> bool {
    matches!(
        program,
        "chgpasswd" | "pwconv" | "pwunconv" | "grpconv" | "grpunconv" | "faillog"
    )
}

pub(crate) fn fixture_root(args: &[OsString]) -> bool {
    matches!(args, [key, dir, ..] if (key == "-R" || key == "--root") && dir == "db")
}

/// Each rewritten argument, and the `(absolute, relative)` byte pairs to map
/// back in the captured streams.
pub(crate) fn absolute_prefix(program: &str, args: &[OsString]) -> (Vec<OsString>, Vec<Pair>) {
    if fixture_root(args) {
        if matches!(program, "expiry" | "lslogins" | "newusers" | "groupmems") {
            return (args[2..].to_vec(), Vec::new());
        }
        if rooted(program) {
            let mut words = args.to_vec();
            words[1] = "/work/db".into();
            return (words, vec![(b"/work/db".to_vec(), b"db".to_vec())]);
        }
    }
    let mut out = Vec::with_capacity(args.len());
    let mut restore = Vec::new();
    if !PREFIXED.contains(&program) {
        return (args.to_vec(), restore);
    }
    let mut absolute = |path: &OsStr| -> OsString {
        let bytes = path.as_encoded_bytes();
        if bytes.is_empty() || bytes[0] == b'/' {
            return path.to_owned();
        }
        let mut full = b"/work/".to_vec();
        full.extend_from_slice(bytes);
        restore.push((full.clone(), bytes.to_vec()));
        bu_sys::os_string(full)
    };
    let mut next_is_prefix = false;
    for arg in args {
        let bytes = arg.as_encoded_bytes();
        if next_is_prefix {
            out.push(absolute(arg));
            next_is_prefix = false;
        } else if bytes == b"--" {
            out.extend(args[out.len()..].iter().cloned());
            break;
        } else if bytes == b"-P" || bytes == b"--prefix" {
            out.push(arg.clone());
            next_is_prefix = true;
        } else if let Some(path) = bytes.strip_prefix(b"--prefix=") {
            let path = bu_sys::os_str(path);
            let mut joined = OsString::from("--prefix=");
            joined.push(absolute(path));
            out.push(joined);
        } else {
            out.push(arg.clone());
        }
    }
    (out, restore)
}

/// Replace each absolute prefix the reference printed with the case's spelling.
pub(crate) fn restore(stream: &mut Vec<u8>, pairs: &[Pair]) {
    for (absolute, relative) in pairs {
        let mut result = Vec::with_capacity(stream.len());
        let mut rest = &stream[..];
        while let Some(at) = rest
            .windows(absolute.len())
            .position(|w| w == &absolute[..])
        {
            result.extend_from_slice(&rest[..at]);
            result.extend_from_slice(relative);
            rest = &rest[at + absolute.len()..];
        }
        result.extend_from_slice(rest);
        *stream = result;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_prefixes_become_absolute_and_map_back() {
        let args: Vec<OsString> = ["-P", "db", "--prefix=x/y", "-S", "/abs", "--", "-P", "z"]
            .iter()
            .map(OsString::from)
            .collect();
        let (out, pairs) = absolute_prefix("passwd", &args);
        let want: Vec<OsString> = [
            "-P",
            "/work/db",
            "--prefix=/work/x/y",
            "-S",
            "/abs",
            "--",
            "-P",
            "z",
        ]
        .iter()
        .map(OsString::from)
        .collect();
        assert_eq!(out, want);
        let mut stream = b"(/work/db//home/test) /work/x/y /work/dbx".to_vec();
        restore(&mut stream, &pairs);
        assert_eq!(stream, b"(db//home/test) x/y dbx");
        assert_eq!(absolute_prefix("gpasswd", &args).0, args);
    }

    #[test]
    fn prefixes_that_are_not_utf8_keep_their_bytes() {
        use std::os::unix::ffi::{OsStrExt, OsStringExt};
        let args = vec![
            OsString::from("-P"),
            OsString::from_vec(b"d\xffb".to_vec()),
            OsString::from_vec(b"--prefix=x\xfe".to_vec()),
        ];
        let (out, pairs) = absolute_prefix("useradd", &args);
        let bytes: Vec<&[u8]> = out.iter().map(|a| a.as_bytes()).collect();
        assert_eq!(
            bytes,
            [&b"-P"[..], b"/work/d\xffb", b"--prefix=/work/x\xfe"]
        );
        let mut stream = b"/work/d\xffb /work/x\xfe".to_vec();
        restore(&mut stream, &pairs);
        assert_eq!(stream, b"d\xffb x\xfe");
    }
}
