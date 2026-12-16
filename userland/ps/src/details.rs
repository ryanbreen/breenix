//! Optional process-wide files. Read each requested file once per PID,
//! even for thread listings. An unreadable value is distinct from zero.
use super::{fs, BTreeMap, Options, Proc};
use bu_proc::Fields;
#[derive(Default)]
pub struct Details {
    pub numbers: BTreeMap<&'static str, u64>,
    pub text: BTreeMap<&'static str, Vec<u8>>,
}

fn decimal(raw: &[u8]) -> Option<u64> {
    std::str::from_utf8(raw)
        .ok()?
        .split_whitespace()
        .next()?
        .parse()
        .ok()
}

impl Details {
    pub fn read(
        proc: &Proc,
        pid: u32,
        opt: &Options,
        status: &Fields,
        users: &BTreeMap<u32, Vec<u8>>,
        groups: &BTreeMap<u32, Vec<u8>>,
    ) -> Self {
        let mut d = Self::default();
        let dir = proc.process(pid);
        // proc_pid_status(5): real, effective, saved, filesystem.
        for (field, ids, map) in [
            ("Uid", [("suid", "suser"), ("fuid", "fuser")], users),
            ("Gid", [("sgid", "sgroup"), ("fgid", "fgroup")], groups),
        ] {
            if let Some(values) = status.get(field.as_bytes()) {
                for ((key, name), id) in ids.into_iter().zip(
                    values
                        .split(u8::is_ascii_whitespace)
                        .filter(|v| !v.is_empty())
                        .skip(2),
                ) {
                    if let Some(n) = decimal(id) {
                        d.numbers.insert(key, n);
                        d.text.insert(
                            name,
                            map.get(&(n as u32)).cloned().unwrap_or_else(|| id.to_vec()),
                        );
                    }
                }
            }
        }
        if let Some(list) = status.get(b"Groups".as_slice()) {
            let ids: Vec<_> = list
                .split(u8::is_ascii_whitespace)
                .filter(|s| !s.is_empty())
                .collect();
            if !ids.is_empty() {
                d.text.insert("supgid", ids.join(&b','));
                d.text.insert(
                    "supgrp",
                    ids.iter()
                        .map(|id| {
                            decimal(id)
                                .and_then(|n| groups.get(&(n as u32)))
                                .map_or(*id, Vec::as_slice)
                        })
                        .collect::<Vec<_>>()
                        .join(&b','),
                );
            }
        }
        for (key, field) in [
            ("pending", "ShdPnd"),
            ("blocked", "SigBlk"),
            ("caught", "SigCgt"),
            ("ignored", "SigIgn"),
        ] {
            if let Some(n) = status
                .get(field.as_bytes())
                .and_then(|s| std::str::from_utf8(s).ok())
                .and_then(|s| u64::from_str_radix(s, 16).ok())
            {
                d.numbers.insert(key, n);
            }
        }
        // proc_pid_environ(5), proc_pid_exe(5), proc_pid_fd(5).
        if opt.environment || opt.needs(&["environ"]) {
            if let Ok(mut data) = fs::read(dir.join("environ")) {
                if data.last() == Some(&0) {
                    data.pop();
                }
                for byte in &mut data {
                    if *byte == 0 {
                        *byte = b' '
                    }
                }
                d.text.insert("environ", data);
            }
        }
        if opt.needs(&["exe"]) {
            if let Ok(path) = fs::read_link(dir.join("exe")) {
                d.text
                    .insert("exe", path.into_os_string().into_encoded_bytes());
            }
        }
        if opt.needs(&["fds"]) {
            if let Ok(entries) = fs::read_dir(dir.join("fd")) {
                let count = entries.into_iter().try_fold(0u64, |n, entry| {
                    entry.map(|e| {
                        n + u64::from(
                            e.file_name()
                                .as_encoded_bytes()
                                .iter()
                                .all(u8::is_ascii_digit),
                        )
                    })
                });
                if let Ok(n) = count {
                    d.numbers.insert("fds", n);
                }
            }
        }
        // proc_pid_io(5), in bytes or calls as published.
        let io = [
            ("rchars", "rchar"),
            ("wchars", "wchar"),
            ("rops", "syscr"),
            ("wops", "syscw"),
            ("rbytes", "read_bytes"),
            ("wbytes", "write_bytes"),
            ("wcbytes", "cancelled_write_bytes"),
        ];
        if io.iter().any(|(key, _)| opt.needs(&[key])) {
            if let Ok(data) = fs::read(dir.join("io")) {
                for line in data.split(|&b| b == b'\n') {
                    let mut words = line.splitn(2, |&b| b == b':');
                    let field = words.next().unwrap();
                    if let Some((key, _)) = io.iter().find(|(_, f)| f.as_bytes() == field) {
                        if let Some(n) = words.next().and_then(decimal) {
                            d.numbers.insert(key, n);
                        }
                    }
                }
            }
        }
        if opt.needs(&["size", "drs", "trs", "uss", "pss", "share"]) {
            d.memory(proc, pid);
        }
        d
    }
    // proc_pid_maps(5) ranges are bytes. proc_pid_smaps(5) counters are KiB.
    fn memory(&mut self, proc: &Proc, pid: u32) {
        let Ok(maps) = proc.smaps(pid).or_else(|_| proc.maps(pid)) else {
            return;
        };
        let mut writable = 0;
        let mut private = 0;
        for m in &maps {
            let kb = (m.end - m.start) / 1024;
            if m.permissions.get(1) == Some(&b'w') {
                writable += kb;
                if m.permissions.get(3) == Some(&b'p') {
                    private += kb
                }
            }
        }
        self.numbers.insert("size", writable);
        self.numbers.insert("drs", private);
        for (key, fields) in [
            ("pss", &["Pss"][..]),
            ("uss", &["Private_Clean", "Private_Dirty"]),
            ("trs", &["Rss"]),
            ("share", &["Shared_Clean", "Shared_Dirty"]),
        ] {
            let mut total = Some(0u64);
            for m in &maps {
                if key == "trs" && m.permissions.get(2) != Some(&b'x') {
                    continue;
                }
                for field in fields {
                    total = total.and_then(|sum| {
                        sum.checked_add(decimal(m.details.get(field.as_bytes())?)?)
                    });
                }
            }
            if let Some(n) = total {
                self.numbers.insert(key, n);
            }
        }
    }
}
