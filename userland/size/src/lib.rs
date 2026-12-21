#![forbid(unsafe_code)]
use bu_elf::{cli::*, Elf};
use std::{ffi::OsString, io::Write, process::ExitCode};
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run(
        "size",
        env!("CARGO_PKG_VERSION"),
        argv,
        &[
            Spec::short_only("sysv", 'A'),
            Spec::short_only("berkeley", 'B'),
            Spec::short_only("gnu", 'G'),
            Spec::new("format", None, Arg::Required),
            Spec::short_only("decimal", 'd'),
            Spec::short_only("octal", 'o'),
            Spec::short_only("hex", 'x'),
            Spec::new("radix", None, Arg::Required),
            Spec::new("totals", Some('t'), Arg::Flag),
            Spec::new("common", None, Arg::Flag),
            Spec::short_only("compat", 'f'),
            Spec::new("help", Some('h'), Arg::Flag),
            Spec::short_only("help", 'H'),
            Spec::short_only("help", '?'),
            Spec::new("version", Some('V'), Arg::Flag),
            Spec::short_only("version", 'v'),
            Spec::new("target", None, Arg::Required),
        ],
        r#"Usage: size [OPTIONS] [FILE ...]
  -A, -B, -G     list sections, Berkeley totals, or GNU totals
  -d, -o, -x     decimal, octal, or hexadecimal numbers
  -t             add totals across files
  --common       count common symbols as uninitialized data"#,
        execute,
    )
}

fn execute(a: &Args, w: &mut dyn Write) -> Result {
    let mut mode = "berkeley";
    let mut radix = 10;
    for o in &a.0.options {
        match o.name {
            "format" => {
                mode = match o.value.unwrap().as_encoded_bytes() {
                    b"gnu" => "gnu",
                    b"sysv" => "sysv",
                    b"berkeley" => "berkeley",
                    _ => return Err(bad("invalid format")),
                }
            }
            "radix" => {
                radix = match o.value.unwrap().as_encoded_bytes() {
                    b"10" => 10,
                    b"8" => 8,
                    b"16" => 16,
                    _ => return Err(bad("invalid radix")),
                }
            }
            "decimal" => radix = 10,
            "octal" => radix = 8,
            "hex" => radix = 16,
            "gnu" | "berkeley" | "sysv" => mode = o.name,
            _ => {}
        }
    }
    let num = |v: u128| match radix {
        8 => format!("0{v:o}"),
        16 => format!("0x{v:x}"),
        _ => v.to_string(),
    };
    let mut header = true;
    let mut sums = [0u128; 3];
    let mut row = |w: &mut dyn Write, name: &[u8], counts: [u128; 3]| -> Result {
        let [x, y, z] = counts.map(num);
        let total = counts.iter().sum::<u128>();
        if mode == "gnu" {
            if header {
                writeln!(w, "      text       data        bss      total filename")?
            }
            writeln_num(
                w,
                &format!("{x:>10} {y:>10} {z:>10} {:>10} ", num(total)),
                name,
            )?;
        } else {
            let (label, total_str) = if radix == 8 {
                ("oct", format!("{total:o}"))
            } else {
                ("dec", total.to_string())
            };
            if header {
                writeln!(
                    w,
                    "   text\t   data\t    bss\t    {label}\t    hex\tfilename"
                )?
            }
            writeln_num(
                w,
                &format!("{x:>7}\t{y:>7}\t{z:>7}\t{total_str:>7}\t{total:>7x}\t"),
                name,
            )?;
        }
        header = false;
        Ok(())
    };
    let report = ArchiveReport::None;
    objects(a, w, report, |elf: &Elf, name, archive, w| {
        let mut counts = [0u128; 3];
        let mut lines = vec![];
        for s in &elf.sections {
            if s.flags & 2 != 0 {
                let i = if s.kind == 8 {
                    2
                } else if s.flags & 4 != 0 || mode != "gnu" && s.flags & 1 == 0 {
                    0
                } else {
                    1
                };
                counts[i] += s.size as u128;
            }
            if s.visible() {
                lines.push((s.name, s.size as u128, s.addr))
            }
            if s.kind == 2 && a.has("common") {
                let common = elf
                    .symbols(s)
                    .map_err(bad)?
                    .iter()
                    .filter(|s| s.shndx == 0xfff2)
                    .map(|s| s.size as u128)
                    .sum::<u128>();
                counts[2] += common;
                lines.push((b"*COM*", common, 0));
            }
        }
        if mode == "sysv" {
            let total = num(lines.iter().map(|x| x.1).sum());
            let width = lines.iter().map(|x| x.0.len()).max().unwrap_or(0).max(5);
            let size = total.len().max(4);
            let addr = lines
                .iter()
                .map(|x| num(x.2 as u128).len())
                .max()
                .unwrap_or(0)
                .max(4);
            w.write_all(name)?;
            write!(w, "  ")?;
            if let Some((path, _)) = archive {
                write!(w, " (ex ")?;
                w.write_all(path)?;
                write!(w, ")")?;
            }
            writeln!(w, ":")?;
            writeln!(
                w,
                "{:<width$}   {:>size$}   {:>addr$}",
                "section", "size", "addr"
            )?;
            for (label, n, v) in lines {
                field(w, label, width)?;
                writeln!(w, "   {:>size$}   {:>addr$}", num(n), num(v as u128))?
            }
            writeln!(w, "{:<width$}   {total:>size$}\n\n", "Total")
        } else {
            for (sum, v) in sums.iter_mut().zip(counts) {
                *sum += v;
            }
            if let Some((path, _)) = archive {
                row(w, &[name, b" (ex ", path, b")"].concat(), counts)
            } else {
                row(w, name, counts)
            }
        }
    })?;
    if a.has("totals") && mode != "sysv" {
        row(w, b"(TOTALS)", sums)?
    }
    Ok(())
}
fn writeln_num(w: &mut dyn Write, prefix: &str, name: &[u8]) -> Result {
    w.write_all(prefix.as_bytes())?;
    w.write_all(name)?;
    writeln!(w)
}
