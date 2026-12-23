//! Byte-oriented proc(5) snapshots. Pass the filesystem root (normally "/").
//!
//! macOS has no proc(5). There the running system's root, "/", reads the
//! native process table through bu-sys, presented in the same proc(5)
//! formats, and any other root reads its proc directory as on Linux.
#![forbid(unsafe_code)]
use std::{
    collections::BTreeMap,
    ffi::OsString,
    fs,
    io::{self, Result},
    net::SocketAddrV4,
    path::{Path, PathBuf},
    str::FromStr,
};

#[cfg(target_os = "macos")]
mod native;

pub struct Proc {
    root: PathBuf,
    /// The running macOS system, read natively.
    #[cfg(target_os = "macos")]
    native: bool,
}
/// An open descriptor's link text, the status of the file it refers to, and its
/// fdinfo record, where each can be read.
pub struct Open {
    pub path: PathBuf,
    pub metadata: Option<fs::Metadata>,
    pub info: Option<Vec<u8>>,
    /// macOS gives a socket's addresses with its descriptor. Elsewhere they are
    /// in the tables under `net`, by inode.
    pub internet: Option<Internet>,
}
/// An IPv4 socket. `state` is numbered as in proc_net_tcp's `st` field.
pub struct Internet {
    pub tcp: bool,
    pub local: SocketAddrV4,
    pub peer: Option<SocketAddrV4>,
    pub state: u8,
}
pub type Fields = BTreeMap<Vec<u8>, Vec<u8>>;
pub type Counters = BTreeMap<Vec<u8>, u64>;
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "malformed proc record")
}
fn number<T: FromStr>(s: &[u8]) -> Result<T> {
    std::str::from_utf8(s)
        .ok()
        .and_then(|v| v.parse().ok())
        .ok_or_else(invalid)
}
fn hex(s: &[u8]) -> Result<u64> {
    u64::from_str_radix(std::str::from_utf8(s).map_err(|_| invalid())?, 16).map_err(|_| invalid())
}
fn word<'a>(s: &mut &'a [u8]) -> Result<&'a [u8]> {
    *s = s.trim_ascii_start();
    if s.is_empty() {
        return Err(invalid());
    }
    let (a, b) = s.split_at(
        s.iter()
            .position(u8::is_ascii_whitespace)
            .unwrap_or(s.len()),
    );
    *s = b;
    Ok(a)
}
fn lines(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split(|&b| b == b'\n').filter(|s| !s.is_empty())
}
fn pair(s: &[u8], sep: u8) -> Result<(&[u8], &[u8])> {
    let n = s.iter().position(|&b| b == sep).ok_or_else(invalid)?;
    Ok((&s[..n], &s[n + 1..]))
}
fn property(line: &[u8]) -> Result<(Vec<u8>, Vec<u8>)> {
    let (k, v) = pair(line, b':')?;
    Ok((k.to_vec(), v.trim_ascii().to_vec()))
}
fn ids(names: Vec<OsString>) -> Vec<u32> {
    let mut values: Vec<u32> = names
        .iter()
        .filter_map(|name| number(name.as_encoded_bytes()).ok())
        .collect();
    values.sort_unstable();
    values
}

/// Names by ID from a passwd or group file, or looked up and kept on first
/// use where the system answers each lookup.
pub struct Names {
    table: std::cell::RefCell<BTreeMap<u32, Option<Vec<u8>>>>,
    lookup: Option<Lookup>,
}
type Lookup = fn(u32) -> Option<Vec<u8>>;
impl Names {
    pub fn get(&self, id: u32) -> Option<Vec<u8>> {
        if let Some(found) = self.table.borrow().get(&id) {
            return found.clone();
        }
        let found = self.lookup.and_then(|lookup| lookup(id));
        self.table.borrow_mut().insert(id, found.clone());
        found
    }
}

/// proc_pid_stat(5). Preserve unsigned counters and signed sentinel values.
pub struct Stat {
    pub pid: u32,
    pub comm: Vec<u8>,
    pub state: u8,
    pub ppid: u32,
    pub tty: u32,
    values: Vec<i128>,
}
impl Stat {
    /// One-based numeric field number from the manual.
    pub fn field(&self, n: usize) -> Option<i128> {
        if n == 1 {
            return Some(self.pid.into());
        }
        self.values.get(n.checked_sub(4)?).copied()
    }
    fn parse(data: &[u8]) -> Result<Self> {
        let (id, tail) = pair(data, b'(')?;
        let end = tail.iter().rposition(|&b| b == b')').ok_or_else(invalid)?;
        let mut rest = &tail[end + 1..];
        let [state] = word(&mut rest)? else {
            return Err(invalid());
        };
        let values = rest
            .split(u8::is_ascii_whitespace)
            .filter(|s| !s.is_empty())
            .map(number)
            .collect::<Result<Vec<i128>>>()?;
        if values.len() < 4 {
            return Err(invalid());
        }
        Ok(Self {
            pid: number(id.trim_ascii())?,
            comm: tail[..end].to_vec(),
            state: *state,
            ppid: values[0].try_into().map_err(|_| invalid())?,
            tty: values[3] as u32,
            values,
        })
    }
}
pub struct Mapping {
    pub start: u64,
    pub end: u64,
    pub permissions: Vec<u8>,
    pub offset: u64,
    pub device: (u64, u64),
    pub inode: u64,
    pub path: Vec<u8>,
    pub details: Fields,
}
/// proc_pid_maps(5), proc_pid_smaps(5). Only the first five fields are words.
fn mappings(data: &[u8], mut columns: Option<&mut Vec<Vec<u8>>>) -> Result<Vec<Mapping>> {
    let mut out: Vec<Mapping> = Vec::new();
    for mut line in lines(data) {
        let first = word(&mut line)?;
        if first.ends_with(b":") {
            let row = out.last_mut().ok_or_else(invalid)?;
            if let Some(keys) = columns.as_deref_mut() {
                let key = &first[..first.len() - 1];
                if !keys.iter().any(|k| k == key) {
                    keys.push(key.to_vec());
                }
            }
            row.details.insert(
                first[..first.len() - 1].to_vec(),
                line.trim_ascii().to_vec(),
            );
            continue;
        }
        let (start, end) = pair(first, b'-')?;
        let permissions = word(&mut line)?.to_vec();
        let offset = hex(word(&mut line)?)?;
        let (major, minor) = pair(word(&mut line)?, b':')?;
        let inode = number(word(&mut line)?)?;
        out.push(Mapping {
            start: hex(start)?,
            end: hex(end)?,
            permissions,
            offset,
            device: (hex(major)?, hex(minor)?),
            inode,
            path: line.trim_ascii_start().to_vec(),
            details: Fields::new(),
        });
    }
    Ok(out)
}
/// proc_loadavg(5). macOS reports only the averages.
pub struct Load {
    pub averages: [f64; 3],
    pub runnable: Option<u32>,
    pub total: Option<u32>,
    pub newest: Option<u32>,
}
pub enum Net {
    Tcp,
    Tcp6,
    Udp,
    Udp6,
    Unix,
}
/// proc_pid_net(5). Keep the original hex addresses, queues and timers.
/// The short TCP format carries no inode. Unix paths can contain spaces.
pub struct Socket {
    pub columns: Vec<Vec<u8>>,
    pub inode: Option<u64>,
    pub path: Vec<u8>,
}
impl Proc {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        let root = root.into();
        Self {
            #[cfg(target_os = "macos")]
            native: root == Path::new("/"),
            root,
        }
    }
    /// Whether this reads the running macOS system through bu-sys rather
    /// than proc(5) files.
    pub fn native(&self) -> bool {
        #[cfg(target_os = "macos")]
        return self.native;
        #[cfg(not(target_os = "macos"))]
        false
    }
    pub fn procfs(&self) -> PathBuf {
        self.root.join("proc")
    }
    pub fn process(&self, pid: u32) -> PathBuf {
        self.procfs().join(pid.to_string())
    }
    /// The bytes of a file under the proc directory, such as `uptime` or
    /// `42/environ`.
    pub fn read(&self, name: impl AsRef<Path>) -> Result<Vec<u8>> {
        #[cfg(target_os = "macos")]
        if self.native {
            return native::read(name.as_ref());
        }
        fs::read(self.procfs().join(name))
    }
    /// The target of a link under the proc directory, such as `42/cwd`.
    pub fn read_link(&self, name: impl AsRef<Path>) -> Result<PathBuf> {
        #[cfg(target_os = "macos")]
        if self.native {
            return native::read_link(name.as_ref());
        }
        fs::read_link(self.procfs().join(name))
    }
    /// The status of the file a link under the proc directory refers to.
    pub fn metadata(&self, name: impl AsRef<Path>) -> Result<fs::Metadata> {
        #[cfg(target_os = "macos")]
        if self.native {
            return native::metadata(name.as_ref());
        }
        fs::metadata(self.procfs().join(name))
    }
    /// The names in a directory under the proc directory, such as `42/fd`.
    pub fn entries(&self, name: impl AsRef<Path>) -> Result<Vec<OsString>> {
        #[cfg(target_os = "macos")]
        if self.native {
            return native::entries(name.as_ref());
        }
        fs::read_dir(self.procfs().join(name))?
            .map(|entry| Ok(entry?.file_name()))
            .collect()
    }
    pub fn stat(&self, pid: u32) -> Result<Stat> {
        Stat::parse(&self.read(format!("{pid}/stat"))?)
    }
    pub fn task_stat(&self, pid: u32, tid: u32) -> Result<Stat> {
        Stat::parse(&self.read(format!("{pid}/task/{tid}/stat"))?)
    }
    pub fn tasks(&self, pid: u32) -> Result<Vec<u32>> {
        Ok(ids(self.entries(format!("{pid}/task"))?))
    }
    pub fn select(&self, mut matches: impl FnMut(&Stat) -> bool) -> Result<Vec<Stat>> {
        let mut list = Vec::new();
        for pid in ids(self.entries("")?) {
            match self.stat(pid) {
                Ok(s) if s.pid == pid && matches(&s) => list.push(s),
                Ok(_) => (),
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::PermissionDenied | io::ErrorKind::NotFound
                    ) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(list)
    }
    pub fn status(&self, pid: u32) -> Result<Fields> {
        let data = self.read(format!("{pid}/status"))?;
        // Breenix writes Name verbatim, including newlines. Only the last
        // Pid marker can end it, even if the name itself contains one.
        let marker = b"\nPid:\t";
        if let Some(rest) = data.strip_prefix(b"Name:\t") {
            if let Some(end) = rest.windows(marker.len()).rposition(|w| w == marker) {
                let mut fields = lines(&rest[end + 1..])
                    .map(property)
                    .collect::<Result<Fields>>()?;
                fields.insert(b"Name".to_vec(), rest[..end].to_vec());
                return Ok(fields);
            }
        }
        lines(&data).map(property).collect()
    }
    pub fn cmdline(&self, pid: u32) -> Result<Vec<Vec<u8>>> {
        let data = self.read(format!("{pid}/cmdline"))?;
        if data.is_empty() {
            return Ok(Vec::new());
        }
        Ok(data
            .strip_suffix(&[0])
            .unwrap_or(&data)
            .split(|&b| b == 0)
            .map(<[u8]>::to_vec)
            .collect())
    }
    pub fn maps(&self, pid: u32) -> Result<Vec<Mapping>> {
        mappings(&self.read(format!("{pid}/maps"))?, None)
    }
    pub fn smaps(&self, pid: u32) -> Result<Vec<Mapping>> {
        mappings(&self.read(format!("{pid}/smaps"))?, None)
    }
    /// Preserve first-seen field order for tabular smaps output.
    pub fn smaps_columns(&self, pid: u32, columns: &mut Vec<Vec<u8>>) -> Result<Vec<Mapping>> {
        mappings(&self.read(format!("{pid}/smaps"))?, Some(columns))
    }
    pub fn fd(&self, pid: u32) -> Result<BTreeMap<u32, PathBuf>> {
        #[cfg(target_os = "macos")]
        if self.native {
            return native::links(pid);
        }
        let mut links = BTreeMap::new();
        for n in ids(self.entries(format!("{pid}/fd"))?) {
            match self.read_link(format!("{pid}/fd/{n}")) {
                Ok(path) => {
                    links.insert(n, path);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(links)
    }
    /// The descriptors of `fd`, with the files they refer to. macOS answers a
    /// lookup of one descriptor from a list of them all, so there one pass reads
    /// every record.
    pub fn open_files(&self, pid: u32) -> Result<BTreeMap<u32, Open>> {
        #[cfg(target_os = "macos")]
        if self.native {
            return native::open_files(pid);
        }
        let open = |(n, path)| {
            let metadata = self.metadata(format!("{pid}/fd/{n}")).ok();
            let info = self.read(format!("{pid}/fdinfo/{n}")).ok();
            (
                n,
                Open {
                    path,
                    metadata,
                    info,
                    internet: None,
                },
            )
        };
        Ok(self.fd(pid)?.into_iter().map(open).collect())
    }
    pub fn user_id(&self, name: &[u8]) -> Result<Option<u32>> {
        if name.iter().all(u8::is_ascii_digit) {
            return number(name).map(Some);
        }
        // The running macOS system keeps its accounts in a directory
        // service. getpwnam(3) reads it.
        #[cfg(target_os = "macos")]
        if self.native {
            return Ok(bu_sys::identity::user_by_name(name).map(|a| a.uid));
        }
        for line in lines(&fs::read(self.root.join("etc/passwd"))?) {
            let mut fields = line.split(|&b| b == b':');
            if fields.next() == Some(name) {
                return fields.nth(1).map(number).transpose();
            }
        }
        Ok(None)
    }
    pub fn group_id(&self, name: &[u8]) -> Result<Option<u32>> {
        if name.iter().all(u8::is_ascii_digit) {
            return number(name).map(Some);
        }
        #[cfg(target_os = "macos")]
        if self.native {
            return Ok(bu_sys::identity::group_id(name));
        }
        for line in lines(&fs::read(self.root.join("etc/group"))?) {
            let mut fields = line.split(|&b| b == b':');
            if fields.next() == Some(name) {
                return fields.nth(1).map(number).transpose();
            }
        }
        Ok(None)
    }
    pub fn user(&self, uid: u32) -> Result<Vec<u8>> {
        #[cfg(target_os = "macos")]
        if self.native {
            return Ok(bu_sys::owner_name(uid).map_or_else(
                || uid.to_string().into_bytes(),
                OsString::into_encoded_bytes,
            ));
        }
        self.account("etc/passwd", uid)
    }
    pub fn group(&self, gid: u32) -> Result<Vec<u8>> {
        #[cfg(target_os = "macos")]
        if self.native {
            return Ok(bu_sys::group_name(gid).map_or_else(
                || gid.to_string().into_bytes(),
                OsString::into_encoded_bytes,
            ));
        }
        self.account("etc/group", gid)
    }
    /// Account or group names by ID, for listings that name many owners.
    pub fn names(&self, group: bool) -> Names {
        let mut table = BTreeMap::new();
        #[cfg(target_os = "macos")]
        if self.native {
            return Names {
                table: table.into(),
                lookup: Some(if group {
                    |id| bu_sys::group_name(id).map(OsString::into_encoded_bytes)
                } else {
                    |id| bu_sys::owner_name(id).map(OsString::into_encoded_bytes)
                }),
            };
        }
        let file = if group { "etc/group" } else { "etc/passwd" };
        for line in lines(&fs::read(self.root.join(file)).unwrap_or_default()) {
            let mut fields = line.split(|&b| b == b':');
            let name = fields.next().unwrap();
            if let Some(id) = fields.nth(1).and_then(|v| number(v).ok()) {
                table.entry(id).or_insert_with(|| Some(name.to_vec()));
            }
        }
        Names {
            table: table.into(),
            lookup: None,
        }
    }
    fn account(&self, file: &str, id: u32) -> Result<Vec<u8>> {
        for line in lines(&fs::read(self.root.join(file))?) {
            let mut f = line.split(|&b| b == b':');
            let name = f.next().unwrap();
            if f.nth(1).and_then(|v| number(v).ok()) == Some(id) {
                return Ok(name.to_vec());
            }
        }
        Ok(id.to_string().into_bytes())
    }
    /// proc_stat(5), including repeated rows and the older two-counter cpuN format.
    pub fn system_stat(&self) -> Result<Vec<(Vec<u8>, Vec<u64>)>> {
        lines(&self.read("stat")?)
            .map(|mut s| {
                let key = word(&mut s)?.to_vec();
                let values = s
                    .split(u8::is_ascii_whitespace)
                    .filter(|x| !x.is_empty())
                    .map(number)
                    .collect::<Result<_>>()?;
                Ok((key, values))
            })
            .collect()
    }
    fn counters(&self, file: &str) -> Result<Counters> {
        lines(&self.read(file)?)
            .map(|mut s| {
                let key = word(&mut s)?;
                Ok((
                    key.strip_suffix(b":").unwrap_or(key).to_vec(),
                    number(word(&mut s)?)?,
                ))
            })
            .collect()
    }
    /// proc_meminfo(5), in the file's units (kB or count).
    pub fn meminfo(&self) -> Result<Counters> {
        self.counters("meminfo")
    }
    pub fn vmstat(&self) -> Result<Counters> {
        self.counters("vmstat")
    }
    pub fn loadavg(&self) -> Result<Load> {
        let data = self.read("loadavg")?;
        let mut s = data.as_slice();
        let averages = [
            number(word(&mut s)?)?,
            number(word(&mut s)?)?,
            number(word(&mut s)?)?,
        ];
        let (mut runnable, mut total, mut newest) = (None, None, None);
        if !s.trim_ascii().is_empty() {
            let (r, t) = pair(word(&mut s)?, b'/')?;
            runnable = Some(number(r)?);
            total = Some(number(t)?);
            newest = Some(number(word(&mut s)?)?);
        }
        Ok(Load {
            averages,
            runnable,
            total,
            newest,
        })
    }
    pub fn net(&self, table: Net) -> Result<Vec<Socket>> {
        let name = match table {
            Net::Tcp => "tcp",
            Net::Tcp6 => "tcp6",
            Net::Udp => "udp",
            Net::Udp6 => "udp6",
            Net::Unix => "unix",
        };
        lines(&self.read(Path::new("net").join(name))?)
            .skip(1)
            .map(|mut s| {
                let unix = matches!(table, Net::Unix);
                let mut columns = Vec::new();
                while !s.trim_ascii_start().is_empty() && (!unix || columns.len() < 7) {
                    columns.push(word(&mut s)?.to_vec())
                }
                let inode = if !unix && columns.len() == 4 {
                    None
                } else {
                    Some(number(
                        columns.get(if unix { 6 } else { 9 }).ok_or_else(invalid)?,
                    )?)
                };
                Ok(Socket {
                    columns,
                    inode,
                    path: s.trim_ascii_start().to_vec(),
                })
            })
            .collect()
    }
}
/// proc_pid_stat(5) device encoding and Breenix procfs terminal assignments.
/// On macOS, major 16 is the pseudo-terminal slaves, /dev/ttysNNN.
pub fn terminal(dev: u32) -> String {
    let minor = (dev & 255) | ((dev >> 12) & 0xfff00);
    match ((dev >> 8) & 0xfff, minor) {
        (0, 0) => "?".into(),
        #[cfg(target_os = "macos")]
        (16, n) => format!("ttys{n:03}"),
        (5, 1) => "console".into(),
        (4, n) => format!("tty{n}"),
        (136, n) => format!("pts/{n}"),
        (m, n) => format!("{m}:{n}"),
    }
}

pub fn write_table(
    out: &mut impl io::Write,
    columns: &[&str],
    rows: &[Vec<Vec<u8>>],
    headings: bool,
    left: &[&str],
) -> Result<()> {
    if rows.is_empty() {
        return Ok(());
    }
    let header: Vec<_> = columns.iter().map(|s| s.as_bytes().to_vec()).collect();
    let lines = headings.then_some(&header).into_iter().chain(rows);
    let widths: Vec<_> = columns
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let min = if !headings && *name == "PID" { 5 } else { 0 };
            lines
                .clone()
                .map(|row| row[i].len())
                .max()
                .unwrap_or(0)
                .max(min)
        })
        .collect();
    for row in lines {
        for (i, value) in row.iter().enumerate() {
            if i > 0 {
                out.write_all(b" ")?;
            }
            let pad = widths[i] - value.len();
            let start = left.contains(&columns[i]);
            if !start {
                write!(out, "{:pad$}", "")?;
            }
            out.write_all(value)?;
            if start && i + 1 < columns.len() {
                write!(out, "{:pad$}", "")?;
            }
        }
        writeln!(out)?;
    }
    Ok(())
}
