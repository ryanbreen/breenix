//! Optional process-wide files. Read each requested file once per PID,
//! even for thread listings. An unreadable value is distinct from zero.
use super::{BTreeMap, Options, Proc};
use bu_proc::{Fields, Names};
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
        users: &Names,
        groups: &Names,
    ) -> Self {
        let mut d = Self::default();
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
                            map.get(n as u32).unwrap_or_else(|| id.to_vec()),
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
                                .and_then(|n| groups.get(n as u32))
                                .unwrap_or_else(|| id.to_vec())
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
            if let Ok(mut data) = proc.read(format!("{pid}/environ")) {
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
            if let Ok(path) = proc.read_link(format!("{pid}/exe")) {
                d.text
                    .insert("exe", path.into_os_string().into_encoded_bytes());
            }
        }
        if opt.needs(&["fds"]) {
            if let Ok(entries) = proc.entries(format!("{pid}/fd")) {
                let count = entries
                    .iter()
                    .filter(|e| e.as_encoded_bytes().iter().all(u8::is_ascii_digit))
                    .count();
                d.numbers.insert("fds", count as u64);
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
            if let Ok(data) = proc.read(format!("{pid}/io")) {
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
        if opt.needs(&["size", "uss", "pss", "share"]) {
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
        for m in &maps {
            let kb = (m.end - m.start) / 1024;
            if m.permissions.get(1) == Some(&b'w') {
                writable += kb;
            }
        }
        self.numbers.insert("size", writable);
        for (key, fields) in [
            ("pss", &["Pss"][..]),
            ("uss", &["Private_Clean", "Private_Dirty"]),
            ("share", &["Shared_Clean", "Shared_Dirty"]),
        ] {
            let mut total = Some(0u64);
            for m in &maps {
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
