//! One System V object for a case that lists them. The command must print its
//! row, so a listing of an empty table cannot pass.
use bu_case::Case;
use bu_machine::process::{ipc_create, ipc_ctl, Ipc, Query};
use std::io;

pub struct Object {
    kind: Ipc,
    id: i32,
    times: [String; 2],
}
/// Cases run with TZ=UTC.
fn minute() -> io::Result<String> {
    let now = std::time::UNIX_EPOCH.elapsed().map_err(io::Error::other)?;
    let minutes = now.as_secs() / 60;
    Ok(format!("{:02}:{:02}", minutes / 60 % 24, minutes % 60))
}
impl Object {
    pub fn create(case: &Case) -> io::Result<Option<Self>> {
        let Some(name) = case.env.get("BTEST_IPC") else {
            return Ok(None);
        };
        // A size in bytes, unused for a queue, or a number of semaphores.
        let (kind, size) = match name.to_str() {
            Some("segment") => (Ipc::Memory, 12 * 1024),
            Some("queue") => (Ipc::Queue, 0),
            Some("semaphores") => (Ipc::Semaphore, 5),
            _ => return Err(io::Error::other("invalid BTEST_IPC object")),
        };
        let before = minute()?;
        let mut object = Self {
            kind,
            id: ipc_create(kind, size, 0o640)?,
            times: [before.clone(), before],
        };
        object.times[1] = minute()?;
        Ok(Some(object))
    }
    /// Keep the heading and this object's row, with one space between fields.
    /// Name the values that differ between runs, after checking each one.
    pub fn normalize(&self, out: &[u8]) -> io::Result<Vec<u8>> {
        let values = Values {
            id: self.id,
            pid: std::process::id(),
            owner: bu_proc::Proc::new("/").user(bu_sys::user_ids().1)?,
            times: self.times.clone(),
            command: std::env::args_os()
                .map(|arg| arg.to_string_lossy().into_owned())
                .collect(),
        };
        Ok(normalize(out, &values))
    }
}
impl Drop for Object {
    fn drop(&mut self) {
        if let Err(e) = ipc_ctl(self.kind, self.id, Query::Remove) {
            eprintln!("btest: remove System V object {}: {e}", self.id);
        }
    }
}

/// What this run puts in the fields that differ between runs.
struct Values {
    id: i32,
    pid: u32,
    owner: Vec<u8>,
    /// The minutes in which the object can have been created.
    times: [String; 2],
    command: Vec<String>,
}

fn normalize(out: &[u8], values: &Values) -> Vec<u8> {
    let (id, pid) = (values.id.to_string(), values.pid.to_string());
    let command = values.command.join(" ");
    let command: Vec<_> = command.split_ascii_whitespace().collect();
    let mut rows = Vec::new();
    for line in out.split(|&b| b == b'\n') {
        let mut words: Vec<&[u8]> = line
            .split(|&b| b == b' ')
            .filter(|word| !word.is_empty())
            .collect();
        if words.get(1) == Some(&id.as_bytes()) {
            words[1] = b"{id}";
            if words.get(3) == Some(&values.owner.as_slice()) {
                words[3] = b"{owner}";
            }
            // Only a segment has a time, then its creator and that command.
            if let [_, _, _, _, _, _, time, creator, _, rest @ ..] = &mut words[..] {
                if values.times.iter().any(|t| t.as_bytes() == *time) {
                    *time = b"{time}";
                }
                if *creator == pid.as_bytes() {
                    *creator = b"{pid}";
                }
                if rest
                    .iter()
                    .copied()
                    .eq(command.iter().map(|s| s.as_bytes()))
                {
                    words.truncate(9);
                    words.push(b"{command}");
                }
            }
        } else if words.first() != Some(&b"KEY".as_slice()) {
            continue;
        }
        rows.extend(words.join(&b' '));
        rows.push(b'\n');
    }
    rows
}

#[test]
fn only_the_row_of_the_object_remains() {
    let out = b"KEY        ID PERMS     OWNER SIZE NATTCH STATUS CTIME CPID LPID COMMAND\n\
        0x00000001 7  rw------- root  4K        0        01:02    8    0 other\n\
        0x00000000 42 rw-r----- btest 12K       0        05:42   99    0 btest a b\n";
    let expected = "KEY ID PERMS OWNER SIZE NATTCH STATUS CTIME CPID LPID COMMAND\n\
        0x00000000 {id} rw-r----- {owner} 12K 0 {time} {pid} 0 {command}\n";
    let fixture = |id, pid| Values {
        id,
        pid,
        owner: b"btest".to_vec(),
        // Created as 05:41 became 05:42.
        times: ["05:41".into(), "05:42".into()],
        command: ["btest", "a b"].map(String::from).to_vec(),
    };
    let row = |from: &str, to: &str| {
        let text = String::from_utf8(out.to_vec()).unwrap();
        assert!(text.contains(from));
        normalize(text.replace(from, to).as_bytes(), &fixture(42, 99))
    };
    assert_eq!(normalize(out, &fixture(42, 99)), expected.as_bytes());
    assert_eq!(row("05:42", "05:41"), expected.as_bytes());
    for (from, to) in [
        ("05:42", "xx:yy"),
        ("05:42", "05:43"),
        ("btest a b", ""),
        ("btest a b", "btest a"),
        ("btest a b", "btest a b c"),
    ] {
        assert_ne!(row(from, to), expected.as_bytes(), "{from} as {to}");
    }
    assert_ne!(normalize(out, &fixture(43, 99)), expected.as_bytes());
    assert_ne!(normalize(out, &fixture(42, 98)), expected.as_bytes());
    assert!(normalize(b"", &fixture(42, 99)).is_empty());
}
