//! The running macOS system in proc(5) form. bu-sys reads the native
//! process table, and this module writes the records in the formats that
//! proc_pid_stat(5), proc_pid_status(5), proc_pid_maps(5), proc_uptime(5),
//! proc_meminfo(5), proc_loadavg(5), and proc_stat(5) describe. A value
//! macOS does not keep is 0 in a fixed-position record and absent from a
//! keyed one. Files with no macOS counterpart, such as smaps and io, do
//! not exist here. A task directory is named by the thread's 64-bit ID, as
//! pthread_threadid_np(3) reports it.
use crate::{Internet, Open};
use bu_sys::procinfo as host;
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, Result},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

/// proc(5) USER_HZ, the clock tick of the time fields.
const HZ: u64 = 100;
/// proc_pid_stat(5) and proc_pid_statm(5) count 4 KiB pages.
const PAGE: u64 = 4096;

fn missing() -> io::Error {
    io::ErrorKind::NotFound.into()
}

/// The words of a relative proc path. `self` names this process.
fn words(name: &Path) -> Result<Vec<Vec<u8>>> {
    name.components()
        .filter(|c| !matches!(c, Component::CurDir))
        .map(|c| match c {
            Component::Normal(w) if w == "self" => Ok(std::process::id().to_string().into_bytes()),
            Component::Normal(w) => Ok(w.as_bytes().to_vec()),
            _ => Err(missing()),
        })
        .collect()
}

fn pid(word: &[u8]) -> Option<u32> {
    std::str::from_utf8(word).ok()?.parse().ok()
}

fn fd(word: &[u8]) -> Result<i32> {
    std::str::from_utf8(word)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(missing)
}

/// KERN_PROCARGS2 refuses another account's process with EINVAL. Report
/// that as the permission failure it is.
fn arguments(pid: u32) -> Result<(host::Strings, host::Strings)> {
    host::arguments(pid).map_err(|e| {
        if e.kind() == io::ErrorKind::InvalidInput {
            io::ErrorKind::PermissionDenied.into()
        } else {
            e
        }
    })
}

fn joined(strings: Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = Vec::new();
    for s in strings {
        out.extend_from_slice(&s);
        out.push(0);
    }
    out
}

fn since_boot(boot: (i64, i64), at: (u64, u64)) -> u64 {
    let micros = (at.0 as i64 - boot.0) * 1_000_000 + (at.1 as i64 - boot.1);
    micros.max(0) as u64 * HZ / 1_000_000
}

/// proc_pid_stat(5) tty_nr: minor bits 0-7 and 20-31, major bits 8-19.
fn tty(terminal: Option<(u32, u32)>) -> u32 {
    terminal.map_or(0, |(major, minor)| {
        (minor & 0xff) | ((major & 0xfff) << 8) | ((minor & !0xff) << 12)
    })
}

/// proc_pid_stat(5) for the process, or for one of its threads as in
/// task/TID/stat: the thread's ID, name, state, and processor time.
fn stat(task: &host::Task, thread: Option<&host::Thread>) -> Result<Vec<u8>> {
    let boot = host::boot_time()?;
    let c = task.counters.as_ref();
    let ticks = |ns: u64| ns / (1_000_000_000 / HZ);
    let mut fields = vec![0u64; 49];
    // Field n of proc_pid_stat(5) is fields[n - 4], from ppid onward.
    let mut set = |n: usize, value: u64| fields[n - 4] = value;
    set(4, task.ppid.into());
    set(5, task.pgid.into());
    set(6, task.sid.into());
    set(7, tty(task.terminal).into());
    set(8, task.terminal_group.into());
    if let Some(c) = c {
        set(10, c.faults);
        set(12, c.pageins);
        set(14, ticks(c.user_ns));
        set(15, ticks(c.system_ns));
        set(20, c.threads.into());
        set(23, c.virtual_bytes);
        set(24, c.resident_bytes / PAGE);
    }
    set(22, since_boot(boot, task.start));
    let (id, comm, state) = match thread {
        Some(t) => {
            set(14, ticks(t.user_ns));
            set(15, ticks(t.system_ns));
            // An unnamed thread shows the process name, as on Linux.
            let name = if t.name.is_empty() {
                &task.comm
            } else {
                &t.name
            };
            (t.id, name, t.state)
        }
        None => (task.pid.into(), &task.comm, task.state),
    };
    let mut out = format!("{id} (").into_bytes();
    out.extend_from_slice(comm);
    out.extend_from_slice(format!(") {}", state as char).as_bytes());
    for (i, value) in fields.iter().enumerate() {
        let n = i + 4;
        // Priority and nice are signed. A normal Linux task's priority is
        // 20 more than its nice value.
        match n {
            18 => out.extend_from_slice(format!(" {}", 20 + task.nice).as_bytes()),
            19 => out.extend_from_slice(format!(" {}", task.nice).as_bytes()),
            _ => out.extend_from_slice(format!(" {value}").as_bytes()),
        }
    }
    out.push(b'\n');
    Ok(out)
}

fn status(task: &host::Task) -> Vec<u8> {
    let state = match task.state {
        b'R' => "R (running)",
        b'T' => "T (stopped)",
        b'Z' => "Z (zombie)",
        _ => "S (sleeping)",
    };
    let mut out = b"Name:\t".to_vec();
    out.extend_from_slice(&task.comm);
    let [ruid, euid, suid] = task.uid;
    let [rgid, egid, sgid] = task.gid;
    // The file system IDs follow the effective IDs.
    out.extend_from_slice(
        format!(
            "\nState:\t{state}\nTgid:\t{pid}\nPid:\t{pid}\nPPid:\t{ppid}\n\
             Uid:\t{ruid}\t{euid}\t{suid}\t{euid}\nGid:\t{rgid}\t{egid}\t{sgid}\t{egid}\n",
            pid = task.pid,
            ppid = task.ppid,
        )
        .as_bytes(),
    );
    if let Some(c) = &task.counters {
        out.extend_from_slice(
            format!(
                "VmSize:\t{} kB\nVmRSS:\t{} kB\nThreads:\t{}\n",
                c.virtual_bytes / 1024,
                c.resident_bytes / 1024,
                c.threads
            )
            .as_bytes(),
        );
    }
    out
}

fn maps(pid: u32) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for r in host::regions(pid)? {
        let bit = |mask: u32, c: u8| if r.protection & mask != 0 { c } else { b'-' };
        out.extend_from_slice(
            format!(
                "{:08x}-{:08x} {}{}{}{} {:08x} {:02x}:{:02x} {}",
                r.start,
                r.end,
                bit(1, b'r') as char,
                bit(2, b'w') as char,
                bit(4, b'x') as char,
                if r.shared { 's' } else { 'p' },
                r.offset,
                r.device >> 24,
                r.device & 0xff_ffff,
                r.inode,
            )
            .as_bytes(),
        );
        if !r.path.is_empty() {
            out.push(b' ');
            out.extend_from_slice(&r.path);
        }
        out.push(b'\n');
    }
    Ok(out)
}

/// proc_pid_fd(5) link text. Pipes and sockets carry the kernel's handle
/// where Linux shows an inode.
fn link_text(d: &host::Descriptor) -> Vec<u8> {
    match d.kind {
        "vnode" => d.path.clone(),
        "pipe" | "socket" => format!("{}:[{}]", d.kind, d.handle).into_bytes(),
        kind => format!("anon_inode:[{kind}]").into_bytes(),
    }
}

/// proc_pid_fdinfo(5): position, octal open(2) access mode, and inode.
fn fdinfo(d: &host::Descriptor) -> Vec<u8> {
    // Kernel FREAD and FWRITE to O_RDONLY, O_WRONLY, and O_RDWR.
    let access = match d.flags & 3 {
        2 => 1,
        3 => 2,
        _ => 0,
    };
    let mut out = format!("pos:\t{}\nflags:\t0{access:o}\n", d.offset.max(0));
    if d.inode != 0 {
        out.push_str(&format!("ino:\t{}\n", d.inode));
    }
    out.into_bytes()
}

fn link(d: &host::Descriptor) -> PathBuf {
    PathBuf::from(OsString::from_vec(link_text(d)))
}

fn status_of(target: &Path) -> Result<fs::Metadata> {
    if !target.is_absolute() {
        return Err(missing());
    }
    fs::metadata(target)
}

/// The link text of every descriptor.
pub fn links(pid: u32) -> Result<BTreeMap<u32, PathBuf>> {
    let list = host::descriptors(pid)?;
    Ok(list.iter().map(|d| (d.fd as u32, link(d))).collect())
}

fn internet(s: &host::Internet) -> Internet {
    let tcp = s.protocol == 6;
    let peer = (!s.peer.ip().is_unspecified() || s.peer.port() != 0).then_some(s.peer);
    Internet {
        tcp,
        local: s.local,
        peer,
        // The three TCP states observed here, as Linux numbers them. Any other
        // is 0, which has no name. Linux shows a UDP socket as established (1)
        // when it has a peer, and as closed (7) when it has none.
        state: match (tcp, s.state) {
            (true, 1) => 10,
            (true, 4) => 1,
            (true, 5) => 8,
            (true, _) => 0,
            (false, _) if peer.is_some() => 1,
            (false, _) => 7,
        },
    }
}

/// Every descriptor's records, from one listing.
pub fn open_files(pid: u32) -> Result<BTreeMap<u32, Open>> {
    let open = |d: &host::Descriptor| {
        let path = link(d);
        let metadata = status_of(&path).ok();
        let info = Some(fdinfo(d));
        (
            d.fd as u32,
            Open {
                path,
                metadata,
                info,
                internet: d.internet.as_ref().map(internet),
            },
        )
    };
    Ok(host::descriptors(pid)?.iter().map(open).collect())
}

fn uptime() -> Result<Vec<u8>> {
    let boot = host::boot_time()?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?;
    let up = now.as_secs_f64() - (boot.0 as f64 + boot.1 as f64 / 1e6);
    // The second value is idle time summed over the processors.
    let idle: u64 = host::processor_ticks()?.iter().map(|t| t[2]).sum();
    Ok(format!("{:.2} {:.2}\n", up.max(0.), idle as f64 / HZ as f64).into_bytes())
}

fn meminfo() -> Result<Vec<u8>> {
    let m = host::memory()?;
    let mut out = String::new();
    for (key, bytes) in [
        ("MemTotal", m.total),
        ("MemFree", m.free),
        ("MemAvailable", m.available),
        ("Cached", m.file_backed),
        ("Active", m.active),
        ("Inactive", m.inactive),
        ("Mlocked", m.wired),
        ("SwapTotal", m.swap_total),
        ("SwapFree", m.swap_free),
    ] {
        out.push_str(&format!("{key}:{:>16} kB\n", bytes / 1024));
    }
    Ok(out.into_bytes())
}

fn system_stat() -> Result<Vec<u8>> {
    // proc_stat(5) order: user, nice, system, idle, then iowait, irq,
    // softirq, steal, guest, and guest_nice, which macOS does not count.
    let cpus = host::processor_ticks()?;
    let row = |name: &str, t: [u64; 4]| {
        format!("{name} {} {} {} {} 0 0 0 0 0 0\n", t[0], t[3], t[1], t[2])
    };
    let mut sum = [0u64; 4];
    for t in &cpus {
        for (s, v) in sum.iter_mut().zip(t) {
            *s += v;
        }
    }
    let mut out = row("cpu ", sum);
    for (i, t) in cpus.iter().enumerate() {
        out.push_str(&row(&format!("cpu{i}"), *t));
    }
    let running = host::pids()?
        .into_iter()
        .filter(|&p| host::task(p).is_ok_and(|t| t.state == b'R'))
        .count();
    out.push_str(&format!(
        "btime {}\nprocs_running {running}\n",
        host::boot_time()?.0
    ));
    Ok(out.into_bytes())
}

fn loadavg() -> Result<Vec<u8>> {
    let [a, b, c] = bu_sys::load_averages()?;
    Ok(format!("{a:.2} {b:.2} {c:.2}\n").into_bytes())
}

pub fn read(name: &Path) -> Result<Vec<u8>> {
    let w = words(name)?;
    let w: Vec<&[u8]> = w.iter().map(Vec::as_slice).collect();
    match w.as_slice() {
        [b"uptime"] => uptime(),
        [b"meminfo"] => meminfo(),
        [b"stat"] => system_stat(),
        [b"loadavg"] => loadavg(),
        [b"net", ..] => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "socket tables are not available on macOS",
        )),
        [p, rest @ ..] => {
            let pid = pid(p).ok_or_else(missing)?;
            match rest {
                [b"stat"] => stat(&host::task(pid)?, None),
                [b"task", t, b"stat"] => {
                    let id = std::str::from_utf8(t)
                        .ok()
                        .and_then(|s| s.parse().ok())
                        .ok_or_else(missing)?;
                    let task = host::task(pid)?;
                    stat(&task, Some(&host::thread(pid, id)?))
                }
                [b"status"] => Ok(status(&host::task(pid)?)),
                [b"statm"] => {
                    let task = host::task(pid)?;
                    let c = task.counters.as_ref().ok_or_else(missing)?;
                    Ok(format!(
                        "{} {} 0 0 0 0 0\n",
                        c.virtual_bytes / PAGE,
                        c.resident_bytes / PAGE
                    )
                    .into_bytes())
                }
                [b"cmdline"] => {
                    host::task(pid)?;
                    Ok(arguments(pid).map(|a| joined(a.0)).unwrap_or_default())
                }
                [b"environ"] => arguments(pid).map(|a| joined(a.1)),
                [b"maps"] => maps(pid),
                [b"fdinfo", n] => Ok(fdinfo(&host::descriptor(pid, fd(n)?)?)),
                _ => Err(missing()),
            }
        }
        _ => Err(missing()),
    }
}

pub fn read_link(name: &Path) -> Result<PathBuf> {
    let w = words(name)?;
    let w: Vec<&[u8]> = w.iter().map(Vec::as_slice).collect();
    let bytes = match w.as_slice() {
        [p, rest @ ..] => {
            let pid = pid(p).ok_or_else(missing)?;
            match rest {
                [b"exe"] => host::executable(pid)?,
                [b"cwd"] => host::directories(pid)?.0,
                [b"root"] => host::directories(pid)?.1,
                [b"fd", n] => link_text(&host::descriptor(pid, fd(n)?)?),
                _ => return Err(missing()),
            }
        }
        _ => return Err(missing()),
    };
    Ok(PathBuf::from(OsString::from_vec(bytes)))
}

pub fn metadata(name: &Path) -> Result<fs::Metadata> {
    status_of(&read_link(name)?)
}

pub fn entries(name: &Path) -> Result<Vec<OsString>> {
    let w = words(name)?;
    let w: Vec<&[u8]> = w.iter().map(Vec::as_slice).collect();
    let names: Vec<String> = match w.as_slice() {
        [] => host::pids()?.iter().map(u32::to_string).collect(),
        [p, b"fd" | b"fdinfo"] => {
            let pid = pid(p).ok_or_else(missing)?;
            host::descriptors(pid)?
                .iter()
                .map(|d| d.fd.to_string())
                .collect()
        }
        [p, b"task"] => {
            let pid = pid(p).ok_or_else(missing)?;
            host::thread_ids(pid)?.iter().map(u64::to_string).collect()
        }
        _ => return Err(missing()),
    };
    Ok(names.into_iter().map(OsString::from).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Proc, Stat};

    #[test]
    fn this_process_reads_back() {
        let p = Proc::new("/");
        let me = std::process::id();
        let s = p.stat(me).unwrap();
        assert_eq!(s.pid, me);
        assert_eq!(s.ppid, std::os::unix::process::parent_id());
        assert!(matches!(s.state, b'R' | b'S'));
        let status = p.status(me).unwrap();
        let uid = bu_sys::user_ids().1.to_string();
        assert!(status[b"Uid".as_slice()].split(|&b| b == b'\t').nth(1) == Some(uid.as_bytes()));
        let argv: Vec<Vec<u8>> = std::env::args_os().map(OsString::into_vec).collect();
        assert_eq!(p.cmdline(me).unwrap(), argv);
        assert_eq!(
            p.read_link(format!("{me}/cwd")).unwrap(),
            std::env::current_dir().unwrap()
        );
        assert_eq!(
            p.read_link("self/exe").unwrap(),
            std::env::current_exe().unwrap()
        );
        assert!(p.select(|s| s.pid == me).unwrap().len() == 1);
        assert!(p.maps(me).unwrap().iter().any(|m| m.inode != 0));
        assert!(p.meminfo().unwrap()[b"MemTotal".as_slice()] > 0);
        assert!(p.loadavg().unwrap().runnable.is_none());
        let stat = p.system_stat().unwrap();
        assert_eq!(stat[0].0, b"cpu");
        assert_eq!(stat[0].1.len(), 10);
        assert!(stat.iter().any(|(k, v)| k == b"btime" && v[0] > 0));
    }

    #[test]
    fn named_thread_reads_back() {
        let p = Proc::new("/");
        let me = std::process::id();
        let (ready, wait) = std::sync::mpsc::channel();
        let (stop, done) = std::sync::mpsc::channel::<()>();
        let worker = std::thread::Builder::new()
            .name("lane-probe".into())
            .spawn(move || {
                ready.send(()).unwrap();
                let _ = done.recv();
            })
            .unwrap();
        wait.recv().unwrap();
        let tids = p.tasks(me).unwrap();
        let named: Vec<Stat> = tids
            .iter()
            .filter_map(|&tid| p.task_stat(me, tid).ok())
            .filter(|s| s.comm == b"lane-probe")
            .collect();
        stop.send(()).unwrap();
        worker.join().unwrap();
        assert_eq!(named.len(), 1);
        assert!(tids.contains(&named[0].pid));
        assert_eq!(named[0].ppid, std::os::unix::process::parent_id());
    }

    #[test]
    fn descriptors_read_back() {
        let file = fs::File::open(std::env::current_exe().unwrap()).unwrap();
        use std::os::fd::AsRawFd;
        let n = file.as_raw_fd() as u32;
        let p = Proc::new("/");
        let me = std::process::id();
        assert_eq!(p.fd(me).unwrap()[&n], std::env::current_exe().unwrap());
        let info = p.read(format!("{me}/fdinfo/{n}")).unwrap();
        assert!(info.starts_with(b"pos:\t0\nflags:\t00\n"), "{info:?}");
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            p.metadata(format!("{me}/fd/{n}")).unwrap().ino(),
            file.metadata().unwrap().ino()
        );
        // The single pass gives the records that the lookups give.
        let open = &p.open_files(me).unwrap()[&n];
        assert_eq!(open.path, std::env::current_exe().unwrap());
        assert_eq!(open.info.as_deref(), Some(&info[..]));
        assert_eq!(
            open.metadata.as_ref().unwrap().ino(),
            file.metadata().unwrap().ino()
        );
    }

    #[test]
    fn sockets_carry_their_addresses() {
        use std::{
            net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket},
            os::fd::AsRawFd,
        };
        let udp = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let open = Proc::new("/").open_files(std::process::id()).unwrap();
        let find = |fd: i32| {
            let s = open[&(fd as u32)].internet.as_ref().unwrap();
            (
                s.tcp,
                SocketAddr::V4(s.local),
                s.peer.map(SocketAddr::V4),
                s.state,
            )
        };
        // proc_net_tcp's states: 7 is closed, 10 listens, and 1 is established.
        let local = udp.local_addr().unwrap();
        assert_eq!(find(udp.as_raw_fd()), (false, local, None, 7));
        let server = listener.local_addr().unwrap();
        assert_eq!(find(listener.as_raw_fd()), (true, server, None, 10));
        let ours = client.local_addr().unwrap();
        assert_eq!(find(client.as_raw_fd()), (true, ours, Some(server), 1));
    }

    #[test]
    fn missing_process_is_not_found() {
        let p = Proc::new("/");
        for e in [
            p.stat(99_999_999).err().unwrap(),
            p.read("99999999/cmdline").unwrap_err(),
            p.read_link("99999999/cwd").unwrap_err(),
        ] {
            assert_eq!(e.kind(), io::ErrorKind::NotFound);
        }
    }

    #[test]
    fn fixture_roots_still_read_files() {
        // Only the running system's root is native.
        let p = Proc::new("/nonexistent-root");
        assert_eq!(p.stat(1).err().unwrap().kind(), io::ErrorKind::NotFound);
    }
}
