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
const HELP: &str = "Usage: fdisk [-l] IMAGE
Edit a regular file with 512-byte sectors.
  -l, --list  Show image geometry and partitions
  -h, --help  Show this guide
In the editor, use o or g to replace the table with MBR or GPT.
Use n to add, d to delete, p to list, and t to change a type.
Write with w or quit without saving with q.
";
const OPTIONS: &[Spec] = &[
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
];
pub fn main(mut argv: impl Iterator<Item = OsString>) -> ExitCode {
    let prog = argv.next().unwrap_or_default();
    let name = Path::new(&prog)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("fdisk");
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage_os(&e, 1),
    };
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

use bu_part::{Partition, Table};
use bu_sys::terminal::{cc, iflag, lflag, TCSANOW};
use std::io::{IsTerminal, Read};
use std::os::fd::AsFd;
struct Console(Option<bu_sys::Termios>);
impl Console {
    fn enter() -> Result<Self> {
        let input = io::stdin();
        if !input.is_terminal() {
            return Ok(Self(None));
        }
        let orig = bu_sys::terminal_attributes(input.as_fd())?;
        let mut t = orig;
        t.c_lflag &= !(lflag::ICANON | lflag::ECHO);
        t.c_iflag &= !iflag::ICRNL;
        t.c_cc[cc::VMIN] = 1;
        t.c_cc[cc::VTIME] = 0;
        // The Breenix termios record uses the same discard slot as stty.
        #[cfg(target_os = "breenix")]
        const VDISCARD: usize = 13;
        #[cfg(not(target_os = "breenix"))]
        use cc::VDISCARD;
        for i in [VDISCARD, cc::VLNEXT] {
            t.c_cc[i] = 0
        }
        bu_sys::set_terminal_attributes(input.as_fd(), TCSANOW, &t)?;
        Ok(Self(Some(orig)))
    }
    fn prompt(&self, out: &mut impl Write, text: &str) -> Result<String> {
        write!(out, "{text}")?;
        out.flush()?;
        let mut line = Vec::new();
        for b in io::stdin().lock().bytes() {
            let b = b?;
            if matches!(b, b'\n' | b'\r') {
                if self.0.is_some() {
                    writeln!(out)?
                }
                return String::from_utf8(line)
                    .map(|s| s.trim().to_owned())
                    .map_err(|_| invalid());
            }
            if matches!(b, 8 | 127) {
                if line.pop().is_some() && self.0.is_some() {
                    write!(out, "\x08 \x08")?
                }
            } else if b == 4 {
                return Err(Error::from(io::ErrorKind::UnexpectedEof));
            } else {
                if line.len() >= 4096 {
                    return Err(Error::other("input line exceeds 4096 bytes"));
                }
                line.push(b);
                if self.0.is_some() {
                    out.write_all(&[b])?
                }
            }
            out.flush()?;
        }
        Err(Error::from(io::ErrorKind::UnexpectedEof))
    }
    fn select(&self, t: &Table, out: &mut impl Write) -> Result<usize> {
        let ids: Vec<_> = t.parts().map(|(i, _)| i).collect();
        let last = *ids.last().ok_or_else(invalid)?;
        if ids.len() == 1 {
            writeln!(out, "Selected partition {last}")?;
            return Ok(last - 1);
        }
        let id = self.prompt(out, &format!("Partition number (default {last}): "))?;
        let n = number(&id, last)?;
        if !ids.contains(&n) {
            return Err(invalid());
        }
        Ok(n - 1)
    }
    fn create(&self, t: &mut Table, out: &mut impl Write) -> Result<()> {
        let free = t
            .slots
            .iter()
            .position(Option::is_none)
            .ok_or_else(invalid)?;
        if !t.gpt {
            let kind = self.prompt(out, "Select (default p): ")?;
            if !matches!(kind.as_str(), "" | "p") {
                return Err(Error::other("only primary MBR partitions are supported"));
            }
        }
        let s = self.prompt(out, &format!("Partition number (default {}): ", free + 1))?;
        let i = number(&s, free + 1)?.checked_sub(1).ok_or_else(invalid)?;
        if t.slots.get(i).is_none_or(Option::is_some) {
            return Err(invalid());
        }
        let (first, end) = sfdisk::space(t)?;
        let s = self.prompt(out, &format!("First sector (default {first}): "))?;
        let start = number(&s, first)?;
        let last = if start == first {
            end
        } else {
            t.parts()
                .filter(|(_, p)| p.start > start)
                .map(|(_, p)| p.start - 1)
                .min()
                .unwrap_or(t.last)
        };
        let s = self.prompt(
            out,
            &format!("Last sector, +/-sectors or +/-size{{K,M,G,T}} (default {last}): "),
        )?;
        let size = if s.starts_with('+') {
            sfdisk::sectors(&s)?
        } else {
            let end = if let Some(v) = s.strip_prefix('-') {
                last.checked_sub(sfdisk::sectors(v)?).ok_or_else(invalid)?
            } else {
                number(&s, last)?
            };
            end.checked_sub(start)
                .and_then(|v| v.checked_add(1))
                .ok_or_else(invalid)?
        };
        t.slots[i] = Some(Partition {
            start,
            size,
            kind: sfdisk::kind(t.gpt, "")?,
            uuid: bu_part::random()?,
            name: String::new(),
            boot: false,
            attributes: 0,
        });
        if let Err(e) = t.validate() {
            t.slots[i] = None;
            return Err(e);
        }
        writeln!(out, "Created a new partition {}.", i + 1)
    }
}
impl Drop for Console {
    fn drop(&mut self) {
        if let Some(t) = &self.0 {
            let _ = bu_sys::set_terminal_attributes(io::stdin().as_fd(), TCSANOW, t);
        }
    }
}
fn invalid() -> Error {
    Error::other("invalid partition selection")
}
fn number(s: &str, default: usize) -> Result<usize> {
    if s.is_empty() {
        Ok(default)
    } else {
        s.parse().map_err(|_| invalid())
    }
}
fn edit(f: &mut std::fs::File, path: &[u8], mut t: Table, out: &mut impl Write) -> Result<()> {
    let tty = Console::enter()?;
    writeln!(out, "\nPartition editor for regular images.")?;
    writeln!(out, "Edits stay in memory until you write.")?;
    writeln!(out, "Use q to discard them.\n")?;
    loop {
        let cmd = tty.prompt(out, "\nCommand (m for help): ")?;
        let result = (|| -> Result<()> {
            match cmd.as_str() {
                "o" | "g" => t = Table::new(t.sectors, cmd == "g")?,
                "n" => tty.create(&mut t, out)?,
                "d" => {
                    let i = tty.select(&t, out)?;
                    t.slots[i] = None;
                    writeln!(out, "Partition {} has been deleted.", i + 1)?
                }
                "p" => sfdisk::list(out, path, f.metadata()?.len() as usize, Some(&t))?,
                "t" => {
                    let i = tty.select(&t, out)?;
                    let code = tty.prompt(out, "Partition type or alias: ")?;
                    let code = if t.gpt {
                        match code.as_str() {
                            "1" => "U",
                            "19" => "S",
                            "20" => "L",
                            v => v,
                        }
                    } else {
                        &code
                    };
                    let kind = sfdisk::kind(t.gpt, code)?;
                    let old = std::mem::replace(&mut t.slots[i].as_mut().unwrap().kind, kind);
                    if let Err(e) = t.validate() {
                        t.slots[i].as_mut().unwrap().kind = old;
                        return Err(e);
                    }
                }
                "m" => write!(out, "{HELP}")?,
                "q" | "w" | "" => {}
                _ => return Err(invalid()),
            }
            Ok(())
        })();
        if let Err(e) = result {
            if tty.0.is_none() || e.kind() == io::ErrorKind::UnexpectedEof {
                return Err(e);
            }
            writeln!(out, "{e}")?;
            continue;
        }
        match cmd.as_str() {
            "w" => {
                t.save(f)?;
                return writeln!(out, "The partition table has been altered.");
            }
            "q" => return Ok(()),
            _ => {}
        }
    }
}
fn run(p: &Parsed<'_>, out: &mut impl Write, _name: &str) -> Result<u8> {
    let list = !p.options.is_empty();
    if !list && p.operands.len() != 1 {
        return Err(Error::other("expected one image"));
    }
    for &path in &p.operands {
        let mut f = bu_probe::image(Path::new(path), !list)?;
        let len = f.metadata()?.len() as usize;
        let t = Table::load(&mut f)?;
        if t.as_ref().is_some_and(|t| t.sectors != len / 512) {
            if !list {
                return Err(Error::other("cannot edit a displaced GPT backup"));
            }
            writeln!(io::stderr(), "GPT backup is not at the end of the image")?;
        }
        if list {
            sfdisk::list(out, path.as_bytes(), len, t.as_ref())?
        } else {
            let t = match t {
                Some(t) => t,
                None => Table::new(len / 512, false)?,
            };
            match edit(&mut f, path.as_bytes(), t, out) {
                Err(e) if e.kind() == io::ErrorKind::UnexpectedEof => return Ok(0),
                r => r?,
            }
        }
    }
    Ok(0)
}
