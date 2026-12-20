//! lscpu(1)
mod output;
use std::io::IsTerminal;
use std::{collections::BTreeMap, path::Path};
#[derive(Default)]
struct Cpu {
    id: u32,
    core: u32,
    socket: u32,
    model: Vec<u8>,
    bogomips: Vec<u8>,
    caches: BTreeMap<String, (u32, u64)>,
}
#[cfg(all(target_arch = "x86_64", target_os = "breenix"))]
mod intel;
use bu_opt::{Arg::*, Spec};
use std::{ffi::OsString, io::Write};
pub fn main(argv: impl Iterator<Item = OsString>) -> std::process::ExitCode {
    bu_sys::restore_sigpipe();
    let mut out = bu_diag::Reports::default();
    let status = if let Err(e) = run(argv, &mut out) {
        let _ = std::io::stderr()
            .lock()
            .write_all(&[b"lscpu: " as &[u8], e.as_encoded_bytes(), b"\n"].concat());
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
            Spec::new("extended", Some('e'), Optional),
            Spec::new("parse", Some('p'), Optional),
            Spec::new("all", Some('a'), Flag),
            Spec::new("online", Some('b'), Flag),
            Spec::new("offline", Some('c'), Flag),
            Spec::new("raw", Some('r'), Flag),
            Spec::new("sysroot", Some('s'), Required),
            Spec::new("hex", Some('x'), Flag),
            Spec::new("physical", Some('y'), Flag),
            Spec::new("caches", Some('C'), Optional),
            Spec::new("json", Some('J'), Flag),
            Spec::new("hierarchic", None, Optional),
            Spec::new("list-columns", Some('H'), Flag),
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
                out.line(format_args!("Usage: lscpu [-e[=COLUMNS] | -p[=COLUMNS]] [-abc] [-rxy] [-s ROOT]\nUse -H to list CPU and cache columns. -C[=LIST] selects cache columns, -B uses bytes.\\n-J emits JSON. --hierarchic[=auto|always|never] groups summary fields.\\n-H lists columns. --output-all selects all columns."));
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
            "extended" | "parse" | "caches" | "list-columns" => {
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
    let tree = match parsed
        .options
        .iter()
        .rev()
        .find(|o| o.name == "hierarchic")
        .and_then(|o| o.value)
        .map(|s| s.as_encoded_bytes())
    {
        None if has("hierarchic") => true,
        None | Some(b"auto") => std::io::stdout().is_terminal(),
        Some(b"always") => true,
        Some(b"never") => false,
        _ => return Err("unsupported --flat argument".into()),
    };
    let json = has("json");
    // lscpu(1) accepts known columns even without data. Preserve CSV spelling.
    let cpu_columns = "BOGOMIPS,CPU,Core,Socket,Cluster,Node,Book,DRAWER,Cache,Polarization,Address,Configured,Online,Mhz,SCALMHZ%,Maxmhz,Minmhz,Modelname";
    let cache_columns = "NAME,ONE-SIZE,ALL-SIZE,WAYS,TYPE,LEVEL,SETS,PHY-LINE,COHERENCY-SIZE,ALLOC-POLICY,WRITE-POLICY";
    if mode == "list-columns" {
        let mut rows = vec![vec![b"NAME".to_vec(), b"TABLE".to_vec()]];
        for (kind, cols) in [("CPU", cpu_columns), ("CACHE", cache_columns)] {
            for col in cols.split(',') {
                rows.push(vec![
                    col.as_bytes().to_ascii_uppercase(),
                    kind.as_bytes().to_vec(),
                ])
            }
        }
        if json {
            output::json(out, "columns", &rows[0], &rows[1..])
        } else {
            output::table(out, &rows, has("raw"), false)
        }
        return Ok(());
    }
    // Reject an unknown column before reading the system, as lscpu(1) does.
    let known = match mode {
        "caches" => Some(cache_columns),
        "extended" | "parse" => Some(cpu_columns),
        _ => None,
    };
    if let (Some(known), Some(text)) = (known, columns.and_then(|v| v.to_str())) {
        let text = text.trim_start_matches('=');
        for name in text.strip_prefix('+').unwrap_or(text).split(',') {
            if !known.split(',').any(|s| s.eq_ignore_ascii_case(name)) {
                return Err(format!("unknown column: {name}").into());
            }
        }
    }
    let mut summary = BTreeMap::new();
    let mut cpus = read(root, &mut summary)?;
    #[cfg(all(target_arch = "x86_64", target_os = "breenix"))]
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
        let mut fields = vec![];
        let mut field = |label: &str, value: &[u8]| {
            fields.push(vec![label.as_bytes().to_vec(), value.to_vec()]);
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
        if tree && !caches.is_empty() {
            field("Caches (sum of all):", b"")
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
        output::summary(out, fields, tree, json);
        return Ok(());
    }
    let select = |mut spec: String| -> Result<String, OsString> {
        if let Some(v) = columns {
            let text = v
                .to_str()
                .ok_or_else(|| {
                    let mut e = OsString::from("unknown column: ");
                    e.push(v);
                    e
                })?
                .trim_start_matches('=');
            if let Some(extra) = text.strip_prefix('+') {
                spec.push(',');
                spec.push_str(extra)
            } else {
                spec = text.to_owned()
            }
        }
        Ok(spec)
    };
    if mode == "caches" {
        let spec = select(
            if has("output-all") {
                cache_columns
            } else {
                "NAME,ONE-SIZE,ALL-SIZE,TYPE,LEVEL"
            }
            .to_owned(),
        )?;
        let mut header = vec![];
        for name in spec.split(',') {
            if !cache_columns
                .split(',')
                .any(|s| s.eq_ignore_ascii_case(name))
            {
                return Err(format!("unknown column: {name}").into());
            }
            header.push(name.to_ascii_uppercase().into_bytes())
        }
        let mut rows = vec![header];
        for (name, instances) in caches {
            let row = rows[0]
                .iter()
                .map(|col| {
                    match col.as_slice() {
                        b"NAME" => name.clone(),
                        b"ONE-SIZE" => size_text(*instances.values().next().unwrap(), has("bytes")),
                        b"ALL-SIZE" => size_text(instances.values().copied().sum(), has("bytes")),
                        b"LEVEL" => name
                            .trim_start_matches('L')
                            .trim_end_matches(['d', 'i'])
                            .to_string(),
                        b"TYPE" => if name.ends_with('d') {
                            "Data"
                        } else if name.ends_with('i') {
                            "Instruction"
                        } else {
                            "Unified"
                        }
                        .to_owned(),
                        _ => "-".into(),
                    }
                    .into_bytes()
                })
                .collect();
            rows.push(row)
        }
        if json {
            output::json(out, "caches", &rows[0], &rows[1..])
        } else {
            output::table(out, &rows, has("raw"), false)
        }
        return Ok(());
    }
    let csv = mode == "parse";
    let spec = match (csv, has("output-all"), names.is_empty()) {
        (_, true, _) => cpu_columns,
        (true, false, true) => "CPU,CORE,SOCKET,NODE",
        (true, false, false) => "CPU,CORE,SOCKET,NODE,CACHE",
        (false, false, true) => "CPU,SOCKET,CORE,ONLINE",
        (false, false, false) => "CPU,SOCKET,CORE,CACHE,ONLINE",
    }
    .to_owned();
    let spec = select(spec)?;
    let mut header = Vec::new();
    for col in spec.split(',') {
        let label = cpu_columns
            .split(',')
            .find(|name| name.eq_ignore_ascii_case(col))
            .ok_or_else(|| format!("unknown column: {col}"))?;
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
                            "BOGOMIPS" if !cpu.bogomips.is_empty() => return cpu.bogomips.clone(),
                            "Online" => if csv { "Y" } else { "yes" }.into(),
                            "Modelname" if !cpu.model.is_empty() => return cpu.model.clone(),
                            "Cache" => {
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
                            _ => if csv { "" } else { "-" }.into(),
                        }
                        .into_bytes()
                    })
                    .collect(),
            )
        }
    }
    if json && !csv {
        output::json(out, "cpus", &rows[0], &rows[1..])
    } else {
        output::table(out, &rows, has("raw"), csv)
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
                        b"bogomips" | b"BogoMIPS" => {
                            cpu.bogomips = value.to_vec();
                            "BogoMIPS:"
                        }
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
