//! lscpu(1)
use std::{collections::BTreeMap, path::Path};
#[derive(Default)]
struct Cpu {
    id: u32,
    core: u32,
    socket: u32,
    model: Vec<u8>,
    caches: BTreeMap<String, (u32, u64)>,
}
#[cfg(target_arch = "x86_64")]
mod intel;
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, io::Write};
fn main() -> std::process::ExitCode {
    let mut out = bu_diag::Reports::default();
    let status = if let Err(e) = run(&mut out) {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"lscpu: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
        std::process::ExitCode::FAILURE
    } else {
        std::process::ExitCode::SUCCESS
    };
    out.finish(&bu_diag::Diagnostics(env!("CARGO_PKG_NAME")), status)
}
fn run(out: &mut bu_diag::Reports) -> Result<(), OsString> {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let parsed = bu_opt::parse_native(
        &[
            Spec::new("extended", Some('e'), Optional),
            Spec::new("parse", Some('p'), Optional),
            Spec::new("all", Some('a'), Flag),
            Spec::new("online", Some('b'), Flag),
            Spec::new("offline", Some('c'), Flag),
            Spec::new("raw", Some('r'), Flag),
            Spec::new("sysroot", Some('s'), Required),
            Spec::new("hex", Some('x'), Flag),
            Spec::new("physical", Some('y'), Flag),
            Spec::new("caches", Some('C'), Flag),
            Spec::new("bytes", Some('B'), Flag),
            Spec::new("output-all", None, Flag),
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
                out.line(format_args!("Usage: lscpu [-e[=COLUMNS] | -p[=COLUMNS]] [-abc] [-rxy] [-s ROOT]\nList CPU, CORE, SOCKET, NODE, ONLINE, CACHE or MODELNAME. Use -C for cache geometry."));
                return Ok(());
            }
            "version" => {
                out.line(format_args!("lscpu {}", env!("CARGO_PKG_VERSION")));
                return Ok(());
            }
            _ => {}
        }
    }
    let mut root = Path::new("/");
    let mut mode = "summary";
    let mut columns = None;
    let mut filter = None;
    let has = |s| parsed.options.iter().any(|o| o.name == s);
    if !parsed.operands.is_empty() {
        return Err("unexpected argument".into());
    }
    for opt in &parsed.options {
        match opt.name {
            "sysroot" => root = Path::new(opt.value.unwrap()),
            "extended" | "parse" | "caches" => {
                if mode != "summary" {
                    return Err("conflicting output modes".into());
                }
                mode = opt.name;
                columns = opt.value
            }
            "online" | "offline" | "all" => {
                if filter.replace(opt.name).is_some() {
                    return Err("conflicting CPU selections".into());
                }
            }
            _ => (),
        }
    }
    let mut summary = BTreeMap::new();
    let mut cpus = read(root, &mut summary)?;
    #[cfg(target_arch = "x86_64")]
    if !has("sysroot") {
        intel::probe(&mut cpus).map_err(|e| e.to_string())?
    }
    if cpus.is_empty() {
        return Err("no CPUs found".into());
    }
    let mut cores = BTreeMap::new();
    let mut sockets = BTreeMap::new();
    let mut caches = BTreeMap::new();
    for cpu in &mut cpus {
        let next = cores.len() as u32;
        let core = *cores.entry((cpu.socket, cpu.core)).or_insert(next);
        let next = sockets.len() as u32;
        let socket = *sockets.entry(cpu.socket).or_insert(next);
        if !has("physical") {
            cpu.core = core;
            cpu.socket = socket
        }
        for (name, (id, size)) in &cpu.caches {
            caches
                .entry(name.clone())
                .or_insert_with(BTreeMap::new)
                .insert(*id, *size);
        }
    }
    let names = caches.keys().map(String::as_str).collect::<Vec<_>>();
    if mode == "summary" {
        let mut field = |label: &str, value: &[u8]| {
            out.bytes(&[format!("{label:<21}").as_bytes(), value, b"\n"]);
        };
        field("Architecture:", std::env::consts::ARCH.as_bytes());
        field(
            "Byte Order:",
            if cfg!(target_endian = "little") {
                b"Little Endian"
            } else {
                b"Big Endian"
            },
        );
        field("CPU(s):", cpus.len().to_string().as_bytes());
        let list = if has("hex") {
            let mut mask = 0u64;
            for c in &cpus {
                mask |= 1u64.checked_shl(c.id).ok_or("CPU outside mask")?
            }
            format!("{mask:x}")
        } else if cpus.iter().enumerate().all(|(i, c)| i as u32 == c.id) && cpus.len() > 1 {
            format!("0-{}", cpus.len() - 1)
        } else {
            cpus.iter()
                .map(|c| c.id.to_string())
                .collect::<Vec<_>>()
                .join(",")
        };
        field(
            if has("hex") {
                "On-line CPU(s) mask:"
            } else {
                "On-line CPU(s) list:"
            },
            list.as_bytes(),
        );
        if let Some(vendor) = summary.get("Vendor ID:") {
            field("Vendor ID:", vendor);
        }
        if !cpus[0].model.is_empty() {
            field("Model name:", &cpus[0].model);
        }
        if let Some(model) = summary.get("Model:") {
            field("Model:", model);
        }
        field(
            "Thread(s) per core:",
            (cpus.len() / cores.len()).to_string().as_bytes(),
        );
        field(
            "Core(s) per socket:",
            (cores.len() / sockets.len()).to_string().as_bytes(),
        );
        field("Socket(s):", sockets.len().to_string().as_bytes());
        for label in ["Stepping:", "BogoMIPS:", "Flags:"] {
            if let Some(value) = summary.get(label) {
                field(label, value);
            }
        }
        for (name, instances) in caches {
            field(
                &format!("{name} cache:"),
                format!(
                    "{} ({} instances)",
                    size_text(instances.values().copied().sum(), has("bytes")),
                    instances.len()
                )
                .as_bytes(),
            );
        }
        return Ok(());
    }
    if mode == "caches" {
        out.line(format_args!("NAME ONE-SIZE ALL-SIZE"));
        for (name, instances) in caches {
            out.line(format_args!(
                "{name} {} {}",
                size_text(*instances.values().next().unwrap(), has("bytes")),
                size_text(instances.values().copied().sum(), has("bytes"))
            ))
        }
        return Ok(());
    }
    let csv = mode == "parse";
    let mut spec = match (csv, has("output-all"), names.is_empty()) {
        (true, true, _) => "CPU,CORE,SOCKET,NODE,CACHE,MODELNAME,ONLINE",
        (false, true, _) => "CPU,NODE,SOCKET,CORE,CACHE,ONLINE,MODELNAME",
        (true, false, true) => "CPU,CORE,SOCKET,NODE",
        (true, false, false) => "CPU,CORE,SOCKET,NODE,CACHE",
        (false, false, true) => "CPU,SOCKET,CORE,ONLINE",
        (false, false, false) => "CPU,SOCKET,CORE,CACHE,ONLINE",
    }
    .to_owned();
    if let Some(v) = columns {
        let s = v
            .to_str()
            .ok_or_else(|| {
                let mut e = OsString::from("unknown column: ");
                e.push(v);
                e
            })?
            .trim_start_matches('=');
        if let Some(add) = s.strip_prefix('+') {
            spec.push(',');
            spec.push_str(add)
        } else {
            spec = s.to_owned()
        }
    }
    let sep = if csv { "," } else { " " };
    let mut header = Vec::new();
    for col in spec.split(',') {
        let label = match col.to_ascii_uppercase().as_str() {
            "CPU" => "CPU",
            "CORE" => "Core",
            "SOCKET" => "Socket",
            "NODE" => "Node",
            "ONLINE" => "Online",
            "MODELNAME" => "Modelname",
            "CACHE" => "Cache",
            _ => return Err(format!("unknown column: {col}").into()),
        };
        header.push(label)
    }
    let legacy = csv && columns.is_none() && !has("output-all");
    if csv {
        out.line(format_args!("# The following is the parsable format, which can be fed to other\n# programs. Each different item in every column has an unique ID\n# starting usually from zero."));
        out.bytes(&[b"# "])
    }
    let mut rows = vec![header
        .iter()
        .map(|v| {
            if *v == "Cache" && !names.is_empty() {
                if legacy {
                    format!(",{}", names.join(","))
                } else {
                    names.join(":")
                }
            } else if csv {
                v.to_string()
            } else {
                v.to_uppercase()
            }
        })
        .map(String::into_bytes)
        .collect::<Vec<_>>()];
    if filter != Some("offline") {
        for cpu in &cpus {
            rows.push(
                header
                    .iter()
                    .map(|v| {
                        match *v {
                            "CPU" => cpu.id.to_string(),
                            "Core" => cpu.core.to_string(),
                            "Socket" => cpu.socket.to_string(),
                            "Node" => if csv { "" } else { "-" }.into(),
                            "Online" => if csv { "Y" } else { "yes" }.into(),
                            "Modelname" => return cpu.model.clone(),
                            _ => {
                                let ids = cpu
                                    .caches
                                    .values()
                                    .map(|(id, _)| id.to_string())
                                    .collect::<Vec<_>>();
                                if ids.is_empty() {
                                    if csv { "" } else { "-" }.into()
                                } else if legacy {
                                    format!(",{}", ids.join(","))
                                } else {
                                    ids.join(":")
                                }
                            }
                        }
                        .into_bytes()
                    })
                    .collect(),
            )
        }
    }
    let widths: Vec<_> = (0..header.len())
        .map(|i| rows.iter().map(|row| row[i].len()).max().unwrap())
        .collect();
    for row in rows {
        let mut line = vec![];
        for (i, cell) in row.iter().enumerate() {
            if i > 0 {
                line.extend_from_slice(sep.as_bytes())
            }
            if !csv && !has("raw") {
                line.resize(line.len() + widths[i] - cell.len(), b' ')
            }
            line.extend(cell)
        }
        line.push(b'\n');
        out.bytes(&[&line])
    }
    Ok(())
}
fn size_text(bytes: u64, raw: bool) -> String {
    if raw {
        return bytes.to_string();
    }
    if bytes >= 1048576 {
        format!("{} MiB", bytes / 1048576)
    } else {
        format!("{} KiB", bytes / 1024)
    }
}
// proc_cpuinfo(5): ARM publishes one processor record per online CPU.
fn read(root: &Path, summary: &mut BTreeMap<&'static str, Vec<u8>>) -> Result<Vec<Cpu>, OsString> {
    let data = std::fs::read(root.join("proc/cpuinfo")).map_err(|e| e.to_string())?;
    let mut rows = Vec::new();
    for line in data.split(|&b| b == b'\n') {
        let Some(i) = line.iter().position(|&b| b == b':') else {
            continue;
        };
        let key = line[..i].trim_ascii();
        let value = line[i + 1..].trim_ascii();
        let number = || {
            std::str::from_utf8(value)
                .ok()
                .and_then(|s| s.parse().ok())
                .ok_or("invalid CPU number")
        };
        if key == b"processor" {
            let id = number()?;
            rows.push(Cpu {
                id,
                core: id,
                ..Cpu::default()
            })
        } else if let Some(cpu) = rows.last_mut() {
            match key {
                b"core id" => cpu.core = number()?,
                b"physical id" => cpu.socket = number()?,
                b"model name" | b"Model name" => cpu.model = value.to_vec(),
                _ => {
                    let label = match key {
                        b"vendor_id" | b"CPU implementer" => "Vendor ID:",
                        b"model" | b"CPU part" => "Model:",
                        b"stepping" | b"CPU revision" => "Stepping:",
                        b"bogomips" | b"BogoMIPS" => "BogoMIPS:",
                        b"flags" | b"Features" => "Flags:",
                        _ => continue,
                    };
                    summary.entry(label).or_insert_with(|| value.to_vec());
                }
            }
        }
    }
    Ok(rows)
}
