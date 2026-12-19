//! One System V object for a case that lists them. The command must print its
//! row, so a listing of an empty table cannot pass.
use bu_case::Case;
use bu_machine::process::{ipc_create, ipc_ctl, Ipc, Query};
use std::io;

pub struct Object {
    kind: Ipc,
    id: i32,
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
        let id = ipc_create(kind, size, 0o640)?;
        Ok(Some(Self { kind, id }))
    }
    /// Keep the heading and this object's row, with one space between fields.
    /// Name the values that differ between runs, after checking each one.
    pub fn normalize(&self, out: &[u8]) -> io::Result<Vec<u8>> {
        let owner = bu_proc::Proc::new("/").user(bu_sys::user_ids().1)?;
        Ok(normalize(out, self.id, &owner, std::process::id()))
    }
}
impl Drop for Object {
    fn drop(&mut self) {
        if let Err(e) = ipc_ctl(self.kind, self.id, Query::Remove) {
            eprintln!("btest: remove System V object {}: {e}", self.id);
        }
    }
}

fn normalize(out: &[u8], id: i32, owner: &[u8], pid: u32) -> Vec<u8> {
    let (id, pid) = (id.to_string(), pid.to_string());
    let mut rows = Vec::new();
    for line in out.split(|&b| b == b'\n') {
        let mut words: Vec<&[u8]> = line
            .split(|&b| b == b' ')
            .filter(|word| !word.is_empty())
            .collect();
        if words.get(1) == Some(&id.as_bytes()) {
            words[1] = b"{id}";
            if words.get(3) == Some(&owner) {
                words[3] = b"{owner}";
            }
            // Only a segment has a time, then its creator and that command.
            if matches!(words.get(6), Some([_, _, b':', _, _])) {
                words[6] = b"{time}";
                if words.get(7) == Some(&pid.as_bytes()) {
                    words[7] = b"{pid}";
                }
                words.truncate(9);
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
        0x00000000 {id} rw-r----- {owner} 12K 0 {time} {pid} 0\n";
    assert_eq!(normalize(out, 42, b"btest", 99), expected.as_bytes());
    assert_ne!(normalize(out, 43, b"btest", 99), expected.as_bytes());
    assert_ne!(normalize(out, 42, b"btest", 98), expected.as_bytes());
    assert!(normalize(b"", 42, b"btest", 99).is_empty());
}
