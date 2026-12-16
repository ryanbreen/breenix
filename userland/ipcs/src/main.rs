//! ipcs(1)
use bu_sys::process::{ipc_ctl, ipc_entries, Ipc, Query};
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
fn main() {
    if let Err(e) = run() {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"ipcs: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
        std::process::exit(1)
    }
}
fn run() -> Result<(), OsString> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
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
                println!("Usage: ipcs [-amqs] [-i ID] [-clptu] [-b | --human]\nInspect System V queues, shared memory and semaphore sets. Show owners, limits, process IDs or usage.");
                return Ok(());
            }
            "version" => {
                println!("ipcs {}", env!("CARGO_PKG_VERSION"));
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
                id = Some(
                    opt.value
                        .unwrap()
                        .to_str()
                        .and_then(|v| v.parse::<i32>().ok())
                        .ok_or("invalid id")?,
                )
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
    for tag in ["msg", "shm", "sem"] {
        if !tags.is_empty() && !tags.contains(&tag) {
            continue;
        }
        if let Some(n) = id {
            let (_, r) = ipc_ctl(kind(tag), n, Query::ById).map_err(|e| e.to_string())?;
            detail(tag, n, &r);
            continue;
        }
        if matches!(mode, "limits" | "summary") {
            info(tag, mode == "limits", bytes, human).map_err(|e| e.to_string())?;
            continue;
        }
        if mode == "pid" && tag == "sem" {
            println!();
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
                println!("\n------ {title} Creators/Owners --------");
                println!("{label:<10} perms      cuid       cgid       uid        gid       ");
            }
            "pid" => {
                let (name, fields) = if tag == "msg" {
                    (title, "lspid      lrpid     ")
                } else {
                    ("Shared Memory Creator/Last-op", "cpid       lpid      ")
                };
                println!("\n------ {name} PIDs --------");
                println!("{label:<10} owner      {fields}");
            }
            "time" => {
                let (name,fields)=match tag {
                    "msg"=>("Message Queues Send/Recv/Change","msqid    owner      send                 recv                 change              "),
                    "shm"=>("Shared Memory Attach/Detach/Change","shmid      owner      attached             detached             changed             "),
                    _=>("Semaphore Operation/Change","semid    owner      last-op                    last-changed              ")
                };
                println!("\n------ {name} Times --------\n{fields}");
            }
            _ => {
                let fields = match (tag, human) {
                    ("msg", true) => "size         messages    ",
                    ("msg", false) => "used-bytes   messages    ",
                    ("shm", true) => "size       nattch     status      ",
                    ("shm", false) => "bytes      nattch     status      ",
                    _ => "nsems     ",
                };
                println!("\n------ {title} --------");
                println!("key        {label:<10} owner      perms      {fields}");
            }
        }
        for (n, r) in ipc_entries(kind(tag)).map_err(|e| e.to_string())? {
            let key = r[0] as u32;
            let owner = (r[0] >> 32) as u32;
            let mode_bits = (r[2] >> 32) & 0o777;
            if mode == "creator" {
                println!(
                    "{n:<10} {mode_bits:<10o} {:<10} {:<10} {owner:<10} {:<10}",
                    r[1] >> 32,
                    r[2] as u32,
                    r[1] as u32
                );
                continue;
            }
            if mode == "time" && tag != "shm" {
                print!("{n:<8} ")
            } else if mode == "pid" || mode == "time" {
                print!("{n:<10} ")
            } else {
                print!("0x{key:08x} {n:<10} ")
            }
            let name = bu_proc::Proc::new("/")
                .user(owner)
                .unwrap_or_else(|_| owner.to_string().into_bytes());
            std::io::stdout()
                .write_all(&name)
                .map_err(|e| e.to_string())?;
            print!("{} ", " ".repeat(10usize.saturating_sub(name.len())));
            if mode == "pid" {
                let pair = r[if tag == "msg" { 12 } else { 10 }];
                println!("{:<10} {:<10}", pair as u32, pair >> 32);
                continue;
            }
            if mode == "time" {
                match tag {
                    "msg" => println!("{:<20} {:<20} {:<20}", date(r[6]), date(r[7]), date(r[8])),
                    "shm" => println!("{:<20} {:<20} {:<20}", date(r[7]), date(r[8]), date(r[9])),
                    _ => println!(
                        "{:<26} {:<26}",
                        date(r[6]),
                        date(r[if cfg!(target_arch = "x86_64") { 8 } else { 7 }])
                    ),
                }
                continue;
            }
            print!("{mode_bits:<10o} ");
            match tag {
                "msg" => println!("{:<12} {:<12}", size(r[9], human), r[10]),
                "shm" => println!(
                    "{:<10} {:<10} {:<12}",
                    size(r[6], human),
                    r[11],
                    if r[2] >> 32 & 0o1000 != 0 { "dest" } else { "" }
                ),
                _ => println!("{:<10}", sems(&r)),
            }
        }
    }
    println!();
    Ok(())
}
// libc crate ipc_perm, msqid_ds, shmid_ds and semid_ds on the two
// little-endian LP64 targets. x86 pads both semaphore timestamps.
fn sems(r: &[u64; 16]) -> u64 {
    r[if cfg!(target_arch = "x86_64") { 10 } else { 8 }]
}
fn detail(tag: &str, id: i32, r: &[u64; 16]) {
    println!(
        "\n{tag}id={id}\nuid={} gid={} cuid={} cgid={}\nmode={:o}",
        r[0] >> 32,
        r[1] as u32,
        r[1] >> 32,
        r[2] as u32,
        r[2] >> 32
    );
    match tag {
        "msg" => println!(
            "cbytes={} qbytes={} qnum={} lspid={} lrpid={}",
            r[9],
            r[11],
            r[10],
            r[12] as u32,
            r[12] >> 32
        ),
        "shm" => println!(
            "bytes={} lpid={} cpid={} nattch={}",
            r[6],
            r[10] >> 32,
            r[10] as u32,
            r[11]
        ),
        _ => println!("nsems = {}", sems(r)),
    }
}
fn info(tag: &str, limits: bool, bytes: bool, human: bool) -> std::io::Result<()> {
    let (_, r) = ipc_ctl(
        kind(tag),
        0,
        if limits { Query::Limits } else { Query::Usage },
    )?;
    // msgctl(2), semctl(2) pack pairs of int fields in each word.
    match (tag, limits) {
        ("msg", true) => {
            println!("\n------ Messages Limits --------");
            println!("max queues system wide = {}", r[2] as u32);
            println!(
                "max size of message (bytes) = {}",
                size(r[1] & 0xffff_ffff, human)
            );
            println!(
                "default max size of queue (bytes) = {}",
                size(r[1] >> 32, human)
            );
        }
        ("sem", true) => {
            println!("\n------ Semaphore Limits --------");
            println!("max number of arrays = {}", r[0] >> 32);
            println!("max semaphores per array = {}", r[2] as u32);
            println!("max semaphores system wide = {}", r[1] as u32);
            println!("max ops per semop call = {}", r[2] >> 32);
            println!("semaphore max value = {}", r[4] as u32);
        }
        ("shm", true) => {
            let (unit, scale) = if bytes || human {
                ("bytes", 1)
            } else {
                ("kbytes", 1024)
            };
            println!("\n------ Shared Memory Limits --------");
            println!("max number of segments = {}", r[2]);
            println!("max seg size ({unit}) = {}", size(r[0] / scale, human));
            println!("max total shared memory (pages) = {}", r[4]);
            println!("min seg size (bytes) = {}", r[1]);
        }
        ("msg", false) => {
            println!("\n------ Messages Status --------");
            println!(
                "allocated queues = {}\nused headers = {}",
                r[0] as u32,
                r[0] >> 32
            );
            println!("used space = {} bytes", size(r[3] & 0xffff_ffff, human));
        }
        ("sem", false) => {
            println!("\n------ Semaphore Status --------");
            println!(
                "used arrays = {}\nallocated semaphores = {}",
                r[3] >> 32,
                r[4] >> 32
            );
        }
        _ => {
            println!("\n------ Shared Memory Status --------");
            println!("segments allocated {}\npages allocated {}", r[0], r[1]);
            println!("pages resident  {}\npages swapped   {}", r[2], r[3]);
            println!("Swap performance: {} attempts\t {} successes", r[4], r[5]);
        }
    }
    Ok(())
}

fn date(sec: u64) -> String {
    if sec == 0 {
        return "Not set".into();
    }
    bu_time::Timestamp::new(sec as i64, 0)
        .and_then(|t| bu_time::Zone::utc().format(t, "%a %b %e %T"))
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
