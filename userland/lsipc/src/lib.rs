//! lsipc(1). Use the same IPC_INFO and STAT_ANY enumeration as ipcs.
#![forbid(unsafe_code)]
use bu_sys::sysinfo::{ipc_ctl, ipc_entries, Ipc, Query};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
fn size(n: u64, bytes: bool) -> String {
    if bytes {
        return n.to_string();
    }
    let mut v = n as f64;
    for suffix in ["B", "K", "M", "G", "T", "P", "E"] {
        if v < 1024. {
            return format!("{}{suffix}", format!("{v:.1}").trim_end_matches(".0"));
        }
        v /= 1024.;
    }
    n.to_string()
}
fn fields(kind: Ipc, id: i32, r: &[u64; 16], owner: &[u8], bytes: bool) -> Vec<Vec<u8>> {
    // ipc_perm occupies the first six words on both supported LP64 ABIs.
    let mode = r[2] >> 32;
    let perms = b"rwxrwxrwx"
        .iter()
        .enumerate()
        .map(|(i, &c)| if mode & (256 >> i) == 0 { b'-' } else { c })
        .collect();
    let mut row = vec![
        format!("0x{:08x}", r[0] as u32).into_bytes(),
        id.to_string().into_bytes(),
        perms,
        owner.to_vec(),
    ];
    match kind {
        Ipc::Memory => {
            row.push(size(r[6], bytes).into_bytes());
            row.push(r[11].to_string().into_bytes());
            row.push(if mode & 0o1000 != 0 {
                b"dest".to_vec()
            } else {
                Vec::new()
            });
            row.push((r[10] as u32).to_string().into_bytes());
            row.push((r[10] >> 32).to_string().into_bytes())
        }
        Ipc::Queue => {
            row.push(size(r[9], bytes).into_bytes());
            row.push(r[10].to_string().into_bytes());
            row.push((r[12] as u32).to_string().into_bytes());
            row.push((r[12] >> 32).to_string().into_bytes())
        }
        Ipc::Semaphore => {
            // x86-64 pads each of the preceding timestamps.
            row.push(
                r[if cfg!(target_arch = "x86_64") { 10 } else { 8 }]
                    .to_string()
                    .into_bytes(),
            )
        }
    }
    row
}
const HELP: &str = "Usage: lsipc [-m | -q | -s] [-b] [-n]\nShow System V shared memory, message queues, or semaphore sets.\nWith no selection, show system usage and limits. -b shows bytes and -n hides the header.";

fn run(argv: impl Iterator<Item = OsString>) -> io::Result<()> {
    let mut choice = None;
    let mut bytes = false;
    let mut headings = true;
    let mut out = io::stdout().lock();
    for arg in argv.skip(1) {
        let kind = match arg.as_encoded_bytes() {
            b"-h" | b"--help" => return writeln!(out, "{HELP}"),
            b"-V" | b"--version" => {
                return writeln!(
                    out,
                    "{}",
                    bu_diag::version_line("lsipc", env!("CARGO_PKG_VERSION"))
                )
            }
            b"-b" | b"--bytes" => {
                bytes = true;
                continue;
            }
            b"-n" | b"--noheadings" => {
                headings = false;
                continue;
            }
            b"-m" | b"--shmems" => Ipc::Memory,
            b"-q" | b"--queues" => Ipc::Queue,
            b"-s" | b"--semaphores" => Ipc::Semaphore,
            _ => return Err(io::Error::other("invalid option")),
        };
        if choice.replace(kind).is_some() {
            return Err(io::Error::other(
                "mutually exclusive arguments: --posix-shmems --posix-mqueues --posix-semaphores --shmems --queues --semaphores",
            ));
        }
    }
    let Some(kind) = choice else {
        if headings {
            writeln!(out, "RESOURCE LIMIT USED USE%")?
        }
        for (label, k) in [
            ("MSGMNI", Ipc::Queue),
            ("SHMMNI", Ipc::Memory),
            ("SEMMNI", Ipc::Semaphore),
        ] {
            let (_, r) = ipc_ctl(k, 0, Query::Limits)?;
            let limit = match k {
                Ipc::Queue => u64::from(r[2] as u32),
                Ipc::Memory => r[2],
                Ipc::Semaphore => r[0] >> 32,
            };
            let used = ipc_entries(k)?.len();
            writeln!(
                out,
                "{label} {limit} {used} {:.2}%",
                used as f64 * 100. / limit.max(1) as f64
            )?
        }
        return Ok(());
    };
    let header = match kind {
        Ipc::Queue => "KEY ID PERMS OWNER USEDBYTES MSGS LSPID LRPID",
        Ipc::Memory => "KEY ID PERMS OWNER SIZE NATTCH STATUS CTIME CPID LPID COMMAND",
        Ipc::Semaphore => "KEY ID PERMS OWNER NSEMS",
    };
    let p = bu_proc::Proc::new("/");
    let mut rows = Vec::new();
    let zone = bu_time::Zone::load(std::env::var("TZ").ok().as_deref())
        .unwrap_or_else(|_| bu_time::Zone::utc());
    for (id, r) in ipc_entries(kind)? {
        let uid = (r[0] >> 32) as u32;
        let owner = p.user(uid).unwrap_or_else(|_| uid.to_string().into_bytes());
        let mut row = fields(kind, id, &r, &owner, bytes);
        if matches!(kind, Ipc::Memory) {
            let time = bu_time::Timestamp::new(r[9] as i64, 0)
                .and_then(|t| zone.format(t, "%H:%M"))
                .unwrap_or_default();
            row.insert(7, time.into_bytes());
            let mut command = p.cmdline(r[10] as u32).unwrap_or_default().join(&b' ');
            for byte in &mut command {
                if byte.is_ascii_control() {
                    *byte = b'?';
                }
            }
            row.push(command);
        }
        rows.push(row)
    }
    bu_proc::write_table(
        &mut out,
        &header.split_whitespace().collect::<Vec<_>>(),
        &rows,
        headings,
        &["KEY", "ID", "STATUS", "MSGS", "COMMAND"],
    )
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(argv) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("lsipc: {e}");
            ExitCode::FAILURE
        }
    }
}
#[cfg(test)]
mod tests;
