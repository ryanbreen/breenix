#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("probe", Some('p'), Arg::Flag),
    Spec::new("match-tag", Some('s'), Arg::Required),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("match-token", Some('t'), Arg::Required),
    Spec::new("match-types", Some('n'), Arg::Required),
    Spec::new("list-one", Some('l'), Arg::Flag),
    Spec::new("no-encoding", Some('d'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: blkid [-p] [-s TAG] [-o FORMAT] IMAGE...\n  -p, --probe          Include low-level metadata and detect ambiguity\n  -s, --match-tag TAG  Select a field, repeat to select several\n  -o, --output FORMAT  Choose full, value, export, or device\n  -t, --match-token K=V  Require a matching tag\n  -n, --match-types LIST  Filter filesystem types\n  -l, --list-one       Stop after one match\n  -d, --no-encoding    Keep raw tag bytes\n  -h, --help     Show this guide\n  -V, --version  Show the version\n";
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = Diagnostics("blkid");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 4);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 4),
    };
    for opt in &parsed.options {
        match opt.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let mut out = io::stdout().lock();
    match run(&parsed, &mut out).and_then(|code| {
        out.flush()?;
        Ok(code)
    }) {
        Ok(code) => ExitCode::from(code),
        Err(e) => diag.error(e, 4),
    }
}

use std::{ffi::OsStr, os::unix::ffi::OsStrExt, path::Path};
fn tags(s: &bu_probe::Signature, low: bool) -> Vec<(&'static str, Vec<u8>)> {
    let mut fields = Vec::new();
    if s.partition {
        if !s.uuid.is_empty() {
            fields.push(("PTUUID", s.uuid.as_bytes().to_vec()))
        }
        fields.push(("PTTYPE", s.kind.as_bytes().to_vec()));
        return fields;
    }
    if low && !s.boot_label.is_empty() {
        fields.push(("LABEL_FATBOOT", s.boot_label.clone()));
    }
    if !s.label.is_empty() {
        fields.push(("LABEL", s.label.clone()))
    }
    if !s.uuid.is_empty() {
        fields.push(("UUID", s.uuid.as_bytes().to_vec()))
    }
    if low && !s.version.is_empty() {
        fields.push(("VERSION", s.version.as_bytes().to_vec()))
    }
    if s.kind == "ext3" {
        fields.push(("SEC_TYPE", b"ext2".to_vec()));
    } else if s.kind == "vfat" && s.version != "FAT32" {
        fields.push(("SEC_TYPE", b"msdos".to_vec()));
    }
    if s.block != 0 {
        if low {
            fields.push((
                "FSBLOCKSIZE",
                s.cluster_bytes.max(s.block).to_string().into_bytes(),
            ))
        }
        fields.push(("BLOCK_SIZE", s.block.to_string().into_bytes()));
    }
    if low && s.blocks != 0 {
        if !matches!(s.kind, "vfat" | "iso9660") {
            fields.push(("FSLASTBLOCK", s.blocks.to_string().into_bytes()));
        }
        fields.push(("FSSIZE", (s.blocks * s.block).to_string().into_bytes()))
    }
    if low && s.kind == "minix" {
        fields.push(("ENDIANNESS", b"LITTLE".to_vec()))
    }
    fields.push(("TYPE", s.kind.as_bytes().to_vec()));
    if low {
        fields.push(("USAGE", b"filesystem".to_vec()))
    }
    fields
}
fn encode(out: &mut impl Write, bytes: &[u8], export: bool) -> io::Result<()> {
    for &b in bytes {
        let b = if b >= 128 {
            out.write_all(b"M-")?;
            b & 127
        } else {
            b
        };
        if matches!(b, b'"' | b'\\') || export && b" \\\"'$\x60<>".contains(&b) {
            out.write_all(b"\\")?
        }
        if b < 32 || b == 127 {
            out.write_all(&[b'^', b ^ 64])?
        } else {
            out.write_all(&[b])?
        }
    }
    Ok(())
}
fn run(p: &Parsed<'_>, out: &mut impl Write) -> io::Result<u8> {
    let has = |n| p.options.iter().any(|o| o.name == n);
    let opt = |n| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == n)
            .and_then(|o| o.value)
    };
    let mode = opt("output").unwrap_or(OsStr::new("full")).as_bytes();
    if !matches!(mode, b"full" | b"value" | b"device" | b"export") {
        // The reference names the rejected format (case bad-format).
        io::stderr().write_all(&[b"blkid: unsupported output format ", mode, b"\n"].concat())?;
        return Ok(4);
    }
    let low = has("probe");
    let mut found = false;
    for path in &p.operands {
        let mut f = match bu_probe::image(Path::new(path), false) {
            Ok(f) => f,
            Err(_) => continue,
        };
        let mut all = bu_probe::probe(&mut f)?;
        all.retain(|s| {
            s.kind != "PMBR"
                && opt("match-types").is_none_or(|t| bu_mount::matches(t, OsStr::new(s.kind)))
        });
        all.dedup_by_key(|s| s.kind);
        if all.iter().filter(|s| !s.partition).count() > 1 {
            if low {
                return Ok(8);
            }
            continue;
        }
        let Some(sig) = all.first() else { continue };
        let mut fields = tags(sig, low);
        if !sig.partition {
            if let Some(part) = all.iter().find(|s| s.partition) {
                fields.extend(tags(part, low))
            }
        }
        if let Some(token) = opt("match-token") {
            if !fields
                .iter()
                .any(|(k, v)| [k.as_bytes(), b"=", v].concat() == token.as_bytes())
            {
                continue;
            }
        }
        if has("match-tag") {
            fields.retain(|(k, _)| {
                p.options
                    .iter()
                    .any(|o| o.name == "match-tag" && o.value == Some(OsStr::new(k)))
            })
        }
        if mode == b"export" && found {
            writeln!(out)?
        }
        found = true;
        match mode {
            b"device" => {
                out.write_all(path.as_bytes())?;
                writeln!(out)?
            }
            b"export" => {
                out.write_all(b"DEVNAME=")?;
                encode(out, path.as_bytes(), true)?;
                writeln!(out)?
            }
            b"full" if !fields.is_empty() => {
                out.write_all(path.as_bytes())?;
                out.write_all(b":")?
            }
            _ => {}
        }
        if mode != b"device" {
            for (k, v) in &fields {
                if mode == b"full" {
                    write!(out, " {k}=\"")?
                } else if mode == b"export" {
                    write!(out, "{k}=")?
                }
                if has("no-encoding") || mode == b"value" {
                    out.write_all(v)?
                } else {
                    encode(out, v, mode == b"export")?
                }
                if mode == b"full" {
                    out.write_all(b"\"")?
                } else {
                    writeln!(out)?
                }
            }
            if has("match-tag") && fields.is_empty() {
                continue;
            }
            if mode == b"full" {
                writeln!(out)?
            }
        }
        if has("list-one") {
            break;
        }
    }
    Ok(if found { 0 } else { 2 })
}
