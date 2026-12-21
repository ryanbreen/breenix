use crate::Result;
use bu_case::{Case, Goldens};
use bu_proc::Proc;
use std::os::unix::ffi::OsStrExt;

// Commands with side effects must name only our worker. Reject additional
// operands, unanchored patterns, and broader selectors before expansion.
pub fn allowed(program: &str, case: &Case) -> bool {
    if cfg!(target_os = "freebsd") || case.script.is_some() {
        return false;
    }
    let args: Vec<_> = case.argv.iter().map(|a| a.as_bytes()).collect();
    match program {
        "pgrep" | "pidof" | "pidwait" | "pstree" | "pmap" | "pwdx" | "lsof" | "lsfd" => true,
        "pkill" => matches!(
            args.as_slice(),
            [b"-KILL", b"-x", b"-P", b"{parent}", b"{name}"]
                | [
                    b"--signal",
                    b"0",
                    b"-cf",
                    b"-P",
                    b"{parent}",
                    b"/{name} __fixture$"
                ]
                | [
                    b"-q",
                    b"42",
                    b"--signal",
                    b"KILL",
                    b"-ex",
                    b"-P",
                    b"{parent}",
                    b"{name}"
                ]
                | [b"-9", b"-u", b"btest", b"-x", b"-P", b"{parent}", b"{name}"]
        ),
        "killall" => matches!(
            args.as_slice(),
            [b"-9", b"-u", b"btest", b"{name}"]
                | [b"-r", b"-s", b"KILL", b"^{name}$"]
                | [b"-i" | b"-w", b"-s", b"KILL", b"{name}"]
        ),
        "fuser" => matches!(
            args.as_slice(),
            [b"-sk", b"{name}"]
                | [b"-s", b"-m", b"{fixture_exe}"]
                | [b"-s", b"-n", b"file", b"{fixture_exe}"]
                | [b"-v", b"{fixture_exe}"]
        ),
        "skill" => matches!(
            args.as_slice(),
            [b"-9", b"-n", b"-c", b"{name}", b"-p", b"{pid}"] | [b"-9", b"-p", b"{pid}"]
        ),
        "snice" => matches!(
            args.as_slice(),
            [b"-9", b"-n", b"-p", b"{pid}"] | [b"+18", b"-p", b"{pid}"]
        ),
        _ => false,
    }
}

// Translate the fixed guest account and init name from the capture to
// independently observed host values. Keep the original field widths.
pub fn localize(program: &str, case: &Case, goldens: &mut Goldens) -> Result<Vec<u8>> {
    let table = Proc::new("/");
    let login = table.user(bu_sys::user_ids().1)?;
    match (program, case.id.as_str()) {
        ("pstree", "leaf") => {
            let prefix = goldens
                .out
                .strip_suffix(b",btest)\n")
                .ok_or("unexpected owner")?;
            goldens.out = [prefix, b",", &login, b")\n"].concat();
        }
        ("pstree", "parents") => {
            if goldens.out != b"init" {
                return Err("unexpected ancestor capture".into());
            }
            let mut row = table.stat(std::process::id())?;
            while row.ppid != 0 {
                row = table.stat(row.ppid)?;
            }
            // The native table can include the kernel task above PID 1.
            if table.native() && table.entries("")?.iter().any(|entry| entry == "0") {
                row = table.stat(0)?;
            }
            goldens.out = row.comm.get(..4).ok_or("short root name")?.to_vec();
        }
        ("fuser", "verbose") => {
            let key = b" btest   ";
            let pos = goldens
                .err
                .windows(key.len())
                .position(|s| s == key)
                .ok_or("unexpected verbose owner")?;
            let mut padded = login.clone();
            padded.resize(login.len().max(8), b' ');
            goldens.err.splice(pos + 1..pos + key.len(), padded);
        }
        _ => {}
    }
    Ok(login)
}
