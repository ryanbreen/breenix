#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Error, Result, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};
const HELP: &str = "Usage: sfdisk [OPTIONS] IMAGE
Read a sector-based partition script from standard input.
  -d, --dump    Print a reusable script
  -J, --json    Describe the table in JSON
  -l, --list    Display partitions
  -q, --quiet   Omit progress messages
  -h, --help    Show this guide
  --version     Show the package version
Use label: dos or label: gpt before the partition lines.
";
const OPTIONS: &[Spec] = &[
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("dump", Some('d'), Arg::Flag),
    Spec::new("json", Some('J'), Arg::Flag),
    Spec::new("quiet", Some('q'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
pub fn main(mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let prog = argv.next().unwrap_or_default();
    let name = Path::new(&prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("sfdisk");
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
    if parsed.options.iter().any(|o| o.name == "version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    if parsed.options.iter().any(|o| o.name == "help") {
        return diag.help(HELP, 0);
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out, name).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 1),
    }
}

use bu_part::{random, Partition, Table};
use bu_uuid::Uuid;
use std::ffi::OsStr;
use std::io::BufRead;
fn invalid() -> Error {
    Error::other("invalid partition script")
}
const TYPES: &[(&str, &str, &str, &str)] = &[
    (
        "83",
        "L",
        "0FC63DAF-8483-4772-8E79-3D69D8477DE4",
        "Linux filesystem",
    ),
    (
        "82",
        "S",
        "0657FD6D-A4AB-43C4-84E5-0933C84B4F4F",
        "Linux swap",
    ),
    (
        "ef",
        "U",
        "C12A7328-F81F-11D2-BA4B-00A0C93EC93B",
        "EFI System",
    ),
    (
        "8e",
        "V",
        "E6D6D379-F507-44C2-A23C-238F2A3DF928",
        "Linux LVM",
    ),
    (
        "fd",
        "R",
        "A19D880F-05FC-4D3B-A006-743F0F84911E",
        "Linux RAID",
    ),
    (
        "7",
        "E",
        "EBD0A0A2-B9E5-4433-87C0-68B6B72699C7",
        "Microsoft basic data",
    ),
];
pub fn kind(gpt: bool, s: &str) -> Result<String> {
    if !gpt && (s == "E" || s.eq_ignore_ascii_case("extended")) {
        return Ok("5".into());
    }
    let s = match s {
        v if v.eq_ignore_ascii_case("linux") => "L",
        "" | "-" => "L",
        "swap" => "S",
        "uefi" => "U",
        "lvm" => "V",
        "raid" => "R",
        _ => s,
    };
    if let Some(t) = TYPES.iter().find(|t| t.1 == s) {
        return Ok(if gpt { t.2 } else { t.0 }.into());
    }
    if gpt {
        Ok(Uuid::parse(s.as_bytes())
            .ok_or_else(invalid)?
            .to_string()
            .to_ascii_uppercase())
    } else {
        Ok(format!(
            "{:x}",
            u8::from_str_radix(s.trim_start_matches("0x"), 16).map_err(|_| invalid())?
        ))
    }
}
fn description(s: &str) -> &'static str {
    match s {
        "1" => "FAT12",
        "27" => "Hidden NTFS WinRE",
        "a5" => "FreeBSD",
        "e" => "FAT16 (LBA)",
        "21686148-6449-6E6F-744E-656564454649" => "BIOS boot",
        "E3C9E316-0B5C-4DB8-817D-F92DF00215AE" => "Microsoft reserved",
        "44479540-F297-41B2-9AF7-D131D5F0458A" => "Linux root (x86)",
        "4F68BCE3-E8CD-4DB1-96E7-FBCAF984B709" => "Linux root (x86-64)",
        "933AC7E1-2EB4-4F13-B844-0E14E2AEF915" => "Linux home",
        "83" => "Linux",
        "82" => "Linux swap / Solaris",
        "7" => "HPFS/NTFS/exFAT",
        "b" => "W95 FAT32",
        "c" => "W95 FAT32 (LBA)",
        "6" => "FAT16",
        "5" => "Extended",
        "ef" => "EFI (FAT-12/16/32)",
        _ => TYPES
            .iter()
            .find(|t| t.2 == s || t.0 == s)
            .map_or("unknown", |t| t.3),
    }
}
pub fn sectors(s: &str) -> Result<usize> {
    let s = s.trim_start_matches('+');
    let pos = s.bytes().take_while(u8::is_ascii_digit).count();
    let n = s[..pos].parse::<usize>().map_err(|_| invalid())?;
    let mult = match s[pos..].to_ascii_lowercase().as_str() {
        "" => 1,
        "k" | "kib" => 2,
        "m" | "mib" => 2048,
        "g" | "gib" => 2097152,
        "t" | "tib" => 2147483648,
        _ => return Err(invalid()),
    };
    n.checked_mul(mult).ok_or_else(invalid)
}
pub fn space(t: &Table) -> Result<(usize, usize)> {
    let grain = if t.sectors >= 8192 { 2048 } else { 1 };
    let mut start = t.first.max(grain);
    let mut parts: Vec<_> = t.parts().map(|(_, p)| (p.start, p.size)).collect();
    parts.sort_unstable();
    for (at, n) in parts {
        if start < at {
            return Ok((start, at - 1));
        }
        start = (at + n).next_multiple_of(grain)
    }
    if start > t.last {
        return Err(invalid());
    }
    Ok((start, t.last))
}
const FLAGS: [&str; 3] = [
    "RequiredPartition",
    "NoBlockIOProtocol",
    "LegacyBIOSBootable",
];
fn attributes(s: &str) -> Result<usize> {
    if let Some(hex) = s.strip_prefix("0x") {
        return usize::from_str_radix(hex, 16).map_err(|_| invalid());
    }
    let mut value = 0;
    for token in s.split_whitespace() {
        if let Some(bits) = token.strip_prefix("GUID:") {
            for bit in bits.split(',') {
                let n = bit.parse::<usize>().map_err(|_| invalid())?;
                if !(48..64).contains(&n) {
                    return Err(invalid());
                }
                value |= 1 << n;
            }
        } else {
            value |= 1 << FLAGS.iter().position(|&v| v == token).ok_or_else(invalid)?;
        }
    }
    Ok(value)
}
fn attribute_names(value: usize) -> Result<String> {
    if value & 0x0000_ffff_ffff_fff8 != 0 {
        return Err(invalid());
    }
    let mut names: Vec<_> = FLAGS
        .iter()
        .enumerate()
        .filter(|(i, _)| value & (1 << i) != 0)
        .map(|(_, name)| name.to_string())
        .collect();
    let bits: Vec<_> = (48..64)
        .filter(|i| value & (1 << i) != 0)
        .map(|i| i.to_string())
        .collect();
    if !bits.is_empty() {
        names.push(format!("GUID:{}", bits.join(",")))
    }
    Ok(names.join(" "))
}
fn fields(line: &str) -> Result<Vec<&str>> {
    let mut quoted = false;
    let parts = line
        .split(|c| {
            if c == '"' {
                quoted = !quoted
            }
            matches!(c, ',' | ';') && !quoted
        })
        .map(str::trim)
        .collect();
    if quoted {
        Err(invalid())
    } else {
        Ok(parts)
    }
}
fn add(t: &mut Table, slot: Option<usize>, line: &str) -> Result<()> {
    let i = slot
        .or_else(|| t.slots.iter().position(Option::is_none))
        .ok_or_else(invalid)?;
    if t.slots.get(i).is_none_or(Option::is_some) {
        return Err(invalid());
    }
    let mut p = Partition {
        start: 0,
        size: 0,
        kind: kind(t.gpt, "")?,
        boot: false,
        uuid: random()?,
        name: String::new(),
        attributes: 0,
    };
    let named = line.contains('=');
    let mut start = None;
    let mut size = None;
    let mut parts = fields(line)?;
    if !named && parts.len() == 1 {
        parts = line.split_whitespace().collect()
    }
    for (j, field) in parts.into_iter().enumerate() {
        if matches!(field, "" | "-" | "+") {
            continue;
        }
        let (key, v) = if let Some((key, v)) = field.split_once('=') {
            (key.trim(), v.trim())
        } else if field == "bootable" || field == "*" {
            ("bootable", "")
        } else if !named {
            (
                *["start", "size", "type"].get(j).ok_or_else(invalid)?,
                field,
            )
        } else {
            return Err(invalid());
        };
        match key {
            "start" => start = Some(sectors(v)?),
            "size" if v == "+" => {}
            "size" => size = Some(sectors(v)?),
            "type" | "Id" => p.kind = kind(t.gpt, v)?,
            "bootable" if !t.gpt => p.boot = true,
            "name" if t.gpt => {
                p.name = v
                    .trim_matches('"')
                    .replace("\\x22", "\"")
                    .replace("\\x5c", "\\")
            }
            "uuid" if t.gpt => p.uuid = Uuid::parse(v.as_bytes()).ok_or_else(invalid)?,
            "attrs" if t.gpt => p.attributes = attributes(v.trim_matches('"'))?,
            _ => return Err(invalid()),
        }
    }
    p.start = match start {
        Some(n) => n,
        None => space(t)?.0,
    };
    let end = t
        .parts()
        .filter_map(|(_, q)| (q.start > p.start).then_some(q.start))
        .min()
        .unwrap_or(t.last.saturating_add(1));
    p.size = size.unwrap_or(end.saturating_sub(p.start));
    t.slots[i] = Some(p);
    t.validate()
}
fn script(n: usize, gpt: bool, path: &[u8], input: impl BufRead) -> Result<Table> {
    let mut t = Table::new(n, gpt)?;
    let mut total = 0;
    let mut seen = false;
    for line in io::Read::take(input, 65537).split(b'\n') {
        let line = line?;
        total += line.len() + 1;
        if total > 65536 {
            return Err(Error::other("script exceeds 64 KiB"));
        }
        let mut bytes = line.trim_ascii();
        if bytes.is_empty() || bytes.starts_with(b"#") {
            continue;
        }
        let mut slot = None;
        // A dump may be restored to a differently named image. The device
        // prefix has no authority to redirect writes away from the operand.
        if bytes.starts_with(b"device:") {
            continue;
        }
        if let Some(rest) = bytes
            .strip_prefix(path)
            .filter(|r| r.contains(&b':'))
            .or_else(|| {
                let colon = bytes.iter().position(|b| *b == b':')?;
                let prefix = bytes[..colon].trim_ascii_end();
                let digits = prefix
                    .iter()
                    .rev()
                    .take_while(|b| b.is_ascii_digit())
                    .count();
                (digits > 0 && !prefix.contains(&b'=')).then_some(&bytes[prefix.len() - digits..])
            })
        {
            let k = rest.iter().position(|b| *b == b':').ok_or_else(invalid)?;
            let suffix = std::str::from_utf8(&rest[..k])
                .map_err(|_| invalid())?
                .trim()
                .trim_start_matches('p');
            slot = Some(
                suffix
                    .parse::<usize>()
                    .map_err(|_| invalid())?
                    .checked_sub(1)
                    .ok_or_else(invalid)?,
            );
            bytes = rest[k + 1..].trim_ascii()
        }
        let line = std::str::from_utf8(bytes).map_err(|_| invalid())?;
        if let Some((h, v)) = line.split_once(':').filter(|(key, _)| !key.contains('=')) {
            if t.parts().next().is_some() {
                return Err(invalid());
            }
            let v = v.trim();
            match h.trim() {
                "label" => {
                    t = Table::new(
                        n,
                        match v {
                            "gpt" => true,
                            "dos" | "mbr" => false,
                            _ => return Err(invalid()),
                        },
                    )?;
                    seen = true
                }
                "label-id" => t.id = v.into(),
                "unit" if v == "sectors" => {}
                "sector-size" if v == "512" => {}
                "grain" if matches!(v, "512" | "1048576") => {}
                "first-lba" => t.first = sectors(v)?,
                "last-lba" => t.last = sectors(v)?,
                "table-length" if v == "128" => {}
                _ => return Err(invalid()),
            }
            continue;
        }
        if line == "write" {
            break;
        }
        add(&mut t, slot, line)?;
        seen = true
    }
    if !seen {
        return Err(invalid());
    }
    t.validate()?;
    Ok(t)
}
fn node(path: &[u8], i: usize) -> Vec<u8> {
    let mut b = path.to_vec();
    if path.last().is_some_and(u8::is_ascii_digit) {
        b.push(b'p')
    }
    b.extend(i.to_string().as_bytes());
    b
}
fn quoted(out: &mut impl Write, bytes: &[u8]) -> Result<()> {
    write!(out, "\"")?;
    for &b in bytes {
        match b {
            b'"' | b'\\' => out.write_all(&[b'\\', b])?,
            0..=31 => write!(out, "\\u{b:04x}")?,
            _ => out.write_all(&[b])?,
        }
    }
    write!(out, "\"")
}
fn dump(out: &mut impl Write, t: &Table, path: &[u8], json: bool) -> Result<()> {
    let small = t.sectors < 10240;
    if json {
        write!(out,"{{\n   \"partitiontable\": {{\n      \"label\": \"{}\",\n      \"id\": \"{}\",\n      \"device\": ",t.label(),t.id)?;
        quoted(out, path)?;
        writeln!(out, ",\n      \"unit\": \"sectors\",")?;
        if t.gpt {
            writeln!(
                out,
                "      \"firstlba\": {},\n      \"lastlba\": {},",
                t.first, t.last
            )?
        }
        if small {
            writeln!(out, "      \"grain\": \"512\",")?
        }
        write!(out, "      \"sectorsize\": 512,\n      \"partitions\": [")?;
        for (k, (i, p)) in t.parts().enumerate() {
            if k > 0 {
                write!(out, ",")?
            }
            write!(out, "\n         {{\n            \"node\": ")?;
            quoted(out, &node(path, i))?;
            write!(out,",\n            \"start\": {},\n            \"size\": {},\n            \"type\": \"{}\"",p.start,p.size,p.kind)?;
            if t.gpt {
                write!(
                    out,
                    ",\n            \"uuid\": \"{}\"",
                    p.uuid.to_string().to_ascii_uppercase()
                )?;
                if !p.name.is_empty() {
                    write!(out, ",\n            \"name\": ")?;
                    quoted(out, p.name.as_bytes())?
                }
                if p.attributes != 0 {
                    write!(out, ",\n            \"attrs\": \"0x{:x}\"", p.attributes)?
                }
            }
            if p.boot {
                write!(out, ",\n            \"bootable\": true")?
            }
            write!(out, "\n         }}")?
        }
        writeln!(out, "\n      ]\n   }}\n}}")
    } else {
        write!(out, "label: {}\nlabel-id: {}\ndevice: ", t.label(), t.id)?;
        out.write_all(path)?;
        writeln!(out, "\nunit: sectors")?;
        if t.gpt {
            writeln!(out, "first-lba: {}\nlast-lba: {}", t.first, t.last)?
        }
        if small {
            writeln!(out, "grain: 512")?
        }
        writeln!(out, "sector-size: 512\n")?;
        for (i, p) in t.parts() {
            out.write_all(&node(path, i))?;
            write!(
                out,
                " : start={:12}, size={:12}, type={}",
                p.start, p.size, p.kind
            )?;
            if p.boot {
                write!(out, ", bootable")?
            }
            if t.gpt {
                write!(out, ", uuid={}", p.uuid.to_string().to_ascii_uppercase())?;
                if !p.name.is_empty() {
                    write!(
                        out,
                        ", name=\"{}\"",
                        p.name.replace('\\', "\\x5c").replace('"', "\\x22")
                    )?
                }
                if p.attributes != 0 {
                    write!(out, ", attrs=\"{}\"", attribute_names(p.attributes)?)?
                }
            }
            writeln!(out)?
        }
        Ok(())
    }
}
fn human(bytes: usize, verbose: bool) -> String {
    let mut v = bytes as f64;
    let mut unit = 0;
    while v >= 1024. && unit < 4 {
        unit += 1;
        v /= 1024.
    }
    let number = format!(
        "{v:.prec$}",
        prec = if v.fract() == 0. {
            0
        } else if verbose {
            2
        } else {
            1
        }
    );
    let suffix = if verbose {
        [" B", " KiB", " MiB", " GiB", " TiB"]
    } else {
        ["B", "K", "M", "G", "T"]
    };
    format!("{number}{}", suffix[unit])
}
pub fn list(out: &mut impl Write, path: &[u8], bytes: usize, table: Option<&Table>) -> Result<()> {
    write!(out, "Disk ")?;
    out.write_all(path)?;
    writeln!(out,": {}, {bytes} bytes, {} sectors\nUnits: sectors of 1 * 512 = 512 bytes\nSector size (logical/physical): 512 bytes / 512 bytes\nI/O size (minimum/optimal): 512 bytes / 512 bytes",human(bytes,true),bytes/512)?;
    let Some(t) = table else { return Ok(()) };
    writeln!(
        out,
        "Disklabel type: {}\nDisk identifier: {}",
        t.label(),
        t.id
    )?;
    let Some(width) = t.parts().map(|(i, _)| node(path, i).len()).max() else {
        return Ok(());
    };
    let width = width.max(6);
    let (mut a, mut b, mut n, mut h) = (5, 5, 7, 4);
    for (_, p) in t.parts() {
        a = a.max(p.start.to_string().len());
        b = b.max((p.start + p.size - 1).to_string().len());
        n = n.max(p.size.to_string().len());
        h = h.max(human(p.size * 512, false).len());
    }
    write!(out, "\n{:<width$} ", "Device")?;
    if !t.gpt {
        write!(out, "Boot ")?
    }
    writeln!(
        out,
        "{:>a$} {:>b$} {:>n$} {:>h$} {}Type",
        "Start",
        "End",
        "Sectors",
        "Size",
        if t.gpt { "" } else { "Id " }
    )?;
    for (i, p) in t.parts() {
        let dev = node(path, i);
        out.write_all(&dev)?;
        write!(out, "{:pad$}", "", pad = width - dev.len() + 1)?;
        if !t.gpt {
            write!(out, "{:<4} ", if p.boot { "*" } else { "" })?
        }
        write!(
            out,
            "{:a$} {:b$} {:n$} {:>h$} ",
            p.start,
            p.start + p.size - 1,
            p.size,
            human(p.size * 512, false)
        )?;
        if !t.gpt {
            write!(out, "{:>2} ", p.kind)?
        }
        writeln!(out, "{}", description(&p.kind))?
    }
    Ok(())
}
fn run(p: &Parsed<'_>, out: &mut impl Write, name: &str) -> Result<u8> {
    let mut action = "";
    let mut quiet = false;
    for o in &p.options {
        if o.name == "quiet" {
            quiet = true
        } else if action.is_empty() {
            action = o.name
        } else {
            return Err(invalid());
        }
    }
    if p.operands.is_empty() && action == "list" {
        return Ok(0);
    }
    if p.operands.len() != 1 && action != "list" {
        return Err(Error::other("expected one image"));
    }
    for &path in &p.operands {
        let status = process(name, path, action, quiet, out)?;
        if status != 0 {
            return Ok(status);
        }
    }
    Ok(0)
}
/// Write the reference's diagnostic, `NAME: MESSAGE`, keeping the bytes of
/// the image name inside MESSAGE.
fn report(name: &str, message: &[&[u8]]) -> Result<()> {
    let mut line = format!("{name}: ").into_bytes();
    message.iter().for_each(|part| line.extend_from_slice(part));
    line.push(b'\n');
    io::stderr().write_all(&line)
}
/// Open an image as fdisk and sfdisk do. An image the system cannot open is
/// reported as the reference reports it (`cannot open NAME: REASON`, cases
/// missing and missing-bytes) and gives `None`; the caller exits with status 1.
pub fn open(name: &str, path: &OsStr, write: bool) -> Result<Option<std::fs::File>> {
    match bu_probe::image(Path::new(path), write) {
        Ok(f) => Ok(Some(f)),
        Err(e) if e.raw_os_error().is_some() => {
            let reason = bu_diag::file_error(&e);
            report(
                name,
                &[b"cannot open ", path.as_bytes(), b": ", reason.as_bytes()],
            )?;
            Ok(None)
        }
        Err(e) => Err(e),
    }
}
fn process(
    name: &str,
    path: &OsStr,
    action: &str,
    quiet: bool,
    out: &mut impl Write,
) -> Result<u8> {
    let Some(mut f) = open(name, path, action.is_empty())? else {
        return Ok(1);
    };
    let len = f.metadata()?.len() as usize;
    let table = Table::load(&mut f)?;
    if table.as_ref().is_some_and(|t| t.sectors != len / 512) {
        if action.is_empty() {
            return Err(Error::other("cannot edit a displaced GPT backup"));
        }
        writeln!(io::stderr(), "GPT backup is not at the end of the image")?;
    }
    let path = path.as_bytes();
    match action {
        "list" => list(out, path, len, table.as_ref()).map(|_| 0),
        "dump" | "json" => match &table {
            Some(t) => dump(out, t, path, action == "json").map(|_| 0),
            // Cases no-table and json-no-table.
            None => {
                report(
                    name,
                    &[path, b": does not contain a recognized partition table"],
                )?;
                Ok(1)
            }
        },
        _ => {
            let t = script(
                len / 512,
                table.is_some_and(|t| t.gpt),
                path,
                io::stdin().lock(),
            )?;
            t.save(&mut f)?;
            if !quiet {
                list(out, path, len, Some(&t))?;
                writeln!(out, "The partition table has been altered.")?;
            }
            Ok(0)
        }
    }
}
