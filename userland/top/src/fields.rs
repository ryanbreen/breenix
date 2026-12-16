//! top(1) §3a. Keep numbers unscaled for sorting. Each process owns one
//! lazily populated set of expensive records, shared by its threads and windows.
use super::{number, window, Window};
use bu_proc::{Fields, Proc, Stat};
use std::{cell::OnceCell, collections::BTreeMap, fs, rc::Rc};

pub(super) struct Process {
    pub pid: u32,
    pub args: Vec<Vec<u8>>,
    user: Vec<u8>,
    status: Fields,
    pages: Vec<u64>,
    env: OnceCell<Vec<Vec<u8>>>,
    exe: OnceCell<Vec<u8>>,
    io: OnceCell<Fields>,
    maps: OnceCell<BTreeMap<&'static str, u64>>,
}
fn value(fields: &Fields, key: &[u8], n: usize) -> Option<u64> {
    number(
        fields
            .get(key)?
            .split(u8::is_ascii_whitespace)
            .filter(|b| !b.is_empty())
            .nth(n)?,
    )
}
impl Process {
    pub fn read(p: &Proc, pid: u32, users: &mut BTreeMap<u32, Vec<u8>>) -> Self {
        let status = p.status(pid).unwrap_or_default();
        let user = value(&status, b"Uid", 1)
            .map(|n| {
                let id = n as u32;
                users
                    .entry(id)
                    .or_insert_with(|| p.user(id).unwrap_or_else(|_| id.to_string().into_bytes()))
                    .clone()
            })
            .unwrap_or_else(|| b"?".to_vec());
        let pages = fs::read(p.process(pid).join("statm"))
            .unwrap_or_default()
            .split(u8::is_ascii_whitespace)
            .filter(|v| !v.is_empty())
            .map_while(number)
            .collect();
        Self {
            pid,
            user,
            status,
            pages,
            args: p.cmdline(pid).unwrap_or_default(),
            env: OnceCell::new(),
            exe: OnceCell::new(),
            io: OnceCell::new(),
            maps: OnceCell::new(),
        }
    }
    pub fn matches(&self, w: &Window) -> bool {
        w.filter.as_ref().is_none_or(|f| {
            (0..4)
                .any(|i| (f.any || i == 1) && value(&self.status, b"Uid", i) == Some(f.uid.into()))
                != f.invert
        })
    }
    // proc_pid_smaps(5). Breenix maps::report emits Anonymous as the whole
    // mapping's Rss for anonymous VMAs. Split those by the maps p/s flag.
    // Do not apportion Pss by guessing on a mixed mapping.
    fn totals(&self, p: &Proc) -> BTreeMap<&'static str, u64> {
        let Ok(maps) = p.smaps(self.pid) else {
            return BTreeMap::new();
        };
        let mut sums = BTreeMap::new();
        for name in [
            "RSS", "PSS", "USS", "SWAP", "RSan", "RSsh", "RSfd", "PSan", "PSsh", "PSfd",
        ] {
            let sum = maps.iter().try_fold(0u64, |total, m| {
                let get = |key: &[u8]| value(&m.details, key, 0);
                let n = match name {
                    "RSS" => get(b"Rss")?,
                    "PSS" => get(b"Pss")?,
                    "USS" => get(b"Private_Clean")?.checked_add(get(b"Private_Dirty")?)?,
                    "SWAP" => get(b"Swap")?,
                    _ => {
                        let rss = get(b"Rss")?;
                        let anon = get(b"Anonymous")?;
                        let shared = m.permissions.last() == Some(&b's');
                        let part = match &name[2..] {
                            "fd" => rss.checked_sub(anon)?,
                            "sh" if shared => anon,
                            "an" if !shared => anon,
                            _ => 0,
                        };
                        if name.starts_with("RS") || part == 0 {
                            part
                        } else if part == rss {
                            get(b"Pss")?
                        } else {
                            return None;
                        }
                    }
                };
                total.checked_add(n)
            });
            if let Some(n) = sum {
                sums.insert(name, n);
            }
        }
        sums
    }
    fn counter(&self, p: &Proc, name: &str) -> Option<u64> {
        let get = |key: &[u8], i| value(&self.status, key, i);
        // proc_pid_statm(5) page counts, 4 KiB on both Breenix targets.
        let pages = |i: usize| self.pages.get(i)?.checked_mul(4);
        let total = |key: &str| self.maps.get_or_init(|| self.totals(p)).get(key).copied();
        match name {
            "UID" => get(b"Uid", 1),
            "GID" => get(b"Gid", 1),
            "RUID" => get(b"Uid", 0),
            "SUID" => get(b"Uid", 2),
            "nFD" => get(b"FdCount", 0),
            "CODE" => get(b"VmCode", 0).or_else(|| pages(3)),
            "DATA" => pages(5).or_else(|| get(b"VmData", 0)?.checked_add(get(b"VmStk", 0)?)),
            "SHR" => pages(2),
            "RSlk" => get(b"VmLck", 0),
            "RSan" => get(b"RssAnon", 0).or_else(|| total(name)),
            "RSfd" => get(b"RssFile", 0).or_else(|| total(name)),
            "RSsh" => get(b"RssShmem", 0).or_else(|| total(name)),
            "SWAP" => get(b"VmSwap", 0).or_else(|| total(name)),
            "ioR" | "ioW" | "ioRop" | "ioWop" => {
                // proc_pid_io(5), byte totals vs syscall counts.
                let key: &[u8] = match name {
                    "ioR" => b"read_bytes",
                    "ioW" => b"write_bytes",
                    "ioRop" => b"syscr",
                    _ => b"syscw",
                };
                let io = self.io.get_or_init(|| {
                    fs::read(p.process(self.pid).join("io"))
                        .unwrap_or_default()
                        .split(|&b| b == b'\n')
                        .filter_map(|line| {
                            let mut pair = line.splitn(2, |&b| b == b':');
                            Some((pair.next()?.to_vec(), pair.next()?.to_vec()))
                        })
                        .collect()
                });
                value(io, key, 0)
            }
            "RSS" | "PSS" | "USS" | "PSan" | "PSsh" | "PSfd" => total(name),
            _ => None,
        }
    }
    // proc_pid_environ(5) and proc_pid_cmdline(5) use NUL boundaries.
    pub fn environ(&self, p: &Proc) -> &[Vec<u8>] {
        self.env.get_or_init(|| {
            fs::read(p.process(self.pid).join("environ"))
                .unwrap_or_default()
                .split(|&b| b == 0)
                .filter(|s| !s.is_empty())
                .map(<[u8]>::to_vec)
                .collect()
        })
    }
    pub fn bytes(&self, p: &Proc, name: &str) -> Vec<u8> {
        let group = |id| p.group(id).unwrap_or_else(|_| id.to_string().into_bytes());
        match name {
            "USER" => self.user.clone(),
            "RUSER" | "SUSER" => value(&self.status, b"Uid", if name == "RUSER" { 0 } else { 2 })
                .map(|id| {
                    p.user(id as u32)
                        .unwrap_or_else(|_| id.to_string().into_bytes())
                })
                .unwrap_or_default(),
            "GROUP" => value(&self.status, b"Gid", 1)
                .map(|id| group(id as u32))
                .unwrap_or_default(),
            "SUPGIDS" | "SUPGRPS" => self
                .status
                .get(b"Groups".as_slice())
                .into_iter()
                .flat_map(|s| s.split(u8::is_ascii_whitespace))
                .filter_map(number::<u32>)
                .map(|n| {
                    if name == "SUPGRPS" {
                        group(n)
                    } else {
                        n.to_string().into_bytes()
                    }
                })
                .collect::<Vec<_>>()
                .join(&b','),
            "ENVIRON" => self.environ(p).join(&b' '),
            "EXE" => self
                .exe
                .get_or_init(|| {
                    fs::read_link(p.process(self.pid).join("exe"))
                        .unwrap_or_default()
                        .into_os_string()
                        .into_encoded_bytes()
                })
                .clone(),
            _ => Vec::new(),
        }
    }
}

pub(super) struct Row {
    pub stat: Stat,
    pub process: Rc<Process>,
    pub faults: [u64; 2],
    pub ticks: u64,
    pub children: u64,
    pub age: f64,
    pub cpu: f64,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Value {
    Missing,
    Number(i128),
    // Nonnegative percentages sort in IEEE 754 bit order.
    Percent(u64),
    Text(Vec<u8>),
}
impl Row {
    // proc_pid_stat(5) one-based field numbers and Breenix pid_stat::USER_HZ.
    pub fn value(&self, p: &Proc, w: &Window, name: &str) -> Value {
        use Value::*;
        let stat = |i| self.stat.field(i).map_or(Missing, Number);
        let rss = self.stat.field(24).map(|n| n.max(0) * 4);
        let process = &self.process;
        match name {
            "PID" => stat(1),
            "PPID" => stat(4),
            "PGRP" => stat(5),
            "SID" => stat(6),
            "TTY" => stat(7),
            "TPGID" => stat(8),
            "Flags" => stat(9),
            "nMin" => stat(10),
            "nMaj" => stat(12),
            "PR" => stat(18),
            "NI" => stat(19),
            "nTH" => stat(20),
            "STARTED" => stat(22),
            "VIRT" => stat(23),
            "P" => stat(39),
            "CLS" => stat(41),
            "TGID" => Number(process.pid.into()),
            "vMn" => Number(self.faults[0].into()),
            "vMj" => Number(self.faults[1].into()),
            "nDRT" => Number(0), // top(1) §3a: obsolete, always zero.
            "S" => Number(self.stat.state.into()),
            "TIME" | "TIME+" => Number(
                self.ticks as i128
                    + if w.cumulative {
                        self.children as i128
                    } else {
                        0
                    },
            ),
            "ELAPSED" => Number(self.age as i128),
            "%CPU" => Percent(self.cpu.to_bits()),
            "%CUU" | "%CUC" => {
                let ticks = self.ticks as f64
                    + if name == "%CUC" {
                        self.children as f64
                    } else {
                        0.
                    };
                Percent((100. * ticks / self.age.max(1.)).to_bits())
            }
            "%MEM" | "RES" => rss.map_or(Missing, Number),
            "USED" => rss
                .zip(process.counter(p, "SWAP"))
                .map_or(Missing, |(r, s)| Number(r + s as i128)),
            "COMMAND" => Text(if w.args && !process.args.is_empty() {
                process.args.join(&b' ')
            } else {
                self.stat.comm.clone()
            }),
            name if window::text(name) => Text(process.bytes(p, name)),
            _ => process
                .counter(p, name)
                .map_or(Missing, |n| Number(n.into())),
        }
    }
}

// top(1) §§3a, 4a time scales. USER_HZ is 100.
fn interval(ticks: i128, mut scale: usize, width: usize) -> String {
    let seconds = ticks / 100;
    loop {
        let s = match scale {
            0 => format!("{}:{:02}.{:02}", seconds / 60, seconds % 60, ticks % 100),
            1 => format!("{}:{:02}", seconds / 60, seconds % 60),
            2 => format!("{},{:02}", seconds / 3600, seconds / 60 % 60),
            3 => format!("{}+{:02}", seconds / 86400, seconds / 3600 % 24),
            _ => return format!("{}w{}d", seconds / 604800, seconds / 86400 % 7),
        };
        if s.len() <= width {
            return s;
        }
        scale += 1;
    }
}

impl Value {
    pub fn format(
        self,
        name: &str,
        width: usize,
        o: &super::Options,
        total: u64,
        cores: usize,
    ) -> Vec<u8> {
        match self {
            Self::Missing if matches!(name, "NU" | "LOGID" | "AGID") => "-1".to_owned(),
            Self::Missing => "-".to_owned(),
            Self::Text(bytes) => {
                return if bytes.is_empty() {
                    b"-".to_vec()
                } else {
                    bytes
                }
            }
            Self::Percent(bits) => {
                let x = f64::from_bits(bits);
                if name == "%CPU" {
                    format!("{:.1}", if o.solaris { x / cores as f64 } else { x })
                } else {
                    format!("{x:.2}")
                }
            }
            Self::Number(n) => match name {
                "S" => return vec![n as u8],
                "PR" if n == -100 => "rt".to_owned(),
                "TTY" => bu_proc::terminal(n as u32),
                // top(1) §3a names and Breenix chrt SCHED_* numbers.
                "CLS" => match n {
                    0 => "TS",
                    1 => "FF",
                    2 => "RR",
                    3 => "B",
                    5 => "IDL",
                    _ => "?",
                }
                .to_owned(),
                "Flags" => format!("{n:08x}").replace('0', "."),
                "TIME+" | "TIME" | "STARTED" | "ELAPSED" => {
                    let min = match name {
                        "TIME+" => 0,
                        "ELAPSED" => 2,
                        _ => 1,
                    };
                    interval(n, o.task_time.max(min), width)
                }
                "%MEM" => format!("{:.1}", super::frame::percent(n as u64, total)),
                // top(1) §5e. Use six cells for bytes and four for counts
                // to match the procps 4.0.4 examples on #3895.
                "ioR" | "ioW" => super::frame::scaled(n as u64, width, 0, "kmgtpe", 1),
                name if window::counter(name) => {
                    super::frame::scaled(n as u64, width.min(4), 0, "kmgtpe", 0)
                }
                name if window::memory(name) => super::frame::scaled(
                    if name == "VIRT" {
                        (n / 1024) as u64
                    } else {
                        n as u64
                    },
                    width,
                    o.task_scale,
                    "mgtpe",
                    1,
                ),
                _ => n.to_string(),
            },
        }
        .into_bytes()
    }
}
