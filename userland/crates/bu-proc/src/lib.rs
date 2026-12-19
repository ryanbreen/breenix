//! Byte-oriented proc(5) snapshots. Pass the filesystem root (normally "/").
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Result},
    path::{Path, PathBuf},
    str::FromStr,
};

pub struct Proc(PathBuf);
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
fn ids(path: &Path) -> Result<Vec<u32>> {
    let mut values = Vec::new();
    for entry in fs::read_dir(path)? {
        let name = entry?.file_name();
        if let Ok(id) = number(name.as_encoded_bytes()) {
            values.push(id);
        }
    }
    values.sort_unstable();
    Ok(values)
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
pub struct Load {
    pub averages: [f64; 3],
    pub runnable: u32,
    pub total: u32,
    pub newest: u32,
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
        Self(root.into())
    }
    pub fn procfs(&self) -> PathBuf {
        self.0.join("proc")
    }
    pub fn process(&self, pid: u32) -> PathBuf {
        self.procfs().join(pid.to_string())
    }
    pub fn stat(&self, pid: u32) -> Result<Stat> {
        Stat::parse(&fs::read(self.process(pid).join("stat"))?)
    }
    pub fn task_stat(&self, pid: u32, tid: u32) -> Result<Stat> {
        Stat::parse(&fs::read(
            self.process(pid).join(format!("task/{tid}/stat")),
        )?)
    }
    pub fn tasks(&self, pid: u32) -> Result<Vec<u32>> {
        ids(&self.process(pid).join("task"))
    }
    pub fn select(&self, mut matches: impl FnMut(&Stat) -> bool) -> Result<Vec<Stat>> {
        let mut list = Vec::new();
        for pid in ids(&self.procfs())? {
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
        let data = fs::read(self.process(pid).join("status"))?;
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
        let data = fs::read(self.process(pid).join("cmdline"))?;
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
        mappings(&fs::read(self.process(pid).join("maps"))?, None)
    }
    pub fn smaps(&self, pid: u32) -> Result<Vec<Mapping>> {
        mappings(&fs::read(self.process(pid).join("smaps"))?, None)
    }
    /// Preserve first-seen field order for tabular smaps output.
    pub fn smaps_columns(&self, pid: u32, columns: &mut Vec<Vec<u8>>) -> Result<Vec<Mapping>> {
        mappings(&fs::read(self.process(pid).join("smaps"))?, Some(columns))
    }
    pub fn fd(&self, pid: u32) -> Result<BTreeMap<u32, PathBuf>> {
        let dir = self.process(pid).join("fd");
        let mut links = BTreeMap::new();
        for n in ids(&dir)? {
            match fs::read_link(dir.join(n.to_string())) {
                Ok(path) => {
                    links.insert(n, path);
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        Ok(links)
    }
    pub fn user_id(&self, name: &[u8]) -> Result<Option<u32>> {
        if name.iter().all(u8::is_ascii_digit) {
            return number(name).map(Some);
        }
        for line in lines(&fs::read(self.0.join("etc/passwd"))?) {
            let mut fields = line.split(|&b| b == b':');
            if fields.next() == Some(name) {
                return fields.nth(1).map(number).transpose();
            }
        }
        Ok(None)
    }
    pub fn user(&self, uid: u32) -> Result<Vec<u8>> {
        self.account("etc/passwd", uid)
    }
    pub fn group(&self, gid: u32) -> Result<Vec<u8>> {
        self.account("etc/group", gid)
    }
    fn account(&self, file: &str, id: u32) -> Result<Vec<u8>> {
        for line in lines(&fs::read(self.0.join(file))?) {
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
        lines(&fs::read(self.procfs().join("stat"))?)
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
        lines(&fs::read(self.procfs().join(file))?)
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
        let data = fs::read(self.procfs().join("loadavg"))?;
        let mut s = data.as_slice();
        let averages = [
            number(word(&mut s)?)?,
            number(word(&mut s)?)?,
            number(word(&mut s)?)?,
        ];
        let (r, t) = pair(word(&mut s)?, b'/')?;
        Ok(Load {
            averages,
            runnable: number(r)?,
            total: number(t)?,
            newest: number(word(&mut s)?)?,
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
        lines(&fs::read(self.procfs().join("net").join(name))?)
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
pub fn terminal(dev: u32) -> String {
    let minor = (dev & 255) | ((dev >> 12) & 0xfff00);
    match ((dev >> 8) & 0xfff, minor) {
        (0, 0) => "?".into(),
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
