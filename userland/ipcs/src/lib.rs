//! ipcs(1)
#![forbid(unsafe_code)]
use bu_sys::sysinfo::{ipc_ctl, ipc_entries, Ipc, Query};
fn kind(tag: &str) -> Ipc {
    match tag {
        "msg" => Ipc::Queue,
        "shm" => Ipc::Memory,
        "sem" => Ipc::Semaphore,
        _ => unreachable!(),
    }
}
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, io::Write};
pub fn main(argv: impl Iterator<Item = OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    let mut out = bu_diag::Reports::default();
    let status = if let Err(e) = run(argv, &mut out) {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"ipcs: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    };
    out.finish(&bu_diag::Diagnostics(env!("CARGO_PKG_NAME")), status)
}
fn run(argv: impl Iterator<Item = OsString>, out: &mut bu_diag::Reports) -> Result<(), OsString> {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = bu_opt::parse_native(
        &[
            Spec::new("shmems", Some('m'), Flag),
            Spec::new("queues", Some('q'), Flag),
            Spec::new("semaphores", Some('s'), Flag),
            Spec::new("all", Some('a'), Flag),
            Spec::new("id", Some('i'), Required),
            Spec::new("creator", Some('c'), Flag),
            Spec::new("limits", Some('l'), Flag),
            Spec::new("pid", Some('p'), Flag),
            Spec::new("summary", Some('u'), Flag),
            Spec::new("time", Some('t'), Flag),
            Spec::new("human", None, Flag),
            Spec::new("bytes", Some('b'), Flag),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        &args,
        false,
        |_| false,
    )?;
    for opt in &parsed.options {
        match opt.name {
            "help" => {
                out.line(format_args!("Usage: ipcs [-amqs] [-i ID] [-clptu] [-b | --human]\nInspect System V queues, shared memory and semaphore sets. Show owners, limits, process IDs or usage."));
                return Ok(());
            }
            "version" => {
                out.line(format_args!(
                    "{}",
                    bu_diag::version_line("ipcs", env!("CARGO_PKG_VERSION"))
                ));
                return Ok(());
            }
            _ => {}
        }
    }
    if !parsed.operands.is_empty() {
        return Err("unexpected argument".into());
    }
    let mut tags = vec![];
    let mut mode = "";
    let mut id = None;
    let mut bytes = false;
    let mut human = false;
    for opt in parsed.options {
        match opt.name {
            "all" => tags.extend(["msg", "shm", "sem"]),
            "queues" => tags.push("msg"),
            "shmems" => tags.push("shm"),
            "semaphores" => tags.push("sem"),
            "id" => {
                let value = opt.value.unwrap();
                id = Some(value.to_str().and_then(|v| v.parse::<i32>().ok()).ok_or_else(|| {
                    let mut e = OsString::from("failed to parse id argument: '");
                    e.push(value);
                    e.push("'");
                    e
                })?)
            }
            "bytes" => bytes = true,
            "human" => human = true,
            v => mode = v,
        }
    }
    if bytes && human {
        return Err("conflicting size formats".into());
    }
    if id.is_some() && tags.len() != 1 {
        return Err("select one resource with -i".into());
    }
    let zone = if mode == "time" || id.is_some() {
        bu_time::Zone::load(std::env::var("TZ").ok().as_deref()).map_err(|_| "invalid time zone")?
    } else {
        bu_time::Zone::utc()
    };
    for tag in ["msg", "shm", "sem"] {
        if !tags.is_empty() && !tags.contains(&tag) {
            continue;
        }
        if let Some(n) = id {
            match ipc_ctl(kind(tag), n, Query::ById) {
                Ok((_, r)) => detail(out, tag, n, &r, &zone).map_err(|e| e.to_string())?,
                Err(e) if bu_sys::sysinfo::ipc_missing(&e) => {
                    eprintln!("ipcs: id {n} not found");
                    return Ok(());
                }
                Err(e) => return Err(e.to_string().into()),
            }
            continue;
        }
        if matches!(mode, "limits" | "summary") {
            info(out, tag, mode == "limits", bytes, human).map_err(|e| e.to_string())?;
            continue;
        }
        if mode == "pid" && tag == "sem" {
            out.line(format_args!(""));
            continue;
        }
        let title = match tag {
            "msg" => "Message Queues",
            "shm" => "Shared Memory Segments",
            _ => "Semaphore Arrays",
        };
        let label = match tag {
            "msg" => "msqid",
            "shm" => "shmid",
            _ => "semid",
        };
        match mode {
            "creator" => {
                let title = if tag == "shm" {
                    "Shared Memory Segment"
                } else {
                    title
                };
                out.line(format_args!("\n------ {title} Creators/Owners --------"));
                out.line(format_args!(
                    "{label:<10} perms      cuid       cgid       uid        gid       "
                ));
            }
            "pid" => {
                let (name, fields) = if tag == "msg" {
                    (title, "lspid      lrpid     ")
                } else {
                    ("Shared Memory Creator/Last-op", "cpid       lpid      ")
                };
                out.line(format_args!("\n------ {name} PIDs --------"));
                out.line(format_args!("{label:<10} owner      {fields}"));
            }
            "time" => {
                let (name,fields)=match tag {
                    "msg"=>("Message Queues Send/Recv/Change","msqid    owner      send                 recv                 change              "),
                    "shm"=>("Shared Memory Attach/Detach/Change","shmid      owner      attached             detached             changed             "),
                    _=>("Semaphore Operation/Change","semid    owner      last-op                    last-changed              ")
                };
                out.line(format_args!("\n------ {name} Times --------\n{fields}"));
            }
            _ => {
                let fields = match (tag, human) {
                    ("msg", true) => "size         messages    ",
                    ("msg", false) => "used-bytes   messages    ",
                    ("shm", true) => "size       nattch     status      ",
                    ("shm", false) => "bytes      nattch     status      ",
                    _ => "nsems     ",
                };
                out.line(format_args!("\n------ {title} --------"));
                out.line(format_args!(
                    "key        {label:<10} owner      perms      {fields}"
                ));
            }
        }
        for (n, r) in ipc_entries(kind(tag)).map_err(|e| e.to_string())? {
            let key = r[0] as u32;
            let owner = (r[0] >> 32) as u32;
            let mode_bits = (r[2] >> 32) & 0o777;
            if mode == "creator" {
                out.line(format_args!(
                    "{n:<10} {mode_bits:<10o} {:<10} {:<10} {owner:<10} {:<10}",
                    r[1] >> 32,
                    r[2] as u32,
                    r[1] as u32
                ));
                continue;
            }
            if mode == "time" && tag != "shm" {
                out.bytes(&[format!("{n:<8} ").as_bytes()])
            } else if mode == "pid" || mode == "time" {
                out.bytes(&[format!("{n:<10} ").as_bytes()])
            } else {
                out.bytes(&[format!("0x{key:08x} {n:<10} ").as_bytes()])
            }
            let name = bu_proc::Proc::new("/")
                .user(owner)
                .unwrap_or_else(|_| owner.to_string().into_bytes());
            out.bytes(&[&name]);
            out.bytes(&[format!("{} ", " ".repeat(10usize.saturating_sub(name.len()))).as_bytes()]);
            if mode == "pid" {
                let pair = r[if tag == "msg" { 12 } else { 10 }];
                out.line(format_args!("{:<10} {:<10}", pair as u32, pair >> 32));
                continue;
            }
            if mode == "time" {
                let date = |sec| date(&zone, sec, tag == "sem");
                match tag {
                    "msg" => out.line(format_args!(
                        "{:<20} {:<20} {:<20}",
                        date(r[6]),
                        date(r[7]),
                        date(r[8])
                    )),
                    "shm" => out.line(format_args!(
                        "{:<20} {:<20} {:<20}",
                        date(r[7]),
                        date(r[8]),
                        date(r[9])
                    )),
                    _ => out.line(format_args!(
                        " {:<26} {:<26}",
                        date(r[6]),
                        date(r[if cfg!(target_arch = "x86_64") { 8 } else { 7 }])
                    )),
                }
                continue;
            }
            out.bytes(&[format!("{mode_bits:<10o} ").as_bytes()]);
            match tag {
                "msg" => out.line(format_args!("{:<12} {:<12}", size(r[9], human), r[10])),
                "shm" => out.line(format_args!(
                    "{:<10} {:<10} {:<12}",
                    size(r[6], human),
                    r[11],
                    if r[2] >> 32 & 0o1000 != 0 { "dest" } else { "" }
                )),
                _ => out.line(format_args!("{:<10}", sems(&r))),
            }
        }
    }
    out.line(format_args!(""));
    Ok(())
}
// libc crate ipc_perm, msqid_ds, shmid_ds and semid_ds on the two
// little-endian LP64 targets. x86 pads both semaphore timestamps.
fn sems(r: &[u64; 16]) -> u64 {
    r[if cfg!(target_arch = "x86_64") { 10 } else { 8 }]
}
fn detail(
    out: &mut bu_diag::Reports,
    tag: &str,
    id: i32,
    r: &[u64; 16],
    zone: &bu_time::Zone,
) -> std::io::Result<()> {
    let uid = r[0] >> 32;
    let gid = r[1] as u32;
    let cuid = r[1] >> 32;
    let cgid = r[2] as u32;
    let mode = (r[2] >> 32) & 0xffff;
    let perms = mode & 0o777;
    let time = |i: usize| date(zone, r[i], true);
    match tag {
        "msg" => {
            out.line(format_args!("\nMessage Queue msqid={id}\nuid={uid}\tgid={gid}\tcuid={cuid}\tcgid={cgid}\tmode=0{mode:o}"));
            out.line(format_args!(
                "cbytes={}\tqbytes={}\tqnum={}\tlspid={}\tlrpid={}",
                r[9],
                r[11],
                r[10],
                r[12] as u32,
                r[12] >> 32
            ));
            out.line(format_args!(
                "send_time={:<26}\nrcv_time={:<26}\nchange_time={:<26}",
                time(6),
                time(7),
                time(8)
            ));
        }
        "shm" => {
            out.line(format_args!("\nShared memory Segment shmid={id}\nuid={uid}\tgid={gid}\tcuid={cuid}\tcgid={cgid}"));
            out.line(format_args!("mode=0{mode:o}\taccess_perms=0{perms:o}"));
            out.line(format_args!(
                "bytes={}\tlpid={}\tcpid={}\tnattch={}",
                r[6],
                r[10] >> 32,
                r[10] as u32,
                r[11]
            ));
            out.line(format_args!(
                "att_time={:<26}\ndet_time={:<26}\nchange_time={:<26}",
                time(7),
                time(8),
                time(9)
            ));
        }
        _ => {
            out.line(format_args!(
                "\nSemaphore Array semid={id}\nuid={uid}\t gid={gid}\t cuid={cuid}\t cgid={cgid}"
            ));
            out.line(format_args!(
                "mode=0{mode:o}, access_perms=0{perms:o}\nnsems = {}",
                sems(r)
            ));
            out.line(format_args!(
                "otime = {:<26}\nctime = {:<26}",
                time(6),
                time(if cfg!(target_arch = "x86_64") { 8 } else { 7 })
            ));
            out.line(format_args!(
                "semnum     value      ncount     zcount     {:<10}",
                "pid"
            ));
            for index in 0..sems(r) {
                let [value, ncount, zcount, pid] =
                    bu_sys::sysinfo::semaphore_status(id, index)?;
                out.line(format_args!(
                    "{index:<10} {value:<10} {ncount:<10} {zcount:<10} {pid:<10}"
                ));
            }
        }
    }
    Ok(())
}
fn info(
    out: &mut bu_diag::Reports,
    tag: &str,
    limits: bool,
    bytes: bool,
    human: bool,
) -> std::io::Result<()> {
    let (_, r) = ipc_ctl(
        kind(tag),
        0,
        if limits { Query::Limits } else { Query::Usage },
    )?;
    // msgctl(2), semctl(2) pack pairs of int fields in each word.
    match (tag, limits) {
        ("msg", true) => {
            out.line(format_args!("\n------ Messages Limits --------"));
            out.line(format_args!("max queues system wide = {}", r[2] as u32));
            out.line(format_args!(
                "max size of message (bytes) = {}",
                size(r[1] & 0xffff_ffff, human)
            ));
            out.line(format_args!(
                "default max size of queue (bytes) = {}",
                size(r[1] >> 32, human)
            ));
        }
        ("sem", true) => {
            out.line(format_args!("\n------ Semaphore Limits --------"));
            out.line(format_args!("max number of arrays = {}", r[0] >> 32));
            out.line(format_args!("max semaphores per array = {}", r[2] as u32));
            out.line(format_args!("max semaphores system wide = {}", r[1] as u32));
            out.line(format_args!("max ops per semop call = {}", r[2] >> 32));
            out.line(format_args!("semaphore max value = {}", r[4] as u32));
        }
        ("shm", true) => {
            let (unit, scale) = if bytes || human {
                ("bytes", 1)
            } else {
                ("kbytes", 1024)
            };
            out.line(format_args!("\n------ Shared Memory Limits --------"));
            out.line(format_args!("max number of segments = {}", r[2]));
            out.line(format_args!(
                "max seg size ({unit}) = {}",
                size(r[0] / scale, human)
            ));
            out.line(format_args!("max total shared memory (pages) = {}", r[4]));
            out.line(format_args!("min seg size (bytes) = {}", r[1]));
        }
        ("msg", false) => {
            out.line(format_args!("\n------ Messages Status --------"));
            out.line(format_args!(
                "allocated queues = {}\nused headers = {}",
                r[0] as u32,
                r[0] >> 32
            ));
            out.line(format_args!(
                "used space = {} bytes",
                size(r[3] & 0xffff_ffff, human)
            ));
        }
        ("sem", false) => {
            out.line(format_args!("\n------ Semaphore Status --------"));
            out.line(format_args!(
                "used arrays = {}\nallocated semaphores = {}",
                r[3] >> 32,
                r[4] >> 32
            ));
        }
        _ => {
            out.line(format_args!("\n------ Shared Memory Status --------"));
            out.line(format_args!(
                "segments allocated {}\npages allocated {}",
                r[0], r[1]
            ));
            out.line(format_args!(
                "pages resident  {}\npages swapped   {}",
                r[2], r[3]
            ));
            out.line(format_args!(
                "Swap performance: {} attempts\t {} successes",
                r[4], r[5]
            ));
        }
    }
    Ok(())
}

fn date(zone: &bu_time::Zone, sec: u64, full: bool) -> String {
    if sec == 0 {
        return "Not set".into();
    }
    bu_time::Timestamp::new(sec as i64, 0)
        .and_then(|t| zone.format(t, if full { "%a %b %e %T %Y" } else { "%b %e %T" }))
        .unwrap_or_else(|_| sec.to_string())
}

fn size(n: u64, human: bool) -> String {
    if !human {
        return n.to_string();
    }
    let mut amount = n as f64;
    for unit in ["B", "K", "M", "G", "T", "P", "E"] {
        if amount < 1024.0 {
            return format!("{}{unit}", format!("{amount:.1}").trim_end_matches(".0"));
        }
        amount /= 1024.0;
    }
    n.to_string()
}
